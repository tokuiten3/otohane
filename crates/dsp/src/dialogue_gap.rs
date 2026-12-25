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

#[derive(Clone, Debug, PartialEq)]
pub struct GapRun {
    pub program: Vec<(i64, i64)>,
    pub no_voice: (i64, i64),
    pub silent: (i64, i64),
    pub mix_quiet: Option<i64>,
}

pub fn to_program(clips: &[(i64, i64, i64)], a: i64, b: i64) -> Vec<(i64, i64)> {
    clips
        .iter()
        .filter_map(|&(p0, p1, s0)| {
            let (p0, p1, s0) = (i128::from(p0), i128::from(p1), i128::from(s0));
            let (lo, hi) = (i128::from(a).max(s0), i128::from(b).min(s0 + p1 - p0));
            (lo < hi).then(|| ((p0 + lo - s0) as i64, (p0 + hi - s0) as i64))
        })
        .collect()
}

pub fn gap_run(
    clips: &[(i64, i64, i64)],
    gap: (i64, i64),
    voice: &[(i64, i64)],
    se: &[(i64, i64)],
    quiet: Option<(i64, &[bool])>,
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
    let mix_quiet = quiet.filter(|(w, _)| *w > 0).map(|(w, flags)| {
        let first = (no_voice.0.max(0) as u64).div_ceil(w as u64) as usize;
        let last = (no_voice.1.max(0) as u64 / w as u64) as usize;
        let covered = flags.get(first..last.min(flags.len())).unwrap_or_default();
        let (mut best, mut run) = (0, 0);
        for &quiet in covered {
            run = if quiet { run + 1 } else { 0 };
            best = best.max(run);
        }
        best * w
    });
    GapRun {
        program,
        no_voice,
        silent,
        mix_quiet,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Shorten {
    pub program: (i64, i64),
    pub source: (i64, i64),
}

pub fn shorten_proposal(
    run: &GapRun,
    clips: &[(i64, i64, i64)],
    protect: &[(i64, i64)],
    levels: Option<(i64, &[Option<f64>])>,
    rate: f64,
) -> Option<Shorten> {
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
    let quietest = |lo: i64, hi: i64| -> Option<i64> {
        let (w, l) = levels.filter(|(width, _)| *width > 0)?;
        let first = (lo.max(0) as u64).div_ceil(w as u64) as i64;
        (first..(hi / w).min(l.len() as i64))
            .filter_map(|i| Some((i, *l.get(i as usize)?)))
            .min_by(|x, y| {
                x.1.unwrap_or(f64::NEG_INFINITY)
                    .total_cmp(&y.1.unwrap_or(f64::NEG_INFINITY))
                    .then(x.0.cmp(&y.0))
            })
            .map(|(i, _)| i * w + w / 2)
    };
    let start = quietest(a, a.saturating_add(snap).min(b)).unwrap_or(a);
    let end = quietest(b.saturating_sub(snap).max(start), b)
        .filter(|e| *e > start)
        .unwrap_or(b);
    let source = |p: i64, end: bool| {
        clips
            .iter()
            .find(|c| {
                if end {
                    c.0 < p && p <= c.1
                } else {
                    c.0 <= p && p < c.1
                }
            })
            .and_then(|c| i64::try_from(i128::from(c.2) + i128::from(p) - i128::from(c.0)).ok())
    };
    let (s0, s1) = (source(start, false)?, source(end, true)?);
    (s0 < s1).then_some(Shorten {
        program: (start, end),
        source: (s0, s1),
    })
}
