use serde::Serialize;

pub const LINE_GAP_NO_VOICE_SECONDS: f64 = 12.0;
pub const LINE_GAP_KEEP_AFTER_SECONDS: f64 = 0.9;
pub const LINE_GAP_KEEP_BEFORE_SECONDS: f64 = 1.6;
pub const LINE_GAP_CUT_SNAP_SECONDS: f64 = 0.5;
pub const LINE_GAP_MIX_WINDOW_SECONDS: f64 = 0.02;

fn merge(mut v: Vec<(i64, i64)>) -> Vec<(i64, i64)> {
    v.retain(|s| s.1 > s.0);
    v.sort();
    let mut out: Vec<(i64, i64)> = Vec::new();
    for (a, b) in v {
        match out.last_mut() {
            Some(last) if a <= last.1 => last.1 = last.1.max(b),
            _ => out.push((a, b)),
        }
    }
    out
}

fn minus(a: &[(i64, i64)], b: &[(i64, i64)]) -> Vec<(i64, i64)> {
    let mut out = Vec::new();
    for &(start, end) in a {
        let mut at = start;
        for &(lo, hi) in b {
            if hi <= at || lo >= end {
                continue;
            }
            if lo > at {
                out.push((at, lo));
            }
            at = at.max(hi);
        }
        if at < end {
            out.push((at, end));
        }
    }
    out
}

fn longest(v: &[(i64, i64)]) -> (i64, i64) {
    v.iter()
        .copied()
        .max_by_key(|s| (s.0.abs_diff(s.1), std::cmp::Reverse(s.0)))
        .unwrap_or((0, 0))
}

/// Centre frame of the quietest whole window inside the range. Ties go to the earliest window unless
/// `prefer_late` is set.
pub(crate) fn quietest_window<T>(
    window: i64,
    levels: &[T],
    (lo, hi): (i64, i64),
    prefer_late: bool,
    db: impl Fn(&T) -> f64,
) -> Option<i64> {
    if window <= 0 {
        return None;
    }
    let first = (lo.max(0) as u64).div_ceil(window as u64) as i64;
    (first..(hi / window).min(levels.len() as i64))
        .map(|index| (index, db(&levels[index as usize])))
        .min_by(|a, b| {
            a.1.total_cmp(&b.1).then(if prefer_late {
                b.0.cmp(&a.0)
            } else {
                a.0.cmp(&b.0)
            })
        })
        .map(|(index, _)| index * window + window / 2)
}

#[derive(Clone, Debug, PartialEq)]
pub struct GapRun {
    pub program: Vec<(i64, i64)>,
    pub no_voice: (i64, i64),
    pub silent: (i64, i64),
}

/// Source audio from `source_start` played over the `program` frames.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClipSpan {
    pub program: (i64, i64),
    pub source_start: i64,
}

impl ClipSpan {
    pub fn source_offset(self) -> i64 {
        self.source_start - self.program.0
    }
}

pub fn to_program(clips: &[ClipSpan], a: i64, b: i64) -> Vec<(i64, i64)> {
    clips
        .iter()
        .filter_map(|clip| {
            let (p0, p1) = (i128::from(clip.program.0), i128::from(clip.program.1));
            let s0 = i128::from(clip.source_start);
            let (lo, hi) = (i128::from(a).max(s0), i128::from(b).min(s0 + p1 - p0));
            (lo < hi).then(|| ((p0 + lo - s0) as i64, (p0 + hi - s0) as i64))
        })
        .collect()
}

pub fn gap_run(
    clips: &[ClipSpan],
    gap: (i64, i64),
    voice: &[(i64, i64)],
    se: &[(i64, i64)],
) -> GapRun {
    let to_program = |a: i64, b: i64| to_program(clips, a, b);
    let program = merge(to_program(gap.0, gap.1));
    let voiced = merge(
        voice
            .iter()
            .flat_map(|&(a, b)| to_program(a.max(gap.0), b.min(gap.1)))
            .collect(),
    );
    let free = minus(&program, &voiced);
    let no_voice = longest(&free);
    let silent = longest(&minus(&[no_voice], &merge(se.to_vec())));
    GapRun {
        program,
        no_voice,
        silent,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct DeleteCandidate {
    pub source: (i64, i64),
    pub program: (i64, i64),
}

pub fn shorten_proposal(
    run: &GapRun,
    clips: &[ClipSpan],
    protect: &[(i64, i64)],
    levels: Option<(i64, &[Option<f64>])>,
    rate: f64,
) -> Option<DeleteCandidate> {
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let r = |s: f64| (s * rate).round() as i64;
    let (a, b) = (
        run.no_voice.0.checked_add(r(LINE_GAP_KEEP_AFTER_SECONDS))?,
        run.no_voice
            .1
            .checked_sub(r(LINE_GAP_KEEP_BEFORE_SECONDS))?,
    );
    let (a, b) = longest(&minus(&[(a, b)], &merge(protect.to_vec())));
    if b <= a {
        return None;
    }
    let snap = r(LINE_GAP_CUT_SNAP_SECONDS);
    let quietest = |lo: i64, hi: i64| {
        let (window, levels) = levels?;
        quietest_window(window, levels, (lo, hi), false, |level| {
            level.unwrap_or(f64::NEG_INFINITY)
        })
    };
    let start = quietest(a, a.saturating_add(snap).min(b)).unwrap_or(a);
    let end = quietest(b.saturating_sub(snap).max(start), b)
        .filter(|e| *e > start)
        .unwrap_or(b);
    let source = |p: i64, end: bool| {
        clips
            .iter()
            .find(|clip| {
                let (first, last) = clip.program;
                if end {
                    first < p && p <= last
                } else {
                    first <= p && p < last
                }
            })
            .and_then(|clip| {
                let program_start = i128::from(clip.program.0);
                i64::try_from(i128::from(clip.source_start) + i128::from(p) - program_start).ok()
            })
    };
    let (s0, s1) = (source(start, false)?, source(end, true)?);
    (s0 < s1).then_some(DeleteCandidate {
        source: (s0, s1),
        program: (start, end),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIPS: [ClipSpan; 2] = [
        ClipSpan {
            program: (0, 1000),
            source_start: 500,
        },
        ClipSpan {
            program: (1000, 3000),
            source_start: 2000,
        },
    ];

    #[test]
    fn a_gap_run_is_the_longest_unvoiced_program_span_of_the_kept_source() {
        let run = gap_run(&CLIPS, (600, 3900), &[(1200, 1300)], &[(1500, 1600)]);
        assert_eq!(run.program, [(100, 2900)]);
        assert_eq!(run.no_voice, (800, 2900));
        assert_eq!(run.silent, (1600, 2900));
    }

    #[test]
    fn a_proposal_snaps_inward_to_the_quietest_windows_outside_protected_audio() {
        let run = gap_run(&CLIPS, (600, 3900), &[(1200, 1300)], &[]);
        let propose = |levels: Option<(i64, &[Option<f64>])>| {
            shorten_proposal(&run, &CLIPS, &[(900, 1100)], levels, 100.0)
        };
        assert_eq!(
            propose(None),
            Some(DeleteCandidate {
                source: (2100, 3740),
                program: (1100, 2740),
            })
        );
        let mut levels = vec![Some(-40.0); 300];
        assert_eq!(
            propose(Some((10, &levels[..]))).unwrap().program,
            (1105, 2695)
        );
        levels[112] = Some(-60.0);
        levels[114] = Some(-60.0);
        levels[271] = None;
        assert_eq!(
            propose(Some((10, &levels[..]))),
            Some(DeleteCandidate {
                source: (2125, 3715),
                program: (1125, 2715),
            })
        );
    }
}
