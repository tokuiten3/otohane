use crate::{Error, Result};
use jpreprocess::{
    kind::JPreprocessDictionaryKind, DefaultTokenizer, JPreprocess, SystemDictionaryConfig, NJD,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::sync::LazyLock;
use unicode_normalization::{char::canonical_combining_class, UnicodeNormalization};

pub(crate) const TEXT_LIMIT: usize = 5000;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Morpheme {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub pronunciation: String,
    pub romanization: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<String>,
}

pub const VERSION: &str = "jpreprocess-read.v1/naist-jdic-0.17.0";
static ENGINE: LazyLock<(JPreprocess<DefaultTokenizer>, String)> = LazyLock::new(|| {
    let dict = SystemDictionaryConfig::Bundled(JPreprocessDictionaryKind::NaistJdic)
        .load()
        .expect("embedded naist-jdic");
    let prefix = &dict.prefix_dictionary;
    let mut hash = Sha256::new();
    hash.update(VERSION);
    for bytes in [
        prefix.words_idx_data(),
        prefix.words_data(),
        &prefix.vals_data[..],
    ] {
        hash.update((bytes.len() as u64).to_be_bytes());
        hash.update(bytes);
    }
    for cost in dict.connection_cost_matrix.costs() {
        hash.update(cost.get().to_le_bytes());
    }
    (
        JPreprocess::with_dictionaries(dict, None),
        format!("{:x}", hash.finalize()),
    )
});

pub fn identity() -> Value {
    json!({"g2p":"jpreprocess","g2p_version":"0.17.0","g2p_dictionary_digest":ENGINE.1,"g2p_options":"naist-jdic;NFKC;NJD;per-morpheme labels excluding pau/sil;source-map-v1"})
}

fn frontend(text: &str) -> Result<NJD> {
    let mut njd = ENGINE
        .0
        .text_to_njd(text)
        .map_err(|e| Error::value(e.to_string()))?;
    njd.preprocess();
    Ok(njd)
}

pub fn hiragana(text: &str) -> Result<String> {
    let njd = frontend(&text.nfkc().collect::<String>())?;
    Ok(njd
        .nodes
        .iter()
        .map(|n| {
            let pron = n.get_pron().to_string().replace('’', "");
            let spoken = |text: &str| text.chars().any(|c| ('ぁ'..='ヿ').contains(&c));
            let Some(read) = n.get_read().filter(|read| spoken(read)) else {
                return if spoken(&pron) {
                    pron
                } else {
                    n.get_string().to_owned()
                };
            };
            if pron.ends_with('ッ') {
                return pron;
            }
            let mut rest = read.chars();
            match (rest.next(), pron.chars().next()) {
                (Some(plain), Some(voiced))
                    if plain != voiced && voiced.nfd().next() == Some(plain) =>
                {
                    format!("{voiced}{}", rest.as_str())
                }
                _ => read.to_owned(),
            }
        })
        .collect::<String>()
        .chars()
        .filter_map(|c| match c {
            'ァ'..='ヶ' => char::from_u32(c as u32 - 0x60),
            'ぁ'..='ゖ' | 'ー' => Some(c),
            _ => None,
        })
        .collect())
}

fn phones(pron: &str) -> Result<Vec<String>> {
    let mut labels: Vec<_> = ENGINE
        .0
        .extract_fullcontext(pron)
        .map_err(|e| Error::value(e.to_string()))?
        .into_iter()
        .filter_map(|l| l.phoneme.c)
        .filter(|p| p != "sil" && p != "pau")
        .collect();
    for i in 1..labels.len().saturating_sub(1) {
        if labels[i - 1] == "ts" && labels[i] == "u" && labels[i + 1] == "s" {
            labels[i] = "U".into();
        }
    }
    Ok(labels)
}

type Span = (usize, usize);
fn normalize(chars: &[char]) -> (String, Vec<Span>) {
    let mut text = String::new();
    let mut spans = Vec::new();
    let mut start = 0;
    for i in 1..=chars.len() {
        if i < chars.len() {
            let c = chars[i];
            if canonical_combining_class(c.nfkc().next().unwrap_or(c)) != 0
                || chars[start..=i].iter().copied().nfkc().ne(chars[start..i]
                    .iter()
                    .copied()
                    .nfkc()
                    .chain(c.nfkc()))
            {
                continue;
            }
        }
        for c in chars[start..i].iter().copied().nfkc() {
            text.push(c);
            spans.push((start, i));
        }
        start = i;
    }
    (text, spans)
}

fn coordinates(source: &[char], dest: &[char]) -> Result<Vec<Span>> {
    if source == dest {
        return Ok((0..source.len()).map(|i| (i, i + 1)).collect());
    }
    let width = source.len() + 1;
    if width.saturating_mul(dest.len() + 1) > 32_000_000 {
        return Err(Error::value("G2P rewrite too large"));
    }
    let mut costs = vec![0u16; width * (dest.len() + 1)];
    for (i, v) in costs[..width].iter_mut().enumerate() {
        *v = i as u16;
    }
    for (j, b) in dest.iter().enumerate() {
        let row = (j + 1) * width;
        costs[row] = (j + 1) as u16;
        for (i, a) in source.iter().enumerate() {
            let k = row + i + 1;
            costs[k] = (costs[k - 1].min(costs[k - width]) + 1)
                .min(costs[k - width - 1] + u16::from(a != b));
        }
    }
    let (mut i, mut j) = (source.len(), dest.len());
    let mut result = vec![(0, 0); j];
    while j > 0 {
        let (end, target) = (i, j);
        while i > 0 || j > 0 {
            let k = j * width + i;
            if i > 0 && j > 0 && source[i - 1] == dest[j - 1] {
                break;
            }
            if i > 0 && costs[k] == costs[k - 1] + 1 {
                i -= 1;
            } else if j > 0 && costs[k] == costs[k - width] + 1 {
                j -= 1;
            } else {
                i -= 1;
                j -= 1;
            }
        }
        result[j..target].fill(if i == end {
            (i.saturating_sub(1), (end + 1).min(source.len()))
        } else {
            (i, end)
        });
        if j > 0 {
            i -= 1;
            j -= 1;
            result[j] = (i, i + 1);
        }
    }
    Ok(result)
}

pub fn morphemes(text: &str) -> Result<Vec<Morpheme>> {
    let chars: Vec<_> = text.chars().collect();
    if chars.len() > TEXT_LIMIT {
        return Err(Error::value("invalid G2P text length"));
    }
    let (normalized, spans) = normalize(&chars);
    let nodes = frontend(&normalized)?.nodes;
    let surface: Vec<_> = nodes.iter().flat_map(|n| n.get_string().nfkc()).collect();
    let mapping = coordinates(&normalized.chars().collect::<Vec<_>>(), &surface)?;
    let mut cursor = 0;
    let mut result: Vec<Morpheme> = Vec::new();
    let mut covered = vec![false; chars.len()];
    for node in nodes {
        let begin = cursor;
        cursor += node.get_string().nfkc().count();
        let mut pronunciation = node.get_pron().to_string().replace('’', "");
        if !pronunciation.chars().any(|c| ('ぁ'..='ヿ').contains(&c)) {
            continue;
        }
        let positions = &mapping[begin..cursor];
        let lo = positions
            .iter()
            .map(|p| p.0)
            .min()
            .ok_or_else(|| Error::value("missing G2P source"))?;
        let hi = positions.iter().map(|p| p.1).max().unwrap_or(lo);
        if hi <= lo {
            return Err(Error::value("empty G2P source"));
        }
        let (mut start, mut end) = (spans[lo].0, spans[hi - 1].1);
        if start > 0 && chars[start - 1] == '゛' && !covered[start - 1] {
            start -= 1;
        }
        loop {
            let phones = phones(&pronunciation)?;
            let romanization: String = phones
                .iter()
                .filter(|p| p.as_str() != "cl")
                .flat_map(|p| p.chars())
                .filter(char::is_ascii_alphabetic)
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if let Some(prev) = result.last().filter(|p| {
                p.end > start
                    || (p.end == start
                        && (matches!(
                            (
                                p.text.as_str(),
                                chars[start..end].iter().collect::<String>().as_str()
                            ),
                            ("あれ", "だけ") | ("あと", "で")
                        ) || (p.pronunciation.ends_with('ッ') && p.text == "一")
                            || matches!(chars[start], 'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ')))
                    || p.romanization.is_empty()
                    || romanization.is_empty()
            }) {
                start = start.min(prev.start);
                end = end.max(prev.end);
                pronunciation.insert_str(0, &prev.pronunciation);
                result.pop();
                continue;
            }
            covered[start..end].fill(true);
            result.push(Morpheme {
                start,
                end,
                text: chars[start..end].iter().collect(),
                pronunciation,
                romanization,
                phones,
            });
            break;
        }
    }
    for (i, c) in chars.into_iter().enumerate() {
        if !covered[i] && c.is_alphanumeric() {
            result.push(Morpheme {
                start: i,
                end: i + 1,
                text: c.to_string(),
                pronunciation: String::new(),
                romanization: String::new(),
                phones: vec![],
            });
        }
    }
    result.sort_by_key(|m| m.start);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn kana_orthography() {
        for (text, expected) in [
            ("", ""),
            ("今日は東京へ行く", "きょうはとうきょうへいく"),
            ("コーヒー", "こーひー"),
            ("ｺｰﾋｰ", "こーひー"),
            ("ヴァイオリン", "ゔぁいおりん"),
            ("きゃあっ", "きゃあっ"),
            ("雨", "あめ"),
            ("東京", "とうきょう"),
            ("お腹一杯", "おなかいっぱい"),
            ("一本と三本", "いっぽんとさんぼん"),
            ("一歩、三階", "いっぽさんがい"),
            ("六百", "ろっぴゃく"),
            ("続く鼻血", "つづくはなぢ"),
            ("〇〇", "ぜろぜろ"),
            ("ゎたし", "ゎたし"),
            ("、😀…", ""),
        ] {
            assert_eq!(hiragana(text).unwrap(), expected, "{text}");
        }
    }
    #[test]
    fn source_ranges_and_labels() {
        for text in ["ｶﾞｯﾂ", "１２３人", "きゃあっ", "日本語です", "㍿"] {
            let words = morphemes(text).unwrap();
            let chars: Vec<_> = text.chars().collect();
            let mut previous = 0;
            for word in &words {
                assert!(word.start >= previous && word.start < word.end);
                assert!(word
                    .text
                    .chars()
                    .eq(chars[word.start..word.end].iter().copied()));
                previous = word.end;
            }
            assert!(!words.is_empty());
        }
    }
}
