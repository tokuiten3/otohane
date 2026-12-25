use otohane_plan::timeline::{Seam, TimelineIr};
use otohane_render::types::*;
use otohane_render::{Error, Result};
use std::collections::{BTreeMap, HashMap};

const SR: f64 = 48000.0;

pub fn validate_transcript(tr: &NormalizedTranscript) -> Result<()> {
    if tr.text.chars().count() != tr.times.len() {
        return Err(Error::value(
            "transcript text and character times must have equal length",
        ));
    }
    if tr.times.iter().any(|t| !t.is_finite()) {
        return Err(Error::value("transcript character times must be finite"));
    }
    Ok(())
}
fn neighboring_values(v: &mut [f64], index: usize) -> (f64, Option<f64>) {
    let (_, &mut low, rest) = v.select_nth_unstable_by(index, f64::total_cmp);
    let high = rest.iter().copied().min_by(f64::total_cmp);
    (low, high)
}
fn percentile(v: &mut [f64], q: f64) -> f64 {
    let p = (v.len() - 1) as f64 * q;
    let (low, high) = neighboring_values(v, p as usize);
    let Some(high) = high else { return low };
    let f = p.fract();
    if f >= 0.5 {
        high - (high - low) * (1.0 - f)
    } else {
        low + (high - low) * f
    }
}
fn rms_db<T>(frame: &[T], sample: impl Fn(&T) -> f64) -> f64 {
    let squares: Vec<_> = frame
        .iter()
        .map(sample)
        .map(|value| value * value)
        .collect();
    10.0 * (otohane_render::numeric::sum64(&squares) / frame.len() as f64 + 1e-20).log10()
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
#[cfg(test)]
mod rounding_tests {
    #[test]
    fn python_binary_decimal_rounding() {
        assert_eq!(super::round3(1.0 / 2000.0), 0.001);
        assert_eq!(super::round3(0.0625), 0.062);
        assert_eq!(super::round3(0.1875), 0.188);
    }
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
        return Err(Error::value("source segment timing count mismatch"));
    }
    if lines.is_empty() || lines.iter().any(|l| l.kana.is_empty()) {
        return Err(Error::value(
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
        char_match_final: otohane_render::numeric::python_float_sum(
            rows.iter().map(|(r, _)| r.final_score * r.nkana as f64),
        ) / all as f64,
        char_match_raw: otohane_render::numeric::python_float_sum(
            rows.iter().map(|(r, _)| r.raw_score * r.nkana as f64),
        ) / all as f64,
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
pub fn covered(segments: &[SourceSegment], t0: Option<f64>, t1: Option<f64>) -> Option<f64> {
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
pub fn m1_raw_interval(m: &LineItem) -> Option<[f64; 2]> {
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

pub const M1_SOURCE_KEPT_FRACTION: f64 = 0.99;
const FS: isize = 8000;
const W: usize = 4000;
const TOL: isize = 48;

pub type AlignmentWindow = (usize, Option<isize>, f64);

use otohane_dsp::ncc::{Signal, Workspace};

pub fn align(mut f: &[f64], mut r: &[f64]) -> Result<(Vec<AlignmentWindow>, f64)> {
    align_stream(&mut f, &mut r)
}

fn read_error() -> Error {
    Error::value("invalid cutcheck PCM")
}

fn align_stream(f: &mut impl Signal, r: &mut impl Signal) -> Result<(Vec<AlignmentWindow>, f64)> {
    let mut lv = Vec::new();
    for i in 0..f.sample_count() / W {
        lv.push(rms_db(
            f.read(i * W..(i + 1) * W).ok_or_else(read_error)?,
            |&v| v,
        ));
    }
    let mut nz: Vec<_> = lv.iter().copied().filter(|x| *x > -200.0).collect();
    if nz.is_empty() {
        return Err(Error::value("voice has no nonzero alignment windows"));
    }
    let floor = percentile(&mut nz, 0.1);
    let mut out = vec![];
    let mut prev: Option<isize> = None;
    let quiet = |i: usize| lv[i] < floor + 3.0;

    static ALIGNMENT: std::sync::OnceLock<otohane_foundation::execution::Semaphore> =
        std::sync::OnceLock::new();
    let _permit = ALIGNMENT
        .get_or_init(|| otohane_foundation::execution::Semaphore::new(std::num::NonZeroUsize::MIN))
        .acquire();
    let mut search = Workspace::default();
    let len = r.sample_count();
    for i in 0..lv.len() {
        let pos = i * W;
        if quiet(i) {
            out.push((pos, None, 0.0));
            continue;
        }
        let mut best = (0isize, 0.0);
        let query = f.read(pos..pos + W).ok_or_else(read_error)?;
        if let Some(off) = prev {
            let center = pos as isize + off;
            let a = (center - 15 * FS).max(0) as usize;
            let b = (center + W as isize + 90 * FS).clamp(0, len as isize) as usize;
            if a <= b {
                let (k, c) = search
                    .search(r, query, a..b, usize::try_from(center).ok())
                    .ok_or_else(read_error)?;
                best = (a as isize + k as isize - pos as isize, c);
            }
        }
        if best.1 < 0.75 {
            let (k, c) = search
                .search(r, query, 0..len, None)
                .ok_or_else(read_error)?;
            if c > best.1 {
                best = (k as isize - pos as isize, c);
            }
        }
        let offset = (best.1 >= 0.6).then_some(best.0);
        prev = offset.or(prev);
        out.push((pos, offset, best.1));
    }
    Ok((out, floor))
}
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct Segment {
    pub off: isize,
    pub start: usize,
    pub end: usize,
    pub win: Vec<(usize, f64)>,
}
pub fn segments(al: &[(usize, Option<isize>, f64)]) -> Vec<Segment> {
    let mut segs: Vec<Segment> = vec![];
    for &(pos, off, c) in al {
        if let Some(off) = off {
            if let Some(last) = segs.last_mut() {
                if (off - last.off).abs() <= TOL {
                    last.end = pos + W;
                    last.win.push((pos, c));
                    continue;
                }
            }
            segs.push(Segment {
                off,
                start: pos,
                end: pos + W,
                win: vec![(pos, c)],
            });
        }
    }
    let mut keep: Vec<Segment> = vec![];
    for (i, s) in segs.iter().enumerate() {
        if s.win.len() == 1 {
            let sandwich =
                i > 0 && i + 1 < segs.len() && (segs[i - 1].off - segs[i + 1].off).abs() <= TOL;
            if sandwich || s.win[0].1 < 0.97 {
                continue;
            }
        }
        if let Some(last) = keep.last_mut() {
            if (s.off - last.off).abs() <= TOL {
                last.end = s.end;
                last.win.extend_from_slice(&s.win);
                continue;
            }
        }
        keep.push(s.clone());
    }
    keep
}
pub fn split(
    mut f: &[f64],
    mut r: &[f64],
    s: usize,
    e: usize,
    oa: isize,
    ob: isize,
    fl: usize,
) -> usize {
    split_stream(&mut f, &mut r, s, e, oa, ob, fl).expect("checked slice ranges")
}
pub fn refine(mut f: &[f64], mut r: &[f64], a: &Segment, b: &Segment) -> usize {
    refine_stream(&mut f, &mut r, a, b).expect("checked slice ranges")
}
fn fr_ncc_stream(
    f: &mut impl Signal,
    r: &mut impl Signal,
    s: usize,
    e: usize,
    off: isize,
    fl: usize,
) -> Result<Vec<f64>> {
    if e < s || fl == 0 || e - s < fl {
        return Ok(vec![]);
    }
    (s..=e - fl)
        .step_by(fl)
        .map(|t| {
            let ro = t as isize + off;
            if ro < 0 || ro as usize + fl > r.sample_count() || t + fl > f.sample_count() {
                return Ok(0.0);
            }
            let a = f.read(t..t + fl).ok_or_else(read_error)?;
            let b = r
                .read(ro as usize..ro as usize + fl)
                .ok_or_else(read_error)?;
            let am = a.iter().sum::<f64>() / fl as f64;
            let bm = b.iter().sum::<f64>() / fl as f64;
            let (mut aa, mut bb, mut ab) = (0.0, 0.0, 0.0);
            for (&x, &y) in a.iter().zip(b) {
                let x = x - am;
                let y = y - bm;
                aa += x * x;
                bb += y * y;
                ab += x * y;
            }
            let d = (aa * bb).sqrt();
            Ok(if d > 0.0 { ab / d } else { 0.0 })
        })
        .collect()
}
fn split_stream(
    f: &mut impl Signal,
    r: &mut impl Signal,
    s: usize,
    e: usize,
    oa: isize,
    ob: isize,
    fl: usize,
) -> Result<usize> {
    let a = fr_ncc_stream(f, r, s, e, oa, fl)?;
    let b = fr_ncc_stream(f, r, s, e, ob, fl)?;
    if a.is_empty() {
        return Ok((s + e) / 2);
    }
    let mut best = (f64::NEG_INFINITY, 0);
    for k in 0..=a.len() {
        let v = a[..k].iter().sum::<f64>() + b[k..].iter().sum::<f64>();
        if v > best.0 {
            best = (v, k);
        }
    }
    Ok(s + best.1 * fl)
}
fn refine_stream(
    f: &mut impl Signal,
    r: &mut impl Signal,
    a: &Segment,
    b: &Segment,
) -> Result<usize> {
    let s = a.end - W;
    let e = b.start + W;
    let t = split_stream(f, r, s, e, a.off, b.off, 160)?;
    split_stream(
        f,
        r,
        s.max(t.saturating_sub(320)),
        e.min(t + 320),
        a.off,
        b.off,
        20,
    )
}
fn median(v: &mut [f64]) -> f64 {
    let even = v.len().is_multiple_of(2);
    let (low, high) = neighboring_values(v, (v.len() - 1) / 2);
    if even {
        (low + high.expect("even sample has an upper middle value")) / 2.0
    } else {
        low
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClickMeasurement {
    pub frame: usize,
    pub ratio: f64,
    pub level_db: f64,
    pub floor_db: f64,
}

impl ClickMeasurement {
    fn qualifies(&self) -> bool {
        is_click(self.ratio, self.level_db, self.floor_db)
    }
}

pub(crate) fn is_click(ratio: f64, level_db: f64, floor_db: f64) -> bool {
    ratio > 1.2 && level_db > floor_db + 12.0
}

pub(crate) const JOIN_POINT_TOLERANCE_SECONDS: f64 = 0.001;

pub(crate) fn join_contains_click(start: i64, end: i64, at: i64, rate: f64) -> bool {
    let tol = (JOIN_POINT_TOLERANCE_SECONDS * rate).round() as i64;
    start.saturating_sub(tol) <= at && at <= end.saturating_add(tol)
}

pub(crate) fn edited_seams(ir: &TimelineIr) -> impl Iterator<Item = Seam> + '_ {
    ir.seams().iter().copied().filter(|seam| {
        let i = seam.boundary_index;
        match (ir.items()[i].voice(), ir.items()[i + 1].voice()) {
            (Some(left), Some(right)) => {
                left.material().bundle() != right.material().bundle()
                    || left.source().end() != right.source().start()
            }
            (None, None) => false,
            _ => true,
        }
    })
}

pub(crate) fn seam_bounds(seam: Seam) -> (i64, i64) {
    let at = seam.at.value();
    seam.affected().map_or((at, at), |range| {
        (range.start().value(), range.end().value())
    })
}

fn click_measurement<T>(
    pcm: &[T],
    sample: impl Fn(&T) -> f64,
    transition: usize,
    left: usize,
    right: usize,
) -> Option<ClickMeasurement> {
    if !(left <= transition && transition <= right && right < pcm.len()) {
        return None;
    }
    let last = pcm.len() - 1;
    let a = left.saturating_sub(480).max(1);
    let b = right.saturating_add(480).min(last);
    let (first_end, second_start) = if right - left > 28800 {
        (
            left.saturating_add(480).min(b),
            right.saturating_sub(480).max(1),
        )
    } else {
        (b, b)
    };
    if a >= first_end {
        return None;
    }
    let mut frame = a;
    let mut delta = 0.0;
    for index in (a..first_end).chain(second_start..b) {
        let difference = (sample(&pcm[index]) - sample(&pcm[index - 1])).abs();
        if difference > delta {
            frame = index;
            delta = difference;
        }
    }

    let mut reference: Vec<_> = [
        &pcm[left.saturating_sub(48000)..left],
        &pcm[right..right.saturating_add(48000).min(pcm.len())],
    ]
    .into_iter()
    .flat_map(|part| part.windows(2))
    .map(|pair| (sample(&pair[1]) - sample(&pair[0])).abs())
    .collect();
    let ratio = if reference.is_empty() {
        0.0
    } else {
        delta / (percentile(&mut reference, 0.99) + 1e-20)
    };
    let level = &pcm[frame.saturating_sub(480)..frame.saturating_add(480).min(pcm.len())];
    let energy = level
        .iter()
        .map(&sample)
        .map(|value| value * value)
        .sum::<f64>();
    let level_db = 10.0 * (energy / level.len() as f64 + 1e-20).log10();
    let local =
        &pcm[transition.saturating_sub(144000)..transition.saturating_add(144000).min(pcm.len())];
    let mut floor: Vec<_> = local
        .as_chunks::<960>()
        .0
        .iter()
        .map(|frame| rms_db(frame, &sample))
        .filter(|x| *x > -200.0)
        .collect();
    let floor_db = if floor.is_empty() {
        -200.0
    } else {
        percentile(&mut floor, 0.1)
    };
    Some(ClickMeasurement {
        frame,
        ratio,
        level_db,
        floor_db,
    })
}

pub(crate) fn downmix([left, right]: &[f64; 2]) -> f64 {
    f64::from((*left as f32 + *right as f32) / 2.0)
}

fn rendered_click_measurement(
    stereo: &[[f64; 2]],
    transition: usize,
    left: usize,
    right: usize,
) -> Option<ClickMeasurement> {
    let downmix = click_measurement(stereo, downmix, transition, left, right)?;
    if downmix.qualifies() {
        return Some(downmix);
    }

    // A downmix can cancel a transient. Measure each channel against its own floor.
    let strongest = [0, 1]
        .into_iter()
        .filter_map(|channel| {
            click_measurement(stereo, |frame| frame[channel], transition, left, right)
        })
        .filter(ClickMeasurement::qualifies)
        .max_by(|a, b| a.ratio.total_cmp(&b.ratio));
    Some(strongest.unwrap_or(downmix))
}

pub(crate) fn measure_cut_defects(
    rendered_8k: &mut impl Signal,
    source_8k: &mut impl Signal,
    rendered: &crate::physical_qc::IdentifiedPcm<'_>,
    ir: &TimelineIr,
) -> Result<AlignmentMetrics> {
    if rendered.len() < 24_000
        || rendered_8k.sample_count() != rendered.len().div_ceil(6)
        || source_8k.sample_count() < 4_000
    {
        return Err(Error::value("invalid cutcheck PCM"));
    }
    let (aligned, _) = align_stream(rendered_8k, source_8k)?;
    aligned_cut_metrics(rendered, rendered_8k, source_8k, &aligned, ir)
}

fn seam_matches_offsets(ir: &TimelineIr, seam: Seam, offsets: [isize; 2]) -> bool {
    let (before, after) = ir.items().split_at(seam.boundary_index + 1);
    let clips = [
        before.iter().rev().find_map(|item| item.voice()),
        after.iter().find_map(|item| item.voice()),
    ];
    clips.into_iter().zip(offsets).all(|(clip, offset)| {
        clip.is_some_and(|clip| {
            let planned = clip.source().start().value() - clip.program().start().value();
            planned.abs_diff(offset as i64 * 6) <= 6 * TOL as u64
        })
    })
}

fn click_at(
    rendered: &crate::physical_qc::IdentifiedPcm<'_>,
    t: usize,
    left: usize,
    right: usize,
    channels: bool,
) -> Result<Option<ClickMeasurement>> {
    let start = left.saturating_sub(48000).min(t.saturating_sub(144000));
    let end = right
        .saturating_add(48000)
        .max(t.saturating_add(144000))
        .min(rendered.len());
    if start >= end || left > t || t > right {
        return Ok(None);
    }
    let data = rendered
        .stereo(start..end)
        .map_err(|_| Error::value("click PCM read failed"))?;
    let mut result = if channels {
        rendered_click_measurement(&data, t - start, left - start, right - start)
    } else {
        click_measurement(&data, downmix, t - start, left - start, right - start)
    };
    if let Some(c) = &mut result {
        c.frame += start;
    }
    Ok(result)
}

fn aligned_cut_metrics(
    rendered: &crate::physical_qc::IdentifiedPcm<'_>,
    f: &mut impl Signal,
    r: &mut impl Signal,
    al: &[(usize, Option<isize>, f64)],
    ir: &TimelineIr,
) -> Result<AlignmentMetrics> {
    let segs = segments(al);
    if segs.is_empty() {
        return Err(Error::value(
            "voice could not be aligned to any source segment",
        ));
    }
    let mut junctions = vec![];
    for pair in segs.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        if (b.off - a.off).abs() <= TOL {
            continue;
        }
        let t8 = refine_stream(f, r, a, b)?;
        let t = t8 * 6;
        let s0 = a.start.max(t8.saturating_sub(8000));
        let s1 = b.end.min(t8 + 8000);
        let va = fr_ncc_stream(f, r, s0, s1, a.off, 160)?;
        let vb = fr_ncc_stream(f, r, s0, s1, b.off, 160)?;
        let ta = va
            .iter()
            .enumerate()
            .filter(|(k, v)| s0 + k * 160 < t8 && **v >= 0.9)
            .map(|(k, _)| (s0 + (k + 1) * 160) * 6)
            .next_back()
            .unwrap_or(t)
            .min(t);
        let tb = vb
            .iter()
            .enumerate()
            .find(|(k, v)| s0 + k * 160 >= t8 && **v >= 0.9)
            .map(|(k, _)| (s0 + k * 160) * 6)
            .unwrap_or(t)
            .max(t);
        let mut click = click_at(rendered, t, ta, tb, false)?
            .ok_or_else(|| Error::value("invalid click measurement range"))?;
        if !click.qualifies() {
            // Periodic material can put the inferred transition away from the edit.
            // Check rendered channels at timeline seams that agree with the source offsets.
            let transition_window = (a.end - W) * 6..=(b.start + W) * 6;
            for seam in edited_seams(ir)
                .filter(|seam| transition_window.contains(&(seam.at.value() as usize)))
                .filter(|&seam| seam_matches_offsets(ir, seam, [a.off, b.off]))
            {
                let (left, right) = seam_bounds(seam);
                if let Some(candidate) = click_at(
                    rendered,
                    seam.at.value() as usize,
                    left as usize,
                    right as usize,
                    true,
                )?
                .filter(|c| c.qualifies() && join_contains_click(left, right, c.frame as i64, SR))
                {
                    if !click.qualifies() || candidate.ratio >= click.ratio {
                        click = candidate;
                    }
                }
            }
        }
        junctions.push(JunctionItem {
            t: t as f64 / 48000.0,
            trans_s: [ta as f64 / 48000.0, tb as f64 / 48000.0],
            click_at: click.frame as f64 / SR,
            raw_t: (t8 as isize + a.off) as f64 / 8000.0,
            raw_t_after: (t8 as isize + b.off) as f64 / 8000.0,
            jump_s: (b.off - a.off) as f64 / 8000.0,
            click: click.ratio,
            level_db: click.level_db,
            floor_db: click.floor_db,
            ncc_a: median(&mut a.win.iter().map(|x| x.1).collect::<Vec<_>>()),
            ncc_b: median(&mut b.win.iter().map(|x| x.1).collect::<Vec<_>>()),
            nwin_a: a.win.len(),
            nwin_b: b.win.len(),
        });
    }
    let mut ws = vec![];
    for (i, s) in segs.iter().enumerate() {
        for &(pos, c) in &s.win {
            if c >= 0.85 {
                ws.push((
                    pos as isize + s.off,
                    pos as isize + s.off + W as isize,
                    i,
                    pos,
                ));
            }
        }
    }
    ws.sort();
    let mut overlaps: indexmap::IndexMap<(usize, usize), (isize, usize, usize, isize)> =
        indexmap::IndexMap::new();
    for (i, &(start, end, segment, pos)) in ws.iter().enumerate() {
        for &(other_start, other_end, other_segment, other_pos) in
            ws[i + 1..].iter().take_while(|w| w.0 < end)
        {
            if segment == other_segment {
                continue;
            }
            let key = (segment.min(other_segment), segment.max(other_segment));
            overlaps.entry(key).or_insert((0, pos, other_pos, start)).0 +=
                end.min(other_end) - other_start;
        }
    }
    let dup = overlaps
        .into_iter()
        .filter(|(_, v)| v.0 >= 2400)
        .map(|(k, v)| DuplicateItem {
            seg_pair: [k.0, k.1],
            overlap_s: v.0 as f64 / 8000.0,
            t_a: v.1 as f64 / 8000.0,
            t_b: v.2 as f64 / 8000.0,
            raw_t: v.3 as f64 / 8000.0,
        })
        .collect();
    let mut matched: Vec<_> = al.iter().filter_map(|x| x.1.map(|_| x.2)).collect();
    Ok(AlignmentMetrics {
        m2: dup,
        m5: junctions
            .iter()
            .filter(|j| is_click(j.click, j.level_db, j.floor_db))
            .cloned()
            .collect(),
        junc: junctions,
        align: AlignmentSummary {
            n_win: al.len(),
            n_matched: matched.len(),
            n_gated: al.iter().filter(|x| x.1.is_none() && x.2 == 0.0).count(),
            ncc_median: median(&mut matched),
            n_segments: segs.len(),
        },
        segments: segs
            .iter()
            .map(|s| SourceSegment {
                t0: s.start as f64 / 8000.0,
                t1: s.end as f64 / 8000.0,
                off_s: s.off as f64 / 8000.0,
                n: s.win.len(),
            })
            .collect(),
    })
}
#[cfg(test)]
mod click_tests {
    use super::{click_measurement, is_click, join_contains_click, rendered_click_measurement, SR};

    #[test]
    fn cal16_measures_an_actual_peak_and_attributes_only_inside_the_join_margin() {
        let mut mono = vec![0.001; 144_000];
        let join = 72_000;
        let frame = join + 48;
        mono[frame] = 0.8;
        let click = click_measurement(&mono, |&sample| sample, join, join, join).unwrap();
        assert_eq!(click.frame, frame);
        assert!(is_click(click.ratio, click.level_db, click.floor_db));
        assert!(join_contains_click(
            join as i64,
            join as i64,
            frame as i64,
            SR
        ));
        assert!(!join_contains_click(
            join as i64,
            join as i64,
            frame as i64 + 1,
            SR
        ));
        assert!(!is_click(1.2, -30.0, -60.0));
        assert!(!is_click(2.0, -48.0, -60.0));
        println!(
            "CAL-16 peak at {}, floor {:.1} dB and level {:.1} dB",
            click.frame, click.floor_db, click.level_db,
        );
    }

    proptest::proptest! {
        #![proptest_config(proptest::test_runner::Config::with_cases(48))]

        #[test]
        fn m5_detects_a_seam_click_whatever_the_other_channel_carries(
            impulse in 0.1_f64..0.9,
            right_gain in -1.0_f64..=1.0,
            offset in 0_usize..48,
        ) {
            let join = 72_000;
            let frame = join + offset;
            let measure = |pulse: [f64; 2]| {
                let mut stereo = vec![[0.001; 2]; 144_000];
                for (channel, impulse) in pulse.into_iter().enumerate() {
                    stereo[frame - 1][channel] += impulse;
                    stereo[frame][channel] -= impulse;
                }
                rendered_click_measurement(&stereo, join, join, join).unwrap()
            };
            let click = measure([impulse, right_gain * impulse]);
            proptest::prop_assert!(is_click(click.ratio, click.level_db, click.floor_db));
            proptest::prop_assert_eq!(click.frame, frame);
            let silent = measure([0.0, 0.0]);
            proptest::prop_assert!(!is_click(silent.ratio, silent.level_db, silent.floor_db));
        }
    }
}
