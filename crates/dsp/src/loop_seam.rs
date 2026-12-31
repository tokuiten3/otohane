use crate::stats::{median, quantile};

const WINDOW_S: f64 = 0.005;
const EDGE_S: f64 = 0.150;
const DIP_DB: f64 = 15.0;
const DIP_RUN_S: f64 = 0.030;
const HIT_DB: f64 = 12.0;
const RISE_DB: f64 = 10.0;
const RISE_WINDOWS: usize = 4;
const MERGE_S: f64 = 0.120;
const NEAR_S: f64 = 0.020;
const CUT_DB: f64 = 12.0;
const SILENCE_AMPLITUDE: f64 = 1e-6;
const SILENCE_RUN_S: f64 = 0.010;
const CLICK_RATIO: f64 = 3.0;
const CLICK_FLOOR: f64 = 1e-4;
const PRE_ONSET_S: f64 = 0.010;
const SEARCH_S: f64 = 0.004;
const TAIL_GUARD_S: f64 = 0.030;
const MIN_PROPOSAL_ONSETS: usize = 8;
const CONTEXT_S: f64 = 0.150;
const BAND_FRACTION: f64 = 0.10;
const SUSTAINED_CANDIDATES: usize = 32;

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    pub code: &'static str,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Proposal {
    pub source_start_frame: usize,
    pub source_end_frame: usize,
    pub source_start_s: f64,
    pub source_end_s: f64,
    pub method: ProposalMethod,
    pub length_ratio: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProposalMethod {
    Onsets,
    Sustained,
}

impl ProposalMethod {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Onsets => "onsets",
            Self::Sustained => "sustained",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Report {
    pub findings: Vec<Finding>,
    /// `None` when nothing was found, `Err` when no better region passes the same checks.
    pub proposal: Option<Result<Proposal, String>>,
}

impl Report {
    pub fn summary(&self) -> String {
        let found: Vec<&str> = self.findings.iter().map(|f| f.message.as_str()).collect();
        let fix = match &self.proposal {
            Some(Ok(p)) => format!(
                "。直す案: source_start_s: {}, source_end_s: {}（{}、元の区間の長さの {:.2} 倍）",
                p.source_start_s,
                p.source_end_s,
                match p.method {
                    ProposalMethod::Onsets => "打音の周期で決めた",
                    ProposalMethod::Sustained => "打音が少ないので音量の連なりで決めた",
                },
                p.length_ratio
            ),
            Some(Err(note)) => format!("。{note}"),
            None => String::new(),
        };
        format!("{}{fix}", found.join("。"))
    }
}

struct Audio<'a> {
    samples: &'a [f64],
    channels: usize,
    rate: u32,
}

impl Audio<'_> {
    fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }
    fn frame(&self, i: usize) -> &[f64] {
        &self.samples[i * self.channels..(i + 1) * self.channels]
    }
    fn frame_power(&self, i: usize) -> f64 {
        self.frame(i).iter().map(|x| x * x).sum::<f64>() / self.channels as f64
    }
    fn is_silent(&self, i: usize) -> bool {
        self.frame(i).iter().all(|v| v.abs() < SILENCE_AMPLITUDE)
    }
    fn hz(&self) -> f64 {
        f64::from(self.rate)
    }
    fn n(&self, seconds: f64) -> usize {
        (seconds * self.hz()).round() as usize
    }
    fn window(&self) -> usize {
        self.n(WINDOW_S).max(1)
    }
    fn level(&self, a: usize) -> f64 {
        let h = self.window();
        let power = (a..a + h).map(|i| self.frame_power(i)).sum::<f64>() / h as f64;
        20.0 * (power.sqrt() + 1e-12).log10()
    }
    fn max_level(&self, a: isize, b: isize) -> Option<f64> {
        let a = a.max(0) as usize;
        let b = (b.max(0) as usize).min(self.frames());
        let h = self.window();
        let count = b.saturating_sub(a) / h;
        (0..count).map(|k| self.level(a + k * h)).reduce(f64::max)
    }
    fn junction_jump(&self, s: usize, e: usize) -> f64 {
        let (xs, xs1, xe, xe0) = (
            self.frame(s),
            self.frame(s + 1),
            self.frame(e),
            self.frame(e - 1),
        );
        (0..self.channels)
            .map(|c| (xe[c] - xs[c]).abs() + ((xe[c] - xe0[c]) - (xs1[c] - xs[c])).abs())
            .sum()
    }
}

fn longest_run(flags: impl IntoIterator<Item = bool>) -> usize {
    let (mut run, mut best) = (0, 0);
    for flag in flags {
        run = if flag { run + 1 } else { 0 };
        best = best.max(run);
    }
    best
}

fn windows(seconds: f64) -> usize {
    (seconds / WINDOW_S).round() as usize
}

fn ms(windows: f64) -> String {
    format!("{:.0} ms", windows * WINDOW_S * 1000.0)
}

/// A loop candidate with its window levels.
struct Region<'a> {
    audio: &'a Audio<'a>,
    start: usize,
    end: usize,
    db: Vec<f64>,
    median: f64,
}

impl<'a> Region<'a> {
    fn new(audio: &'a Audio<'a>, start: usize, end: usize) -> Self {
        let h = audio.window();
        let db: Vec<f64> = (0..(end - start) / h)
            .map(|k| audio.level(start + k * h))
            .collect();
        let median = median(&mut db.clone());
        Self {
            audio,
            start,
            end,
            db,
            median,
        }
    }
    fn quiet(&self) -> Vec<bool> {
        self.db.iter().map(|d| *d < self.median - DIP_DB).collect()
    }
    fn onsets(&self, rise: bool) -> Vec<usize> {
        let threshold = self.median + HIT_DB;
        let merge = windows(MERGE_S);
        let mut result: Vec<usize> = Vec::new();
        for k in 1..self.db.len() {
            if !(self.db[k] > threshold && self.db[k - 1] <= threshold) {
                continue;
            }
            let floor = self.db[k.saturating_sub(RISE_WINDOWS)..k]
                .iter()
                .copied()
                .fold(f64::INFINITY, f64::min);
            if rise && self.db[k] - floor < RISE_DB {
                continue;
            }
            if result.last().is_none_or(|last| k - last >= merge) {
                result.push(k);
            }
        }
        result
    }

    fn findings(&self) -> Vec<Finding> {
        let [end_cut, start_cut] = self.cut_sounds();
        [
            self.dip(),
            end_cut,
            start_cut,
            self.double_hit(),
            self.silence(),
            self.click(),
        ]
        .into_iter()
        .flatten()
        .collect()
    }

    fn dip(&self) -> Option<Finding> {
        let n = self.db.len();
        let quiet = self.quiet();
        let tail = quiet.iter().rev().take_while(|q| **q).count();
        let head = quiet.iter().take_while(|q| **q).count();
        let edge = windows(EDGE_S);
        let mut valleys = Vec::new();
        if n > 2 * edge {
            let mut run = 0usize;
            for q in &quiet[edge..n - edge] {
                if *q {
                    run += 1;
                } else if run > 0 {
                    valleys.push(run as f64);
                    run = 0;
                }
            }
        }
        let natural = quantile(&mut valleys, 0.9).unwrap_or(0.0);
        let joined = (tail + head) as f64;
        (joined * WINDOW_S >= DIP_RUN_S - 1e-9 && joined > natural).then(|| Finding {
            code: "dip",
            message: format!(
                "折り返しで落ち込む: 終わりの前 {}・頭 {} が区間の中央値 −{DIP_DB} dB 未満で、つなぐと {}（区間の中の谷の p90 は {}）",
                ms(tail as f64), ms(head as f64), ms(joined), ms(natural)
            ),
        })
    }

    fn cut_sounds(&self) -> [Option<Finding>; 2] {
        let near = self.audio.n(NEAR_S) as isize;
        let (s, e) = (self.start as isize, self.end as isize);
        let relative = |first| {
            self.audio
                .max_level(first, first + near)
                .map(|d| d - self.median)
        };
        let cut = |natural_at, actual_at| {
            let (natural, actual) = (relative(natural_at)?, relative(actual_at)?);
            (natural >= 0.0 && actual < HIT_DB && natural - actual >= CUT_DB)
                .then_some((natural, actual))
        };
        [
            cut(e, s).map(|(natural, actual)| Finding {
                code: "end_cuts_sound",
                message: format!("終わりが音の途中で切れる: 素材では終わりの後 20 ms が区間の中央値より {natural:+.0} dB で鳴り続けるのに、折り返した頭は {actual:+.0} dB"),
            }),
            cut(s - near, e - near).map(|(natural, actual)| Finding {
                code: "start_cuts_sound",
                message: format!("始まりが音の途中にある: 素材では始まりの前 20 ms が区間の中央値より {natural:+.0} dB で鳴っているのに、折り返す前の終わりは {actual:+.0} dB"),
            }),
        ]
    }

    fn double_hit(&self) -> Option<Finding> {
        let onsets = self.onsets(true);
        let wrapped = (self.db.len() - onsets.last()? + onsets.first()?) as f64;
        (wrapped * WINDOW_S < MERGE_S - 1e-9).then(|| Finding {
            code: "double_hit",
            message: format!(
                "折り返しで打音が重なる: 最後の打音から折り返した最初の打音まで {}（打音は {} ms 以上離れる）",
                ms(wrapped), MERGE_S * 1000.0
            ),
        })
    }

    fn silence(&self) -> Option<Finding> {
        let silent = longest_run((self.start..self.end).map(|i| self.audio.is_silent(i)));
        (silent as f64 >= SILENCE_RUN_S * self.audio.hz()).then(|| Finding {
            code: "silence",
            message: format!(
                "区間の中に完全な無音がある: {:.0} ms 続く",
                silent as f64 / self.audio.hz() * 1000.0
            ),
        })
    }

    fn click(&self) -> Option<Finding> {
        let Self {
            audio, start, end, ..
        } = *self;
        let span = audio.n(NEAR_S);
        let step = |a: &[f64], b: &[f64], c: &[f64]| -> f64 {
            (0..audio.channels)
                .map(|ch| (b[ch] - a[ch]).abs() + (c[ch] - 2.0 * b[ch] + a[ch]).abs())
                .sum()
        };
        if end < 1 || start + 1 >= audio.frames() {
            return None;
        }
        let seam = step(
            audio.frame(end - 1),
            audio.frame(start),
            audio.frame(start + 1),
        );
        let around = (end.saturating_sub(span)..end.saturating_sub(2))
            .chain(start..(start + span).min(audio.frames()).saturating_sub(2))
            .map(|i| step(audio.frame(i), audio.frame(i + 1), audio.frame(i + 2)))
            .fold(0.0, f64::max);
        (seam >= CLICK_FLOOR && seam > CLICK_RATIO * around).then(|| Finding {
            code: "click",
            message: format!(
                "折り返しでプツッと鳴る: 継ぎ目の値と傾きの跳び {seam:.1e} が、前後 20 ms の隣り合う標本の最大 {around:.1e} の {CLICK_RATIO} 倍を越える"
            ),
        })
    }

    fn propose(&self) -> Result<Proposal, String> {
        let Self {
            audio, start, end, ..
        } = *self;
        let rate = audio.rate;
        let onsets = self.onsets(false);
        let (s, e, method) = if onsets.len() >= MIN_PROPOSAL_ONSETS {
            let (s, e) = self.onset_points(&onsets)?;
            let rest = Region::new(audio, s, e).findings();
            if !rest.is_empty() {
                let why: Vec<_> = rest.iter().map(|f| f.message.as_str()).collect();
                return Err(format!(
                    "直す案なし: 打音から決めた {}〜{} 秒も検査に通らない（{}）",
                    frame_seconds(s, rate),
                    frame_seconds(e, rate),
                    why.join("。")
                ));
            }
            (s, e, ProposalMethod::Onsets)
        } else {
            let (s, e) = propose_sustained(audio, start, end).map_err(|why| {
                format!(
                    "直す案なし: 打音が {} 個で打音の周期では決められず、音量の連なりでも{why}",
                    onsets.len()
                )
            })?;
            (s, e, ProposalMethod::Sustained)
        };
        Ok(Proposal {
            source_start_frame: s,
            source_end_frame: e,
            source_start_s: frame_seconds(s, rate),
            source_end_s: frame_seconds(e, rate),
            method,
            length_ratio: ((e - s) as f64 / (end - start) as f64 * 1000.0).round() / 1000.0,
        })
    }

    fn onset_points(&self, onsets: &[usize]) -> Result<(usize, usize), String> {
        let Self {
            audio, start, end, ..
        } = *self;
        let h = audio.window();
        let quiet = self.quiet();
        let edge = windows(EDGE_S);
        let quiet_before = |k: usize| {
            longest_run(quiet[k.saturating_sub(edge)..k].iter().copied()) as f64 * WINDOW_S
        };
        let first = onsets[0];
        let guard = audio.n(TAIL_GUARD_S);
        let last = onsets
            .iter()
            .rev()
            .filter(|k| **k * h + guard < end - start)
            .find(|k| quiet_before(**k) < DIP_RUN_S - 1e-9)
            .copied()
            .filter(|k| *k > first)
            .ok_or("直す案なし: 終わりに置ける打音（前 150 ms に落ち込みの無い物）が無い")?;
        let pre = audio.n(PRE_ONSET_S);
        let s0 = (start + first * h)
            .checked_sub(pre)
            .ok_or("直す案なし: 最初の打音が素材の頭に近すぎる")?;
        let e0 = start + last * h - pre;
        closest_junction(audio, s0, e0, 0, usize::MAX)
            .ok_or_else(|| "直す案なし: 継ぎ目の候補が取れない".into())
    }
}

fn closest_junction(
    audio: &Audio,
    s0: usize,
    e0: usize,
    low: usize,
    high: usize,
) -> Option<(usize, usize)> {
    let reach = audio.n(SEARCH_S);
    let mut best: Option<(f64, usize, usize)> = None;
    for s in s0.saturating_sub(reach).max(low)..=s0 + reach {
        for e in e0.saturating_sub(reach).max(1)..=(e0 + reach).min(audio.frames() - 1).min(high) {
            if s + 1 >= audio.frames() || e <= s {
                continue;
            }
            let jump = audio.junction_jump(s, e);
            if best.is_none_or(|(b, _, _)| jump < b) {
                best = Some((jump, s, e));
            }
        }
    }
    best.map(|(_, s, e)| (s, e))
}

fn longest_piece_between_silences(audio: &Audio, start: usize, end: usize) -> (usize, usize) {
    let min_silence = SILENCE_RUN_S * audio.hz();
    let (mut a, mut b, mut piece, mut run) = (start, start, start, 0usize);
    for i in start..=end {
        if i < end && audio.is_silent(i) {
            run += 1;
            continue;
        }
        if i == end || run as f64 >= min_silence {
            let piece_end = if i == end && (run as f64) < min_silence {
                end
            } else {
                i - run
            };
            if piece_end - piece > b - a {
                (a, b) = (piece, piece_end);
            }
            piece = i;
        }
        run = 0;
    }
    (a, b)
}

fn propose_sustained(audio: &Audio, start: usize, end: usize) -> Result<(usize, usize), String> {
    let (a, b) = longest_piece_between_silences(audio, start, end);
    let (h, context, near) = (audio.window(), audio.n(CONTEXT_S).max(1), audio.n(NEAR_S));
    if b - a < 2 * audio.n(EDGE_S) + h || b - a < 2 * context {
        return Err("、完全な無音を除いた範囲が短すぎて案が無い".into());
    }
    let (mut power, mut slope) = (vec![0.0f64; b - a + 1], vec![0.0f64; b - a + 1]);
    for i in a..b {
        let slope_power = if i > a {
            audio
                .frame(i)
                .iter()
                .zip(audio.frame(i - 1))
                .map(|(x, previous)| (x - previous).powi(2))
                .sum::<f64>()
                / audio.channels as f64
        } else {
            0.0
        };
        power[i - a + 1] = power[i - a] + audio.frame_power(i);
        slope[i - a + 1] = slope[i - a] + slope_power;
    }
    if !power[b - a].is_finite() || !slope[b - a].is_finite() {
        return Err("、素材の累積エネルギーが数値範囲を超えるため案が無い".into());
    }
    let level = |p: usize, q: usize| {
        10.0 * ((power[q - a] - power[p - a]) / (q - p) as f64 + 1e-24).log10()
    };
    let slope_to_power_db = |p: usize, q: usize| {
        10.0 * ((slope[q - a] - slope[p + 1 - a] + 1e-24)
            / (power[q - a] - power[p + 1 - a] + 1e-24))
            .log10()
    };
    let mut levels: Vec<f64> = (0..=(b - a - context) / h)
        .map(|k| level(a + k * h, a + k * h + context))
        .collect();
    let median_db = median(&mut levels);
    let mut deviations: Vec<f64> = levels.iter().map(|l| (l - median_db).abs()).collect();
    let near_median_width_db =
        quantile(&mut deviations, 0.5).expect("deviations cover the first window");
    let band = ((b - a) as f64 * BAND_FRACTION) as usize;
    let candidates = |at_end| {
        (0..=band / h).filter_map(move |k| {
            let p = if at_end { b - k * h } else { a + k * h };
            let span = |width| {
                if at_end {
                    (p - width, p)
                } else {
                    (p, p + width)
                }
            };
            let (lo, hi) = span(context);
            let db = level(lo, hi);
            let (near_lo, near_hi) = span(near);
            ((db - median_db).abs() <= near_median_width_db)
                .then(|| (p, db, slope_to_power_db(lo, hi), level(near_lo, near_hi)))
        })
    };
    let ends: Vec<_> = candidates(true).collect();
    let score_then_longest = |x: &(f64, usize, usize), y: &(f64, usize, usize)| {
        x.0.total_cmp(&y.0).then((y.2 - y.1).cmp(&(x.2 - x.1)))
    };
    let mut best_pairs: Vec<(f64, usize, usize)> = Vec::with_capacity(SUSTAINED_CANDIDATES + 1);
    for s in candidates(false) {
        for e in ends.iter().filter(|e| e.0 > s.0) {
            let pair = (
                (s.1 - e.1).abs() + (s.2 - e.2).abs() + (s.3 - e.3).abs(),
                s.0,
                e.0,
            );
            if best_pairs.len() == SUSTAINED_CANDIDATES
                && score_then_longest(&pair, &best_pairs[SUSTAINED_CANDIDATES - 1]).is_ge()
            {
                continue;
            }
            let at = best_pairs.partition_point(|kept| score_then_longest(kept, &pair).is_le());
            best_pairs.insert(at, pair);
            best_pairs.truncate(SUSTAINED_CANDIDATES);
        }
    }
    if best_pairs.is_empty() {
        return Err(format!(
            "、始まりと終わりの帯（範囲の {:.0} %）に中央値付近の点が無い",
            BAND_FRACTION * 100.0
        ));
    }
    for (_, s0, e0) in best_pairs {
        if let Some((s, e)) = closest_junction(audio, s0, e0, a, b) {
            if Region::new(audio, s, e).findings().is_empty() {
                return Ok((s, e));
            }
        }
    }
    Err(format!(
        "、決めた上位 {SUSTAINED_CANDIDATES} 組がどれも検査に通らない"
    ))
}

fn frame_seconds(frame: usize, rate: u32) -> f64 {
    let exact = frame as f64 / rate as f64;
    for digits in 6..=9 {
        let value: f64 = format!("{exact:.digits$}").parse().unwrap_or(exact);
        if (value * rate as f64).round_ties_even() as usize == frame {
            return value;
        }
    }
    exact
}

pub fn inspect_samples(
    samples: &[f64],
    channels: usize,
    rate: u32,
    start: usize,
    end: usize,
) -> Result<Report, String> {
    if channels == 0 || rate == 0 {
        return Err("素材の channel 数か sample rate が 0".into());
    }
    if !samples.len().is_multiple_of(channels) {
        return Err("素材がフレーム境界で終わっていません".into());
    }
    if !samples
        .iter()
        .map(|sample| sample * sample)
        .sum::<f64>()
        .is_finite()
    {
        return Err("素材のエネルギーが有限ではありません".into());
    }
    let audio = Audio {
        samples,
        channels,
        rate,
    };
    let min_len = 2 * audio.n(EDGE_S) + audio.window();
    if !(start < end && end <= audio.frames()) {
        return Err(format!(
            "区間 {start}〜{end} が素材（{} frame）の外",
            audio.frames()
        ));
    }
    if end - start < min_len {
        return Err(format!(
            "区間が {:.3} 秒で、折り返しを検査できる長さ（{:.3} 秒）に足りない",
            (end - start) as f64 / audio.hz(),
            min_len as f64 / audio.hz()
        ));
    }
    let region = Region::new(&audio, start, end);
    let findings = region.findings();
    Ok(Report {
        proposal: (!findings.is_empty()).then(|| region.propose()),
        findings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;
    const TONE_AMPLITUDE: f64 = 0.15;

    fn periodic(seconds: f64, lead_s: f64) -> Vec<f64> {
        let total = (seconds * RATE as f64) as usize;
        let lead = (lead_s * RATE as f64) as usize;
        let mut state = 12345u64;
        let mut noise = || {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            (state >> 33) as f64 / (1u64 << 31) as f64 - 1.0
        };
        (0..total)
            .map(|i| {
                if i < lead {
                    return noise() * 1e-5;
                }
                let t = (i - lead) as f64 / RATE as f64;
                let phase = t % 0.25;
                let hit = if phase < 0.001 {
                    phase / 0.001
                } else {
                    (-(phase - 0.001) / 0.04 * 5.0).exp()
                };
                0.5 * hit * (2.0 * std::f64::consts::PI * 2000.0 * t).sin() + noise() * 0.003
            })
            .collect()
    }

    fn check_proposal(x: &[f64], proposal: &Proposal) {
        let (s, e) = (proposal.source_start_frame, proposal.source_end_frame);
        assert_eq!(
            (frame(proposal.source_start_s), frame(proposal.source_end_s)),
            (s, e)
        );
        assert!(inspect_samples(x, 1, RATE, s, e)
            .unwrap()
            .findings
            .is_empty());
    }

    fn codes(report: &Report) -> Vec<&'static str> {
        report.findings.iter().map(|f| f.code).collect()
    }

    fn messages(report: &Report) -> Vec<&str> {
        report.findings.iter().map(|f| f.message.as_str()).collect()
    }

    fn frame(seconds: f64) -> usize {
        (seconds * RATE as f64).round() as usize
    }

    fn tone_phase(i: usize) -> f64 {
        std::f64::consts::TAU * 250.0 * i as f64 / RATE as f64
    }

    #[test]
    fn a_real_dip_is_detected_with_either_stereo_polarity() {
        let start = frame(0.25);
        let end = frame(1.25);
        let quiet_head = frame(0.23)..frame(0.31);
        let quiet_tail = frame(1.18)..frame(1.26);
        for (left_gain, right_gain) in [(1.0, 1.0), (0.0, 1.0), (1.0, -1.0)] {
            let samples: Vec<f64> = (0..frame(1.5))
                .flat_map(|i| {
                    let gain = if quiet_head.contains(&i) || quiet_tail.contains(&i) {
                        0.005
                    } else {
                        1.0
                    };
                    let sample = TONE_AMPLITUDE * gain * tone_phase(i).sin();
                    [left_gain * sample, right_gain * sample]
                })
                .collect();
            let report = inspect_samples(&samples, 2, RATE, start, end).unwrap();
            assert!(codes(&report).contains(&"dip"), "{report:?}");
        }
    }

    #[test]
    fn a_smooth_phase_shift_at_the_loop_ends_does_not_report_a_dip() {
        use std::f64::consts::PI;

        let start = frame(0.25);
        let end = frame(1.25);
        for phase_at_edge in [0.0, PI] {
            let samples: Vec<f64> = (0..frame(1.5))
                .flat_map(|i| {
                    let from_edge = i.saturating_sub(start).min(end.saturating_sub(i));
                    let transition = (from_edge.saturating_sub(frame(0.10)) as f64
                        / frame(0.02) as f64)
                        .min(1.0);
                    let phase = tone_phase(i);
                    let right_offset = phase_at_edge * (1.0 + (PI * transition).cos()) / 2.0;
                    [
                        TONE_AMPLITUDE * phase.sin(),
                        TONE_AMPLITUDE * (phase + right_offset).sin(),
                    ]
                })
                .collect();
            let report = inspect_samples(&samples, 2, RATE, start, end).unwrap();
            assert!(report.findings.is_empty(), "{report:?}");
        }
    }

    #[test]
    fn periodic_boundaries() {
        let mut x = periodic(6.0, 0.0);
        let inspect = |x: &[f64], s, e| inspect_samples(x, 1, RATE, frame(s), frame(e)).unwrap();
        let clean = inspect(&x, 0.24, 4.74);
        assert!(clean.findings.is_empty() && clean.proposal.is_none());
        let early = inspect(&x, 0.10, 4.765);
        assert_eq!(codes(&early), ["end_cuts_sound"]);
        assert_eq!(
            messages(&early),
            ["終わりが音の途中で切れる: 素材では終わりの後 20 ms が区間の中央値より +28 dB で鳴り続けるのに、折り返した頭は -0 dB"]
        );
        let late = inspect(&x, 0.255, 4.74);
        assert_eq!(codes(&late), ["start_cuts_sound"]);
        assert_eq!(
            messages(&late),
            ["始まりが音の途中にある: 素材では始まりの前 20 ms が区間の中央値より +44 dB で鳴っているのに、折り返す前の終わりは +0 dB"]
        );
        let double = inspect(&x, 0.245, 4.79);
        assert_eq!(codes(&double), ["double_hit"]);
        assert_eq!(
            messages(&double),
            ["折り返しで打音が重なる: 最後の打音から折り返した最初の打音まで 45 ms（打音は 120 ms 以上離れる）"]
        );
        x[frame(2.1)..frame(2.15)].fill(0.0);
        let silent = inspect(&x, 0.24, 4.74);
        assert_eq!(codes(&silent), ["silence"]);
        assert_eq!(
            messages(&silent),
            ["区間の中に完全な無音がある: 50 ms 続く"]
        );
    }
    #[test]
    fn a_quiet_head_is_a_dip_and_the_proposal_starts_before_the_first_hit() {
        let x = periodic(6.0, 0.3);
        let report = inspect_samples(&x, 1, RATE, 0, frame(5.0)).unwrap();
        assert_eq!(codes(&report), ["dip", "end_cuts_sound"]);
        assert_eq!(
            messages(&report)[0],
            "折り返しで落ち込む: 終わりの前 0 ms・頭 300 ms が区間の中央値 −15 dB 未満で、つなぐと 300 ms（区間の中の谷の p90 は 150 ms）"
        );
        let proposal = report.proposal.expect("案").unwrap();
        assert!(
            (proposal.source_start_s - 0.29).abs() < 0.006,
            "{proposal:?}"
        );
        check_proposal(&x, &proposal);
    }

    #[test]
    fn a_phase_jump_in_a_steady_tone_is_a_click() {
        let x: Vec<f64> = (0..frame(3.0))
            .map(|i| 0.3 * (2.0 * std::f64::consts::PI * 440.0 * i as f64 / RATE as f64).sin())
            .collect();
        let report = inspect_samples(&x, 1, RATE, 0, frame(2.0) + 27).unwrap();
        assert_eq!(codes(&report), vec!["click"], "{report:?}");
        assert_eq!(
            report.summary(),
            "折り返しでプツッと鳴る: 継ぎ目の値と傾きの跳び 6.2e-1 が、前後 20 ms の隣り合う標本の最大 1.7e-2 の 3 倍を越える。直す案: source_start_s: 0.186917, source_end_s: 1.932396（打音が少ないので音量の連なりで決めた、元の区間の長さの 0.87 倍）"
        );
        let whole_cycles = inspect_samples(&x, 1, RATE, 0, frame(2.0)).unwrap();
        assert!(whole_cycles.findings.is_empty(), "{whole_cycles:?}");
        let proposal = report
            .proposal
            .clone()
            .unwrap_or_else(|| panic!("{report:?}"))
            .unwrap();
        assert_eq!(proposal.method, ProposalMethod::Sustained);
        let stereo: Vec<f64> = x.iter().flat_map(|&sample| [sample, -sample]).collect();
        let inverted = inspect_samples(&stereo, 2, RATE, 0, frame(2.0) + 27).unwrap();
        assert_eq!(codes(&inverted), vec!["click"], "{inverted:?}");
        assert_eq!(inverted.proposal, Some(Ok(proposal.clone())));
        check_proposal(&x, &proposal);
    }

    #[test]
    fn a_sustained_sound_with_a_fade_in_and_a_silent_tail_gets_a_region_inside_the_steady_part() {
        let total = frame(8.0);
        let mut state = 99u64;
        let x: Vec<f64> = (0..total)
            .map(|i| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                let noise = (state >> 33) as f64 / (1u64 << 31) as f64 - 1.0;
                let t = i as f64 / RATE as f64;
                let gain = (t / 0.4).min(1.0).min(((7.95 - t) / 0.3).max(0.0));
                0.003 * noise * gain
            })
            .collect();
        let report = inspect_samples(&x, 1, RATE, 0, total).unwrap();
        assert!(
            codes(&report).contains(&"dip") && codes(&report).contains(&"silence"),
            "{report:?}"
        );
        let proposal = report.proposal.expect("案").unwrap();
        assert_eq!(proposal.method, ProposalMethod::Sustained);
        assert!(
            proposal.source_start_s >= 0.3 && proposal.source_end_s <= 7.7,
            "{proposal:?}"
        );
        assert!(proposal.length_ratio >= 0.75, "{proposal:?}");
        check_proposal(&x, &proposal);
    }

    #[test]
    fn a_stereo_dip_gets_a_proposal() {
        let mono = periodic(6.0, 0.3);
        let stereo: Vec<f64> = mono.iter().flat_map(|v| [*v, *v * 0.5]).collect();
        let report = inspect_samples(&stereo, 2, RATE, 0, frame(5.0)).unwrap();
        assert!(codes(&report).contains(&"dip"), "{report:?}");
        assert!(matches!(report.proposal, Some(Ok(_))), "{report:?}");
    }

    #[test]
    fn a_region_too_short_to_judge_is_an_error() {
        let x = periodic(1.0, 0.0);
        assert!(inspect_samples(&x, 1, RATE, 0, frame(0.2))
            .unwrap_err()
            .contains("足りない"));
        assert!(inspect_samples(&x, 1, RATE, 0, frame(2.0))
            .unwrap_err()
            .contains("外"));
    }

    #[test]
    fn seconds_round_trip_to_the_same_frame() {
        for (frame, rate) in [
            (7_265_712usize, 48_000u32),
            (1, 48_000),
            (4_233_999, 44_100),
            (12_345_677, 96_000),
        ] {
            let s = frame_seconds(frame, rate);
            assert_eq!((s * rate as f64).round_ties_even() as usize, frame, "{s}");
        }
    }
}
