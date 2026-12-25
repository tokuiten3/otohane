use otohane_foundation::config::ProjectConfig;
use std::collections::BTreeMap;
#[cfg(test)]
use std::sync::OnceLock;

use otohane_foundation::config::vocabulary_for;
#[cfg(test)]
use otohane_foundation::config::Vocabulary;
use otohane_perception::dialogue::kana::{coverage_reading_key, reading_kana};
use otohane_perception::dialogue::performed_sound::{classify_sound, is_laughter, SoundKind};

use super::{Difference, Fragment, Status};
use crate::pass::dialogue::RecordedWord;

const CLAUSE_END: &str = "、。,.!?！？…・♡♥♪～〜「」『』（）()";

fn whitespace(c: char) -> bool {
    c.is_whitespace() || matches!(c, '\u{1c}'..='\u{1f}')
}

fn separator(c: char) -> bool {
    whitespace(c) || CLAUSE_END.contains(c)
}

pub(super) fn clause_spans(text: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, c) in text.chars().chain(std::iter::once(' ')).enumerate() {
        if separator(c) {
            if let Some(from) = start.take() {
                spans.push((from, i));
            }
        } else {
            start.get_or_insert(i);
        }
    }
    spans
}

pub(super) fn clause_text(text: &str, span: (usize, usize)) -> String {
    text.chars().skip(span.0).take(span.1 - span.0).collect()
}

pub(super) fn spoken_clause(
    text: &str,
    span: (usize, usize),
    project_config: &ProjectConfig,
) -> bool {
    let clause = clause_text(text, span);
    !(is_laughter(&clause) || classify_sound(&clause, project_config) == SoundKind::Performed)
}

fn strict_word_kana(pronunciation: &str, last: bool) -> Option<String> {
    let mut kana = reading_kana(pronunciation)?;
    if last {
        kana.truncate(kana.trim_end_matches('っ').len());
    }
    Some(kana)
}

fn literal_reading(text: &str, spans: &[(usize, usize)]) -> Option<Vec<Token>> {
    let mut kana = String::new();
    for &span in spans {
        let clause: String = clause_text(text, span)
            .chars()
            .filter(|c| c.is_alphanumeric())
            .collect();
        if clause.is_empty() {
            continue;
        }
        kana.push_str(&strict_word_kana(&clause, true)?);
    }
    (!kana.is_empty()).then(|| {
        vec![Token {
            kana,
            variant: None,
        }]
    })
}

const PARTICLES: &[&str] = &[
    "は", "が", "を", "に", "へ", "と", "も", "の", "や", "か", "ね", "よ", "な", "わ", "ぞ", "ぜ",
    "さ", "って", "から", "まで", "より", "だけ", "しか", "こそ", "さえ",
];

fn variant_for(
    surface: &str,
    kana: &str,
    first: bool,
    last: bool,
    next_particle: bool,
    project_config: &ProjectConfig,
) -> Option<String> {
    if surface == "身体" && kana != "からだ" {
        Some("からだ".into())
    } else if surface == "君" && kana != "きみ" && first && (last || next_particle) {
        Some("きみ".into())
    } else {
        vocabulary_for(project_config)
            .expect("load reading vocabulary")
            .reading_alias(surface, kana)
            .map(str::to_owned)
    }
}

#[derive(Clone)]
pub(super) struct Token {
    kana: String,
    variant: Option<String>,
}

pub(super) fn concat(tokens: &[Token]) -> String {
    tokens.iter().map(|t| t.kana.as_str()).collect()
}

fn g2p_reading(
    text: &str,
    words: &[RecordedWord],
    required: &[(usize, usize)],
    dropped: &[(usize, usize)],
    project_config: &ProjectConfig,
) -> Option<Vec<Token>> {
    let n = text.chars().count();
    let mut by_clause: BTreeMap<usize, Vec<&RecordedWord>> = BTreeMap::new();
    let mut prev_end = 0;
    for word in words {
        if word.start < prev_end || word.start >= word.end || word.end > n {
            return None;
        }
        prev_end = word.end;
        if dropped.iter().any(|&(s, e)| word.start < e && s < word.end) {
            continue;
        }
        if let Some(clause) = required
            .iter()
            .position(|&(s, e)| (s..e).contains(&word.start))
        {
            by_clause.entry(clause).or_default().push(word);
        }
    }
    let surface_of = |word: &RecordedWord| clause_text(text, (word.start, word.end));
    let mut covered = vec![false; n];
    let mut tokens = Vec::new();
    for members in by_clause.values() {
        for (rank, word) in members.iter().enumerate() {
            let surface = surface_of(word);
            let first = rank == 0;
            let last = rank + 1 == members.len();
            let next_particle = members
                .get(rank + 1)
                .is_some_and(|next| PARTICLES.contains(&surface_of(next).as_str()));
            let Some(kana) = strict_word_kana(&word.pronunciation, last) else {
                continue;
            };
            covered[word.start..word.end].fill(true);
            if kana.is_empty() {
                continue;
            }
            let variant = variant_for(&surface, &kana, first, last, next_particle, project_config);
            tokens.push(Token { kana, variant });
        }
    }
    for &(s, e) in required {
        for (i, c) in text.chars().enumerate().skip(s).take(e - s) {
            if c.is_alphanumeric() && !covered[i] {
                return None;
            }
        }
    }
    (!tokens.is_empty()).then_some(tokens)
}

pub(super) enum Heard {
    Tokens(Vec<Token>),
    Performed,
    Unavailable,
}

pub(super) fn reading(
    text: &str,
    words: Option<&Vec<RecordedWord>>,
    project_config: &ProjectConfig,
) -> (Heard, &'static str) {
    let (kept, dropped): (Vec<_>, Vec<_>) = clause_spans(text)
        .into_iter()
        .partition(|&span| spoken_clause(text, span, project_config));
    if kept.is_empty() {
        return (Heard::Performed, "performed");
    }
    if let Some(words) = words {
        if let Some(tokens) = g2p_reading(text, words, &kept, &dropped, project_config) {
            return (Heard::Tokens(tokens), "g2p");
        }
    }
    match literal_reading(text, &kept) {
        Some(tokens) => (Heard::Tokens(tokens), "literal"),
        None => (Heard::Unavailable, "unavailable"),
    }
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut rest = haystack.chars();
    needle.chars().all(|c| rest.any(|next| next == c))
}

fn classify(expected: &str, observed: &str) -> Status {
    if expected == observed {
        return Status::Covered;
    }
    // `kana_axes.pronunciation` must not be used here: it strips dakuten and
    // handakuten, hiding real distinctions such as おんど vs おんと.
    let expected_key = coverage_reading_key(expected);
    if !expected_key.is_empty() && expected_key == coverage_reading_key(observed) {
        return Status::Covered;
    }
    if is_subsequence(observed, expected) {
        Status::Partial
    } else {
        Status::Mismatch
    }
}

fn variant_strings(tokens: &[Token]) -> Vec<String> {
    if tokens.iter().filter(|t| t.variant.is_some()).count() > 4 {
        return vec![concat(tokens)];
    }
    let mut readings = vec![String::new()];
    for token in tokens {
        let alternatives = token.variant.as_ref().map(|v| {
            readings
                .iter()
                .map(|prefix| format!("{prefix}{v}"))
                .collect::<Vec<_>>()
        });
        for reading in &mut readings {
            reading.push_str(&token.kana);
        }
        if let Some(variants) = alternatives {
            readings.extend(variants);
        }
    }
    readings
}

pub(super) fn compare(expected: &[Token], observed: &[Token]) -> (Status, String, String) {
    let mut best = (Status::Missing, String::new(), String::new());
    let observed = variant_strings(observed);
    for e in variant_strings(expected) {
        for o in &observed {
            let status = classify(&e, o);
            if status < best.0 {
                best = (status, e.clone(), o.clone());
            }
        }
    }
    best
}

pub(super) fn difference(expected: &str, observed: &str) -> Difference {
    let e: Vec<char> = expected.chars().collect();
    let o: Vec<char> = observed.chars().collect();
    let prefix = e.iter().zip(&o).take_while(|(a, b)| a == b).count();
    let suffix = e[prefix..]
        .iter()
        .rev()
        .zip(o[prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let fragment = |chars: &[char], start: usize, end: usize| Fragment {
        text: chars[start..end].iter().collect(),
        start,
        end,
    };
    Difference {
        expected: fragment(&e, prefix, e.len() - suffix),
        observed: fragment(&o, prefix, o.len() - suffix),
    }
}

pub(in crate::pass) fn ctc_reading_kana_count(
    text: &str,
    words: Option<&[RecordedWord]>,
    project_config: &ProjectConfig,
) -> Option<usize> {
    let spans = clause_spans(text);
    let tokens = words
        .and_then(|words| g2p_reading(text, words, &spans, &[], project_config))
        .or_else(|| literal_reading(text, &spans))?;
    Some(
        tokens
            .iter()
            .map(|token| {
                token
                    .kana
                    .chars()
                    .count()
                    .max(token.variant.as_ref().map_or(0, |v| v.chars().count()))
            })
            .sum(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn performed_clauses_are_dropped() {
        let kept_clauses = |text: &str| {
            clause_spans(text)
                .into_iter()
                .filter(|&s| spoken_clause(text, s, &Default::default()))
                .collect::<Vec<_>>()
        };
        assert_eq!(kept_clauses("おはよう、ははは"), vec![(0, 4)]);
        assert!(kept_clauses("ははは……").is_empty());
        assert_eq!(kept_clauses("うん、はぁ"), vec![(0, 2)]);
        for (text, last, expected) in [
            ("きって。", false, "きって"),
            ("まってっ", true, "まって"),
            ("あっ", true, "あ"),
            ("きゃ", false, "きゃ"),
            ("ォ", false, "ぉ"),
            ("ソファ", true, "そふぁ"),
            ("ソフ", true, "そふ"),
        ] {
            assert_eq!(strict_word_kana(text, last).as_deref(), Some(expected));
        }
        let literal = |text| concat(&literal_reading(text, &kept_clauses(text)).unwrap());
        assert_eq!(literal("ソファ。"), "そふぁ");
        assert_eq!(literal("ティ。"), "てぃ");
        assert_eq!(literal("ｺｰﾄ。"), "こおと");
    }

    fn literal_tokens(text: &str) -> Vec<Token> {
        literal_reading(text, &clause_spans(text)).unwrap()
    }

    fn g2p_tokens(text: &str, words: Vec<RecordedWord>) -> Vec<Token> {
        let spans = clause_spans(text);
        g2p_reading(text, &words, &spans, &[], &Default::default()).unwrap()
    }

    fn word(start: usize, end: usize, pronunciation: &str) -> RecordedWord {
        RecordedWord {
            start,
            end,
            pronunciation: pronunciation.into(),
            romanization: String::new(),
            phones: Vec::new(),
        }
    }

    #[test]
    fn coverage_key_covers_kana_only_variants() {
        for (expected, expected_kana, observed, observed_kana) in [
            ("だろ。", "だろ", "だろう。", "だろう"),
            ("とろぉ。", "とろぉ", "とろー。", "とろお"),
            ("まって。", "まって", "まて。", "まて"),
            ("きゃ。", "きゃ", "きや。", "きや"),
        ] {
            let (status, e, o) = compare(&literal_tokens(expected), &literal_tokens(observed));
            assert_eq!(status, Status::Covered, "{expected} vs {observed}");
            assert_eq!((e.as_str(), o.as_str()), (expected_kana, observed_kana));
        }
    }

    #[test]
    fn coverage_key_preserves_voicing_and_real_misreads() {
        for (expected, expected_pron, observed, observed_pron) in [
            ("温度。", "オンド", "湿度。", "シツド"),
            ("緊張。", "キンチョウ", "興奮。", "コウフン"),
            ("始める。", "ハジメル", "止める。", "ヤメル"),
        ] {
            let g2p = |text: &str, pronunciation: &str| {
                g2p_tokens(
                    text,
                    vec![word(
                        0,
                        text.trim_end_matches('。').chars().count(),
                        pronunciation,
                    )],
                )
            };
            let status = compare(&g2p(expected, expected_pron), &g2p(observed, observed_pron)).0;
            assert_eq!(status, Status::Mismatch, "{expected} vs {observed}");
        }
        let (status, ..) = compare(&literal_tokens("おんど。"), &literal_tokens("おんと。"));
        assert_eq!(status, Status::Mismatch);
    }

    #[test]
    fn g2p_aliases_cover_attested_reading_splits() {
        static ALIASES: OnceLock<Vocabulary> = OnceLock::new();
        let aliases = ALIASES.get_or_init(|| {
            otohane_foundation::config::parse_vocabulary(&serde_json::json!({
                "schema_version":"vocabulary-1", "structure":{"retake":{"markers":["再録"]}},
                "reading_aliases":{"市場":{"しじょう":"いちば"}, "日本":{"*":"にっぽん"}}
            }))
            .unwrap()
        });
        for (surface, pronunciation, reading) in [
            ("市場", "シジョウ", "いちば"),
            ("市場", "シジョウ", "しじょう"),
            ("日本", "ニホン", "にっぽん"),
        ] {
            let mut g2p = g2p_tokens(
                surface,
                vec![word(0, surface.chars().count(), pronunciation)],
            );
            g2p[0].variant = aliases
                .reading_alias(surface, &g2p[0].kana)
                .map(str::to_owned);
            let literal = literal_tokens(reading);
            for (expected, observed) in [(&g2p, &literal), (&literal, &g2p)] {
                let (status, ..) = compare(expected, observed);
                assert_eq!(
                    status,
                    Status::Covered,
                    "{surface} {pronunciation} vs {reading}"
                );
            }
        }
        let decoy = g2p_tokens("市長", vec![word(0, 2, "シジョウ")]);
        let (status, ..) = compare(&decoy, &literal_tokens("いちば"));
        assert_eq!(status, Status::Mismatch, "aliases are surface-exact");
    }
}
