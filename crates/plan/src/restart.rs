use std::ops::Range;

use unicode_normalization::UnicodeNormalization;

use crate::{
    decisions::Id,
    interval::{DisjointSpans, SourceRange},
    observation::{Observation, ObservationState, ObservationValue, ASR_MAX_MORA_PER_SECOND},
    snapshot::InputSnapshot,
    time::Source,
    Error, Result,
};

const BREAKS: &str = "、。，,！!？?…";
const REPEAT: f64 = 0.30;
const MIN_KANA: usize = 2;

#[derive(Debug, Clone)]
pub struct WordTimingInput<'a> {
    pub text: Range<usize>,
    pub source: Option<SourceRange>,
    pub pronunciation: &'a str,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartSplit {
    pub asr_id: Id,
    pub alignment_id: Id,
    pub segment_index: usize,
    pub first_text: Range<usize>,
    pub restart_text: Range<usize>,
    pub first_source: SourceRange,
    pub restart_source: SourceRange,
}

pub fn propose(
    snapshot: &InputSnapshot,
    asr: &Observation,
    segment_index: usize,
    alignment: &Observation,
    words: &[WordTimingInput<'_>],
    script: &[&str],
    protected: &DisjointSpans<Source>,
) -> Result<Option<RestartSplit>> {
    if [asr, alignment]
        .iter()
        .any(|o| o.snapshot_id() != snapshot.identity())
    {
        return Err(Error::Invalid("restart observation snapshot mismatch"));
    }
    let extent = snapshot.bundle().extent();
    if protected.clock() != extent.clock() {
        return Err(Error::ClockMismatch);
    }
    // 区間は整列済みで重ならないので、最後の区間の終端が最大になる。
    if protected
        .spans()
        .last()
        .is_some_and(|r| r.end().value() > extent.end().value())
    {
        return Err(Error::OutOfBounds);
    }
    let (
        ObservationState::Observed(ObservationValue::Asr(transcript)),
        ObservationState::Observed(ObservationValue::CtcAlignment(ctc)),
    ) = (asr.state(), alignment.state())
    else {
        return Ok(None);
    };
    let segment = transcript
        .segments
        .get(segment_index)
        .ok_or(Error::OutOfBounds)?;
    if !alignment.subject().range.contains(segment.range)? {
        return Ok(None);
    }
    let text_len = segment.text.chars().count();
    let mut previous_text_end = 0;
    let mut previous_source_end = segment.range.start().value();
    for word in words {
        if word.text.start < previous_text_end
            || word.text.start >= word.text.end
            || word.text.end > text_len
        {
            return Err(Error::Invalid(
                "word timing text ranges are invalid or unordered",
            ));
        }
        previous_text_end = word.text.end;
        if let Some(range) = word.source {
            if word.pronunciation.trim().is_empty() {
                return Err(Error::Invalid("aligned word pronunciation is empty"));
            }
            if !segment.range.contains(range)? {
                return Err(Error::OutOfBounds);
            }
            if range.start().value() < previous_source_end {
                return Err(Error::Overlap);
            }
            if !ctc
                .tokens
                .iter()
                .any(|token| token.range.start() == range.start())
                || !ctc
                    .tokens
                    .iter()
                    .any(|token| token.range.end() == range.end())
            {
                return Err(Error::Invalid("word timing lacks matching CTC edges"));
            }
            previous_source_end = range.end().value();
        }
    }
    // 台本の正規化は、発話側の早期判定を抜けた時だけ 1 行ずつ行う。
    let Some((cut, second)) =
        detect_text_cut(&segment.text, script.iter().map(|line| kana_axes(line)))
    else {
        return Ok(None);
    };
    let first = words
        .iter()
        .filter(|w| w.text.end <= cut)
        .collect::<Vec<_>>();
    let trailing = words
        .iter()
        .filter(|w| w.text.start >= cut)
        .collect::<Vec<_>>();
    if words.iter().any(|w| w.text.start < cut && w.text.end > cut)
        || first.iter().any(|w| w.source.is_none())
        || trailing.first().and_then(|w| w.source).is_none()
    {
        return Ok(None);
    }
    let repeated = trailing
        .iter()
        .copied()
        .filter(|w| w.text.end <= second)
        .collect::<Vec<_>>();
    if repeated.iter().any(|w| w.source.is_none()) {
        return Ok(None);
    }
    let trailing: Vec<_> = trailing
        .into_iter()
        .filter(|w| w.source.is_some())
        .collect();
    let rate = i64::from(extent.clock().rate().hz());
    if [&first, &repeated, &trailing]
        .iter()
        .any(|w| !rate_within(w, rate))
    {
        return Ok(None);
    }
    let first_end = first
        .last()
        .and_then(|w| w.source)
        .ok_or(Error::OutOfBounds)?
        .end()
        .value();
    let restart_at = trailing
        .first()
        .and_then(|w| w.source)
        .ok_or(Error::OutOfBounds)?
        .start()
        .value();
    let pause = restart_at - first_end;
    if i128::from(pause) * 100 < i128::from(rate) * 65 {
        return Ok(None);
    }
    let middle = first_end + pause / 2;
    let first_end = first_end.saturating_add((rate + 2) / 5).min(middle);
    let restart_start = (restart_at - (rate + 5) / 10).max(middle);
    let omitted = SourceRange::from_values(extent.clock(), first_end, restart_start)?;
    if protected.intersects(omitted)?
        || ctc.tokens.iter().any(|token| {
            token.range.start().value() < omitted.end().value()
                && token.range.end().value() > omitted.start().value()
        })
    {
        return Ok(None);
    }
    Ok(Some(RestartSplit {
        asr_id: asr.id().clone(),
        alignment_id: alignment.id().clone(),
        segment_index,
        first_text: 0..cut,
        restart_text: cut..text_len,
        first_source: SourceRange::new(segment.range.start(), omitted.start())?,
        restart_source: SourceRange::new(omitted.end(), segment.range.end())?,
    }))
}

fn rate_within(words: &[&WordTimingInput<'_>], rate: i64) -> bool {
    let (Some(first), Some(last)) = (
        words.first().and_then(|w| w.source),
        words.last().and_then(|w| w.source),
    ) else {
        return false;
    };
    let duration = last.end().value() - first.start().value();
    let moras: usize = words
        .iter()
        .map(|w| {
            w.pronunciation
                .chars()
                .filter(|c| !"ャュョァィゥェォ".contains(*c))
                .count()
        })
        .sum();
    duration > 0
        && (moras as i128) * i128::from(rate)
            <= i128::from(ASR_MAX_MORA_PER_SECOND) * i128::from(duration)
}

pub fn kana_axes(text: &str) -> (String, String) {
    let surface: String = text
        .nfkc()
        .filter(|c| {
            !c.is_whitespace()
                && !('\u{1c}'..='\u{1f}').contains(c)
                && !"　、。,.!?！？・…〜～♡♥「」『』（）()【】[]<>＜＞-ー".contains(*c)
        })
        .collect();
    let hiragana: String = surface
        .chars()
        .map(|c| {
            if ('ァ'..='ヶ').contains(&c) {
                char::from_u32(u32::from(c) - 0x60).expect("hiragana range")
            } else {
                c
            }
        })
        .collect();
    let unvoiced: String = hiragana
        .nfd()
        .filter(|c| !matches!(c, '\u{3099}' | '\u{309a}'))
        .collect();
    let pronunciation = unvoiced
        .nfc()
        .map(|c| match c {
            'ぁ' => 'あ',
            'ぃ' => 'い',
            'ぅ' => 'う',
            'ぇ' => 'え',
            'ぉ' => 'お',
            'っ' => 'つ',
            'ゃ' => 'や',
            'ゅ' => 'ゆ',
            'ょ' => 'よ',
            'ゎ' => 'わ',
            _ => c,
        })
        .collect();
    (surface, pronunciation)
}

fn substring(chars: &[char], start: usize, end: usize) -> String {
    chars[start.min(chars.len())..end.min(chars.len())]
        .iter()
        .collect()
}

pub fn detect_text_cut<S: AsRef<str>>(
    text: &str,
    script_axes: impl IntoIterator<Item = (S, S)>,
) -> Option<(usize, usize)> {
    let chars: Vec<_> = text.chars().collect();
    let first = chars
        .iter()
        .position(|c| BREAKS.contains(*c))
        .filter(|&i| i > 0)?;
    let cut = first
        + chars[first..]
            .iter()
            .take_while(|c| BREAKS.contains(**c) || c.is_whitespace())
            .count();
    let (head, _) = kana_axes(&substring(&chars, 0, cut));
    let rest: Vec<_> = kana_axes(&substring(&chars, cut, chars.len()))
        .0
        .chars()
        .collect();
    let n = head.chars().count();
    if n < MIN_KANA || rest.len() < n + MIN_KANA {
        return None;
    }
    let head_axes = kana_axes(&head);
    if span_distance(&head_axes, &kana_axes(&substring(&rest, 0, n))) > REPEAT
        || span_distance(&head_axes, &kana_axes(&substring(&rest, n, 2 * n))) <= REPEAT
    {
        return None;
    }
    let once = kana_axes(&format!("{head}{}", substring(&rest, n, 2 * n)));
    let twice = kana_axes(&format!("{head}{head}"));
    let mut written_once = false;
    for (surface, reading) in script_axes {
        let line = (surface.as_ref(), reading.as_ref());
        if duplicate_distance(&twice, line) <= REPEAT {
            return None;
        }
        written_once = written_once || duplicate_distance(&once, line) <= REPEAT;
    }
    if !written_once {
        return None;
    }
    let second = (cut + 1..=chars.len())
        .find(|&end| kana_axes(&substring(&chars, cut, end)).0.chars().count() >= n)?;
    Some((cut, second))
}

fn span_distance(left: &(String, String), right: &(String, String)) -> f64 {
    distance(&left.0, &right.0).max(distance(&left.1, &right.1))
}

pub fn normalized_distance(left: &str, right: &str) -> f64 {
    if left == right {
        0.0
    } else {
        distance(left, right)
    }
}

fn distance(left: &str, right: &str) -> f64 {
    let left: Vec<_> = left.chars().collect();
    let right: Vec<_> = right.chars().collect();
    let size = left.len().max(right.len());
    if size == 0 {
        return 0.0;
    }
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (index, a) in left.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (column, b) in right.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] = (row[column] + 1)
                .min(above + 1)
                .min(diagonal + usize::from(a != b));
            diagonal = above;
        }
    }
    row[right.len()] as f64 / size as f64
}

fn duplicate_distance(fragment: &(String, String), container: (&str, &str)) -> f64 {
    if fragment.1.is_empty() || container.1.is_empty() {
        return 1.0;
    }
    (1.0 - partial_ratio(&fragment.0, container.0))
        .max(1.0 - partial_ratio(&fragment.1, container.1))
}

fn partial_ratio(a: &str, b: &str) -> f64 {
    let (mut needle, mut haystack): (Vec<char>, Vec<char>) =
        (a.chars().collect(), b.chars().collect());
    if needle.len() > haystack.len() {
        std::mem::swap(&mut needle, &mut haystack);
    }
    if needle.is_empty() {
        return if haystack.is_empty() { 1.0 } else { 0.0 };
    }
    fn one(needle: &[char], haystack: &[char]) -> f64 {
        let n = needle.len();
        (1..n)
            .map(|end| &haystack[..end])
            .chain((0..haystack.len() - n).map(|start| &haystack[start..start + n]))
            .chain((haystack.len() - n..haystack.len()).map(|start| &haystack[start..]))
            .map(|part| indel_ratio(needle, part))
            .fold(0.0, f64::max)
    }
    let score = one(&needle, &haystack);
    if needle.len() == haystack.len() {
        score.max(one(&haystack, &needle))
    } else {
        score
    }
}

fn indel_ratio(a: &[char], b: &[char]) -> f64 {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut prior = 0;
        for (j, y) in b.iter().enumerate() {
            let old = row[j + 1];
            row[j + 1] = if x == y {
                prior + 1
            } else {
                row[j + 1].max(row[j])
            };
            prior = old;
        }
    }
    2.0 * row[b.len()] as f64 / (a.len() + b.len()) as f64
}
