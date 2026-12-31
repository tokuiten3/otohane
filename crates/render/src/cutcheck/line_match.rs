use crate::types::*;
use crate::{Error, Result};
use std::collections::{BTreeMap, HashMap};

pub const M1_SOURCE_KEPT_FRACTION: f64 = 0.99;

fn validate_transcript(tr: &NormalizedTranscript) -> Result<()> {
    if tr.text.chars().count() != tr.times.len() {
        return Err(Error::new(
            "transcript text and character times must have equal length",
        ));
    }
    if tr.times.iter().any(|t| !t.is_finite()) {
        return Err(Error::new("transcript character times must be finite"));
    }
    Ok(())
}

pub(crate) fn blocks(a: &[char], b: &[char]) -> Vec<(usize, usize, usize)> {
    let mut index: HashMap<char, Vec<usize>> = HashMap::new();
    for (j, c) in b.iter().enumerate() {
        index.entry(*c).or_default().push(j);
    }
    let mut queue = vec![(0, a.len(), 0, b.len())];
    let mut out = vec![];
    while let Some((alo, ahi, blo, bhi)) = queue.pop() {
        let mut prev = HashMap::new();
        let (mut ai, mut bj, mut best) = (alo, blo, 0);
        for (i, item) in a.iter().enumerate().take(ahi).skip(alo) {
            let mut next = HashMap::new();
            let js = index.get(item).map(Vec::as_slice).unwrap_or_default();
            for &j in js[js.partition_point(|&j| j < blo)..]
                .iter()
                .take_while(|&&j| j < bhi)
            {
                let k = prev.get(&j).copied().unwrap_or(0) + 1;
                next.insert(j + 1, k);
                if k > best {
                    (ai, bj, best) = (i + 1 - k, j + 1 - k, k);
                }
            }
            prev = next;
        }
        if best > 0 {
            out.push((ai, bj, best));
            if alo < ai && blo < bj {
                queue.push((alo, ai, blo, bj));
            }
            if ai + best < ahi && bj + best < bhi {
                queue.push((ai + best, ahi, bj + best, bhi));
            }
        }
    }
    out.sort_unstable();
    let mut merged: Vec<(usize, usize, usize)> = vec![];
    for (a, b, n) in out {
        if let Some(last) = merged.last_mut() {
            if last.0 + last.2 == a && last.1 + last.2 == b {
                last.2 += n;
                continue;
            }
        }
        merged.push((a, b, n));
    }
    merged
}
fn score_counts(lines: &[ScriptLine], tr: &NormalizedTranscript) -> Vec<(usize, Option<[f64; 2]>)> {
    let mut chars = vec![];
    let mut owner = vec![];
    for (i, l) in lines.iter().enumerate() {
        for c in l.kana.chars() {
            chars.push(c);
            owner.push(i);
        }
    }
    let target: Vec<_> = tr.text.chars().collect();
    let mut hits = vec![(0, None::<[f64; 2]>); lines.len()];
    for (a, b, n) in blocks(&chars, &target) {
        for (&line, &t) in owner[a..a + n].iter().zip(&tr.times[b..b + n]) {
            let (count, span) = &mut hits[line];
            *count += 1;
            *span = Some(span.map_or([t, t], |[lo, hi]| [lo.min(t), hi.max(t)]));
        }
    }
    hits
}
fn local_best_count(line: &str, tr: &NormalizedTranscript) -> (usize, Option<[f64; 2]>) {
    let a: Vec<_> = line.chars().collect();
    let b: Vec<_> = tr.text.chars().collect();
    let l = a.len();
    let wd = (l + 2).max(3 * l / 2);
    let step = (l / 4).max(1);
    let end = b.len().saturating_add(step).saturating_sub(wd).max(1);
    let mut best = (0, None);
    for start in (0..end).step_by(step) {
        let slice = &b[start..b.len().min(start + wd)];
        let bs = blocks(&a, slice);
        let n: usize = bs.iter().map(|v| v.2).sum();
        if n > best.0 {
            let first = bs[0];
            let last = bs[bs.len() - 1];
            best = (
                n,
                Some([
                    tr.times[start + first.1],
                    tr.times[start + last.1 + last.2 - 1],
                ]),
            );
        }
    }
    best
}
fn round3(x: f64) -> f64 {
    format!("{x:.3}").parse().unwrap_or(x)
}

const ASR_TAKE_EDGE_ROUNDING_TOLERANCE_S: f64 = 0.001;
fn transcript_within_source_spans(
    tr: &NormalizedTranscript,
    spans: &[[f64; 2]],
    segment_ends: Option<&[f64]>,
) -> NormalizedTranscript {
    let (text, times) = tr
        .text
        .chars()
        .zip(tr.times.iter().copied())
        .enumerate()
        .filter_map(|(index, (c, t))| {
            spans
                .iter()
                .any(|s| {
                    if let Some(ends) = segment_ends {
                        return t < s[1] && ends[index] > s[0];
                    }
                    s[0] - ASR_TAKE_EDGE_ROUNDING_TOLERANCE_S <= t
                        && t <= s[1] + ASR_TAKE_EDGE_ROUNDING_TOLERANCE_S
                })
                .then_some((c, t))
        })
        .unzip();
    NormalizedTranscript { text, times }
}
pub fn line_match_with_takes(
    lines: &[ScriptLine],
    final_transcript: &NormalizedTranscript,
    raw_transcript: &NormalizedTranscript,
    takes: &BTreeMap<usize, TakeBaseline>,
) -> Result<(Vec<LineItem>, LineStatistics)> {
    match_segments(lines, final_transcript, raw_transcript, takes, None)
}

pub(crate) fn match_segments(
    lines: &[ScriptLine],
    final_transcript: &NormalizedTranscript,
    raw_transcript: &NormalizedTranscript,
    takes: &BTreeMap<usize, TakeBaseline>,
    segment_ends: Option<&[f64]>,
) -> Result<(Vec<LineItem>, LineStatistics)> {
    if segment_ends.is_some_and(|ends| ends.len() != raw_transcript.times.len()) {
        return Err(Error::new("source segment timing count mismatch"));
    }
    if lines.is_empty() || lines.iter().any(|l| l.kana.is_empty()) {
        return Err(Error::new(
            "script must contain nonempty normalized kana lines",
        ));
    }
    for tr in [final_transcript, raw_transcript] {
        validate_transcript(tr)?;
    }
    let sf = score_counts(lines, final_transcript);
    let sr = score_counts(lines, raw_transcript);
    let mut rows = vec![];
    for (i, l) in lines.iter().enumerate() {
        let (mut final_hits, ta) = sf[i];
        let take = takes.get(&l.line);
        let taken =
            take.map(|t| transcript_within_source_spans(raw_transcript, &t.spans, segment_ends));
        let raw_for_line = taken.as_ref().unwrap_or(raw_transcript);
        let (mut raw_hits, tb) = taken
            .as_ref()
            .map_or(sr[i], |tr| score_counts(std::slice::from_ref(l), tr)[0]);
        let n = l.kana.chars().count();
        let ratio = |hits: usize| hits as f64 / n as f64;
        let (a, b) = (ratio(final_hits), ratio(raw_hits));
        let mut row = LineItem {
            line: l.line,
            nkana: n,
            final_score: round3(a),
            raw_score: round3(b),
            final_t: ta,
            raw_t: tb,
            text: l.text.chars().take(40).collect(),
            final_local: None,
            raw_local: None,
            final_local_t: None,
            raw_local_t: None,
            final_s: a,
            raw_s: b,
            raw_used_by_final_frac: None,
            raw_take: take.map(|t| t.answer_id.clone()),
        };
        if n >= 6
            && ((final_hits as u128) * 2 < n as u128 || missing_fifth(final_hits, raw_hits, n))
        {
            let (la, lta) = local_best_count(&l.kana, final_transcript);
            let (lb, ltb) = local_best_count(&l.kana, raw_for_line);
            row.final_local = Some(round3(ratio(la)));
            row.raw_local = Some(round3(ratio(lb)));
            row.final_local_t = Some(lta);
            row.raw_local_t = Some(ltb);
            final_hits = final_hits.max(la);
            raw_hits = raw_hits.max(lb);
            row.final_s = ratio(final_hits);
            row.raw_s = ratio(raw_hits);
        }
        let missing = n >= 6
            && (raw_hits as u128) * 5 >= (n as u128) * 3
            && missing_fifth(final_hits, raw_hits, n);
        rows.push((row, missing));
    }
    let all: usize = rows.iter().map(|(r, _)| r.nkana).sum();
    let stats = LineStatistics {
        n_lines: rows.len(),
        char_match_final: python_float_sum(
            rows.iter().map(|(r, _)| r.final_score * r.nkana as f64),
        ) / all as f64,
        char_match_raw: python_float_sum(rows.iter().map(|(r, _)| r.raw_score * r.nkana as f64))
            / all as f64,
        n_low_final: rows
            .iter()
            .filter(|(r, _)| r.nkana >= 6 && r.final_score < 0.5)
            .count(),
    };
    Ok((
        rows.into_iter()
            .filter_map(|(row, missing)| missing.then_some(row))
            .collect(),
        stats,
    ))
}

fn missing_fifth(final_hits: usize, raw_hits: usize, kana: usize) -> bool {
    (raw_hits.saturating_sub(final_hits) as u128) * 5 >= kana as u128
}
fn covered(segments: &[SourceSegment], t0: Option<f64>, t1: Option<f64>) -> Option<f64> {
    let (t0, t1) = (t0?, t1?);
    let mut spans: Vec<_> = segments
        .iter()
        .map(|s| ((s.t0 + s.off_s).max(t0), (s.t1 + s.off_s).min(t1)))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let (mut total, mut end) = (0.0, t0);
    for (a, b) in spans {
        let start = a.max(end);
        if b > start {
            total += b - start;
            end = b;
        }
    }
    Some((total / (t1 - t0).max(1e-9)).min(1.0))
}
fn m1_raw_interval(m: &LineItem) -> Option<[f64; 2]> {
    if m.raw_local.unwrap_or(0.0) > m.raw_score {
        if let Some(Some(v)) = m.raw_local_t {
            return Some(v);
        }
    }
    m.raw_t
}

pub fn add_m1_source_coverage(items: &mut [LineItem], segments: Option<&[SourceSegment]>) {
    for item in items {
        let interval = m1_raw_interval(item);
        item.raw_used_by_final_frac = Some(segments.and_then(|segments| {
            covered(segments, interval.map(|x| x[0]), interval.map(|x| x[1]))
        }));
    }
}

fn python_float_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut sum = 0.0_f64;
    let mut compensation = 0.0_f64;
    for (index, x) in values.into_iter().enumerate() {
        if index == 0 {
            sum = 0.0 + x;
            continue;
        }
        let total = sum + x;
        compensation += if sum.abs() >= x.abs() {
            (sum - total) + x
        } else {
            (x - total) + sum
        };
        sum = total;
    }
    if compensation != 0.0 && compensation.is_finite() {
        sum + compensation
    } else {
        sum
    }
}

#[cfg(test)]
mod rounding_tests {
    #[test]
    fn python_binary_decimal_rounding() {
        assert_eq!(super::round3(1.0 / 2000.0), 0.001);
        assert_eq!(super::round3(0.0625), 0.062);
        assert_eq!(super::round3(0.1875), 0.188);
    }
}
