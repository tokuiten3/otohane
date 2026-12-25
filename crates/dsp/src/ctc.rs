//! CTC forced alignment with PyTorch-compatible scoring. Adapted from:
//!
//! - torchaudio v2.8.0 `forced_align/cpu/compute.cpp` (BSD-2-Clause; see LICENSE-TORCHAUDIO.txt)
//! - SLEEF `xexpf` (BSL-1.0; see LICENSE-SLEEF.txt)
//! - PyTorch v2.10.0 `SumKernel.cpp` (BSD-3-Clause; see LICENSE-PYTORCH.txt)

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

const NEG_INF: f32 = f32::NEG_INFINITY;

enum Failure {
    Infeasible(String),
    Refused(String),
}

#[derive(Clone, Debug)]
pub struct Aligned {
    pub tokens: Vec<i32>,
    pub spans: Vec<i64>,
    pub scores: Vec<f32>,
}

pub type AlignJob = (usize, usize, Vec<i32>);

#[derive(Clone, Debug)]
pub enum WindowOutcome {
    Aligned(Aligned),
    Infeasible(String),
}

fn too_long(frames: usize, labels: usize, repeats: usize) -> String {
    format!(
        "targets length is too long for CTC. Found log_probs length: {frames}, targets length: {labels}, and number of repeats: {repeats}"
    )
}

fn forced_align(
    rows: &[f32],
    classes: usize,
    frames: usize,
    targets: &[i32],
    blank: usize,
    star: usize,
    star_logp: f32,
) -> Result<Aligned, Failure> {
    let l = targets.len();
    if l == 0 {
        return Err(Failure::Refused("empty target sequence".to_string()));
    }
    let s = 2 * l + 1;
    let r = (1..l).filter(|&i| targets[i] == targets[i - 1]).count();
    if frames < l + r {
        return Err(Failure::Infeasible(too_long(frames, l, r)));
    }
    let target_at = |index: usize| -> i32 { targets.get(index).copied().unwrap_or(-1) };
    if classes > 256 {
        return Err(Failure::Refused(
            "more than 256 emission classes".to_string(),
        ));
    }
    let mut class = vec![blank as u16; s];
    let mut skip = vec![NEG_INF; s];
    for i in 0..s {
        if i % 2 == 1 {
            let label = targets[i / 2];
            if label < 0 || (label as usize >= classes && label as usize != star) {
                return Err(Failure::Refused(
                    "target outside the emission classes".to_string(),
                ));
            }
            class[i] = label as u16;
            if i != 1 && targets[i / 2] != targets[i / 2 - 1] {
                skip[i] = 0.0;
            }
        }
    }
    let mut alpha = [vec![NEG_INF; s + 2], vec![NEG_INF; s + 2]];
    let mut written_from = [0usize; 2];
    let cells = frames
        .checked_mul(s)
        .ok_or_else(|| Failure::Refused("window too large".to_string()))?;
    let mut back: Vec<i8> = Vec::new();
    back.try_reserve_exact(cells).map_err(|_| {
        Failure::Refused(format!(
            "window of {frames} frames and {s} CTC states needs {cells} bytes"
        ))
    })?;
    back.resize(cells, 0);
    // The wildcard can be an existing class (legacy matrix) or one virtual
    // class after the final model logit. Its score always comes from the aligner.
    let mut row = [0f32; 257];
    let mut gathered = vec![0f32; s];
    let load = |t: usize, row: &mut [f32; 257]| {
        row[..classes].copy_from_slice(&rows[t * classes..(t + 1) * classes]);
        row[star] = star_logp;
    };

    let mut start: usize = if frames - (l + r) > 0 { 0 } else { 1 };
    let mut end: usize = if s == 1 { 1 } else { 2 };
    load(0, &mut row);
    for i in start..end {
        alpha[0][i + 2] = row[class[i] as usize];
    }
    written_from[0] = start;
    for t in 1..frames {
        if frames - t <= l + r {
            if start % 2 == 1 && target_at(start / 2) != target_at(start / 2 + 1) {
                start += 1;
            }
            start += 1;
        }
        if t <= l + r {
            if end.is_multiple_of(2) && end < 2 * l && target_at(end / 2 - 1) != target_at(end / 2)
            {
                end += 1;
            }
            end += 1;
        }
        let end = end.min(s);
        let cur_index = t % 2;
        let (first, second) = alpha.split_at_mut(1);
        let (cur, prev) = if cur_index == 0 {
            (&mut first[0], &second[0])
        } else {
            (&mut second[0], &first[0])
        };
        for value in &mut cur[written_from[cur_index] + 2..start.min(s) + 2] {
            *value = NEG_INF;
        }
        written_from[cur_index] = start;
        load(t, &mut row);
        let mut begin = start;
        let back_row = &mut back[t * s..(t + 1) * s];
        if start == 0 {
            cur[2] = prev[2] + row[blank];
            back_row[0] = 0;
            begin = 1;
        }
        if begin >= end {
            continue;
        }
        let n = end - begin;
        for (value, &label) in gathered[begin..end].iter_mut().zip(&class[begin..end]) {
            *value = row[label as usize];
        }
        let (x0s, x1s, x2s) = (
            &prev[begin + 2..end + 2],
            &prev[begin + 1..end + 1],
            &prev[begin..end],
        );
        let x0s = &x0s[..n];
        let (skips, gathers) = (&skip[begin..end], &gathered[begin..end]);
        let (outs, steps) = (&mut cur[begin + 2..end + 2], &mut back_row[begin..end]);
        let (x1s, x2s, skips, gathers) = (&x1s[..n], &x2s[..n], &skips[..n], &gathers[..n]);
        let (outs, steps) = (&mut outs[..n], &mut steps[..n]);
        for k in 0..n {
            let x0 = x0s[k];
            let x1 = x1s[k];
            let x2 = x2s[k] + skips[k];
            let take2 = (x2 > x1) & (x2 > x0);
            let take1 = (x1 > x0) & (x1 > x2);
            let best = if take2 {
                x2
            } else if take1 {
                x1
            } else {
                x0
            };
            outs[k] = best + gathers[k];
            steps[k] = (take2 as i8) * 2 + take1 as i8;
        }
    }
    let last = &alpha[(frames - 1) % 2];
    let mut state = if last[s + 1] > last[s] { s - 1 } else { s - 2 };
    let mut path = vec![0i32; frames];
    for t in (0..frames).rev() {
        path[t] = if state % 2 == 0 {
            blank as i32
        } else {
            targets[state / 2]
        };
        if t > 0 {
            let moved = state as i64 - back[t * s + state] as i64;
            if moved < 0 || moved >= s as i64 {
                return Err(Failure::Refused(
                    "CTC traceback left the state range".to_string(),
                ));
            }
            state = moved as usize;
        }
    }
    let mut log_scores = Vec::with_capacity(frames);
    for (t, &token) in path.iter().enumerate() {
        let value = if token as usize == star {
            star_logp
        } else {
            rows[t * classes + token as usize]
        };
        log_scores.push(value);
    }
    let scores = torch_exp(&log_scores);
    let mut tokens = Vec::new();
    let mut spans = Vec::new();
    let mut begin = 0usize;
    for t in 1..=frames {
        if t == frames || path[t] != path[begin] {
            if path[begin] as usize != blank {
                tokens.push(path[begin]);
                spans.push(begin as i64);
                spans.push(t as i64);
            }
            begin = t;
        }
    }
    Ok(Aligned {
        tokens,
        spans,
        scores,
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "The kernel takes one flat emission buffer with its geometry and CTC classes"
)]
pub fn ctc_forced_align(
    emission: &[f32],
    classes: usize,
    total: usize,
    jobs: &[AlignJob],
    blank: usize,
    star: usize,
    star_logp: f32,
    threads: usize,
) -> Result<Vec<WindowOutcome>, String> {
    if total.checked_mul(classes) != Some(emission.len()) {
        return Err("emission length differs from frames x classes".to_string());
    }
    if blank >= classes || star > classes || blank == star {
        return Err("invalid blank/star class".to_string());
    }
    if jobs.iter().any(|(lo, hi, _)| lo > hi || *hi > total) {
        return Err("window outside the emission".to_string());
    }
    let results: Vec<Mutex<Option<Result<Aligned, Failure>>>> =
        jobs.iter().map(|_| Mutex::new(None)).collect();
    let next = AtomicUsize::new(0);
    let mut order: Vec<usize> = (0..jobs.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse((jobs[i].1 - jobs[i].0) * jobs[i].2.len()));
    let work = || loop {
        let position = next.fetch_add(1, Ordering::Relaxed);
        let Some(&index) = order.get(position) else {
            break;
        };
        let (lo, hi, targets) = &jobs[index];
        let outcome = forced_align(
            &emission[lo * classes..hi * classes],
            classes,
            hi - lo,
            targets,
            blank,
            star,
            star_logp,
        );
        *results[index]
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(outcome);
    };
    let workers = threads.max(1).min(jobs.len().max(1));
    if workers == 1 {
        work();
    } else {
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(work);
            }
        });
    }
    let outcomes: Vec<Result<Aligned, Failure>> = results
        .into_iter()
        .map(|slot| {
            slot.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .ok_or("missing CTC window outcome")
        })
        .collect::<Result<_, _>>()?;
    outcomes
        .into_iter()
        .map(|outcome| match outcome {
            Ok(aligned) => Ok(WindowOutcome::Aligned(aligned)),
            Err(Failure::Infeasible(message)) => Ok(WindowOutcome::Infeasible(message)),
            Err(Failure::Refused(message)) => Err(message),
        })
        .collect()
}

fn pow2i(n: i32) -> f32 {
    f32::from_bits(((n + 0x7f) as u32) << 23)
}

fn sleef_expf(d: f32) -> f32 {
    const R_LN2: f32 = std::f32::consts::LOG2_E;
    const L2U: f32 = 0.693_145_75;
    const L2L: f32 = 1.428_606_8e-6;
    if d.is_nan() {
        return d;
    }
    if d < -104.0 {
        return 0.0;
    }
    if d > 100.0 {
        return f32::INFINITY;
    }
    let q = (d * R_LN2).round_ties_even();
    let mut s = q.mul_add(-L2U, d);
    s = q.mul_add(-L2L, s);
    let mut u = 0.000_198_527_62_f32;
    for c in [
        0.001_393_043_6_f32,
        0.008_333_361_f32,
        0.041_666_485_f32,
        0.166_666_67_f32,
        0.5_f32,
    ] {
        u = u.mul_add(s, c);
    }
    u = 1.0 + (s * s).mul_add(u, s);
    let q = q as i32;
    u * pow2i(q >> 1) * pow2i(q - (q >> 1))
}

fn torch_exp(values: &[f32]) -> Vec<f32> {
    values.iter().map(|&v| sleef_expf(v)).collect()
}

fn multi_row_sum<const NROWS: usize>(
    size: usize,
    value: &dyn Fn(usize, usize) -> f32,
) -> [f32; NROWS] {
    const LEVELS: usize = 4;
    let ceil_log2 = if size <= 1 {
        0
    } else {
        (usize::BITS - (size - 1).leading_zeros()) as usize
    };
    let level_power = 4.max(ceil_log2 / LEVELS);
    let level_step = 1usize << level_power;
    let level_mask = level_step - 1;
    let mut acc = [[0f32; NROWS]; LEVELS];
    let mut i = 0;
    while i + level_step <= size {
        for _ in 0..level_step {
            for (k, slot) in acc[0].iter_mut().enumerate() {
                *slot += value(i, k);
            }
            i += 1;
        }
        for j in 1..LEVELS {
            let (lower, upper) = acc.split_at_mut(j);
            for (sum, carry) in upper[0].iter_mut().zip(lower[j - 1].iter_mut()) {
                *sum += *carry;
                *carry = 0.0;
            }
            if (i & (level_mask << (j * level_power))) != 0 {
                break;
            }
        }
    }
    while i < size {
        for (k, slot) in acc[0].iter_mut().enumerate() {
            *slot += value(i, k);
        }
        i += 1;
    }
    let (total, levels) = acc.split_at_mut(1);
    for level in levels.iter() {
        for (sum, part) in total[0].iter_mut().zip(level) {
            *sum += *part;
        }
    }
    acc[0]
}

fn torch_sum(x: &[f32]) -> f32 {
    const ILP: usize = 4;
    const LANES: usize = 4;
    let n = x.len();
    if n >= LANES {
        let vectors = n / LANES;
        let ilp_rows = vectors / ILP;
        let mut lanes = [0f32; LANES];
        for (lane, out) in lanes.iter_mut().enumerate() {
            let mut partial =
                multi_row_sum::<ILP>(ilp_rows, &|i, k| x[(i * ILP + k) * LANES + lane]);
            for v in ilp_rows * ILP..vectors {
                partial[0] += x[v * LANES + lane];
            }
            for k in 1..ILP {
                partial[0] += partial[k];
            }
            *out = partial[0];
        }
        let mut total = 0f32;
        for &v in &x[vectors * LANES..] {
            total += v;
        }
        for v in lanes {
            total += v;
        }
        total
    } else {
        let ilp_rows = n / ILP;
        let mut partial = multi_row_sum::<ILP>(ilp_rows, &|i, k| x[i * ILP + k]);
        for &v in &x[ilp_rows * ILP..] {
            partial[0] += v;
        }
        for k in 1..ILP {
            partial[0] += partial[k];
        }
        partial[0]
    }
}

pub fn torch_mean_ranges(scores: &[f32], ranges: &[(usize, usize)]) -> Result<f64, String> {
    let mut joined = Vec::new();
    for &(a, b) in ranges {
        if a > b || b > scores.len() {
            return Err("range outside the scores".to_string());
        }
        joined.extend_from_slice(&scores[a..b]);
    }
    if joined.is_empty() {
        return Err("at least one frame required".to_string());
    }
    Ok((torch_sum(&joined) / joined.len() as f32) as f64)
}
