//! CTC forced alignment with PyTorch-compatible scoring. Adapted from:
//!
//! - torchaudio v2.8.0 `forced_align/cpu/compute.cpp` (BSD-2-Clause; see LICENSE-TORCHAUDIO.txt)
//! - SLEEF `xexpf` (BSL-1.0; see LICENSE-SLEEF.txt)
//! - PyTorch v2.10.0 `SumKernel.cpp` (BSD-3-Clause; see LICENSE-PYTORCH.txt)

use std::ops::Range;

const NEG_INF: f32 = f32::NEG_INFINITY;

/// Row-major log probabilities. The wildcard class `star` scores `star_logp` in every frame and
/// may be one past the last class.
pub struct Emission<'a> {
    pub log_probs: &'a [f32],
    pub classes: usize,
    pub frames: usize,
    pub blank: usize,
    pub star: usize,
    pub star_logp: f32,
}

/// Holds one frame range per target and one probability per frame.
#[derive(Clone, Debug)]
pub struct Aligned {
    pub spans: Vec<Range<usize>>,
    pub scores: Vec<f32>,
}

#[derive(Clone, Debug)]
pub enum WindowOutcome {
    Aligned(Aligned),
    Infeasible(String),
}

pub fn forced_align(emission: &Emission<'_>, targets: &[usize]) -> Result<WindowOutcome, String> {
    validate(emission, targets)?;
    let &Emission {
        log_probs,
        classes,
        frames,
        blank,
        star,
        star_logp,
    } = emission;
    let labels = targets.len();
    let repeats = targets.windows(2).filter(|pair| pair[0] == pair[1]).count();
    if frames < labels + repeats {
        return Ok(WindowOutcome::Infeasible(format!(
            "targets length is too long for CTC. Found log_probs length: {frames}, targets length: {labels}, and number of repeats: {repeats}"
        )));
    }
    let path = best_path(emission, targets, labels + repeats)?;
    let path_logp: Vec<f32> = path
        .iter()
        .enumerate()
        .map(|(t, &class)| {
            if class == star {
                star_logp
            } else {
                log_probs[t * classes + class]
            }
        })
        .collect();
    let scores: Vec<f32> = path_logp.iter().map(|&p| sleef_expf(p)).collect();
    let mut emitted = Vec::with_capacity(labels);
    let mut spans = Vec::with_capacity(labels);
    let mut start = 0;
    for run in path.chunk_by(|a, b| a == b) {
        let end = start + run.len();
        if run[0] != blank {
            emitted.push(run[0]);
            spans.push(start..end);
        }
        start = end;
    }
    if emitted != targets || path_logp.iter().chain(&scores).any(|p| !p.is_finite()) {
        return Ok(WindowOutcome::Infeasible(
            "no feasible CTC path covers the requested target".into(),
        ));
    }
    Ok(WindowOutcome::Aligned(Aligned { spans, scores }))
}

fn validate(emission: &Emission<'_>, targets: &[usize]) -> Result<(), String> {
    let &Emission {
        log_probs,
        classes,
        frames,
        blank,
        star,
        star_logp,
    } = emission;
    if frames.checked_mul(classes) != Some(log_probs.len()) {
        return Err("emission length differs from frames x classes".into());
    }
    if classes > 256 || blank >= classes || star > classes || blank == star {
        return Err("invalid CTC class geometry".into());
    }
    let valid_logp = |p: f32| p.is_finite() || p == NEG_INF;
    if !valid_logp(star_logp) {
        return Err("invalid wildcard log probability".into());
    }
    if targets.is_empty()
        || targets
            .iter()
            .any(|&label| label == blank || (label >= classes && label != star))
    {
        return Err("invalid CTC target labels".into());
    }
    if log_probs.chunks_exact(classes).any(|row| {
        row.iter()
            .enumerate()
            .any(|(class, &p)| class != star && !valid_logp(p))
    }) {
        return Err("invalid CTC emission log probability".into());
    }
    Ok(())
}

/// Returns the class of the most probable CTC path in every frame. `min_frames` is the shortest
/// window that can hold the targets, counting a blank between repeated labels.
fn best_path(
    emission: &Emission<'_>,
    targets: &[usize],
    min_frames: usize,
) -> Result<Vec<usize>, String> {
    let &Emission {
        log_probs,
        classes,
        frames,
        blank,
        star,
        star_logp,
    } = emission;
    let l = targets.len();
    let s = 2 * l + 1;
    let mut class = vec![blank as u16; s];
    let mut skip = vec![NEG_INF; s];
    for (index, &label) in targets.iter().enumerate() {
        let state = 2 * index + 1;
        class[state] = label as u16;
        if index > 0 && label != targets[index - 1] {
            skip[state] = 0.0;
        }
    }
    let mut alpha = [vec![NEG_INF; s + 2], vec![NEG_INF; s + 2]];
    let mut written_from = [0usize; 2];
    let cells = frames.checked_mul(s).ok_or("window too large")?;
    let mut back: Vec<u8> = Vec::new();
    back.try_reserve_exact(cells)
        .map_err(|_| format!("window of {frames} frames and {s} CTC states needs {cells} bytes"))?;
    back.resize(cells, 0);
    let mut row = [0f32; 257];
    let mut gathered = vec![0f32; s];
    let load = |t: usize, row: &mut [f32; 257]| {
        row[..classes].copy_from_slice(&log_probs[t * classes..(t + 1) * classes]);
        row[star] = star_logp;
    };

    let mut start: usize = if frames > min_frames { 0 } else { 1 };
    let mut end = 2;
    load(0, &mut row);
    for i in start..end {
        alpha[0][i + 2] = row[class[i] as usize];
    }
    written_from[0] = start;
    for t in 1..frames {
        if frames - t <= min_frames {
            if start % 2 == 1 && targets.get(start / 2) != targets.get(start / 2 + 1) {
                start += 1;
            }
            start += 1;
        }
        if t <= min_frames {
            if end.is_multiple_of(2) && end < 2 * l && targets[end / 2 - 1] != targets[end / 2] {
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
            steps[k] = u8::from(take2) * 2 + u8::from(take1);
        }
    }
    let last = &alpha[(frames - 1) % 2];
    let mut state = if last[s + 1] > last[s] { s - 1 } else { s - 2 };
    let mut path = vec![blank; frames];
    for t in (0..frames).rev() {
        if state % 2 == 1 {
            path[t] = targets[state / 2];
        }
        state -= usize::from(back[t * s + state]);
    }
    Ok(path)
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

const ILP: usize = 4;

fn multi_row_sum(size: usize, value: impl Fn(usize, usize) -> f32) -> [f32; ILP] {
    const LEVELS: usize = 4;
    let ceil_log2 = if size <= 1 {
        0
    } else {
        (usize::BITS - (size - 1).leading_zeros()) as usize
    };
    let level_power = 4.max(ceil_log2 / LEVELS);
    let level_step = 1usize << level_power;
    let level_mask = level_step - 1;
    let mut acc = [[0f32; ILP]; LEVELS];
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
    const LANES: usize = 4;
    let vectors = x.len() / LANES;
    let ilp_rows = vectors / ILP;
    let mut lanes = [0f32; LANES];
    for (lane, out) in lanes.iter_mut().enumerate() {
        let mut partial = multi_row_sum(ilp_rows, |i, k| x[(i * ILP + k) * LANES + lane]);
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
}

pub fn torch_mean_ranges(scores: &[f32], ranges: &[Range<usize>]) -> Result<f64, String> {
    let mut joined = Vec::new();
    for range in ranges {
        joined.extend_from_slice(
            scores
                .get(range.clone())
                .ok_or("range outside the scores")?,
        );
    }
    if joined.is_empty() {
        return Err("at least one frame required".to_string());
    }
    Ok((torch_sum(&joined) / joined.len() as f32) as f64)
}
