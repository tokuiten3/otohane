use crate::ctc_kernel::{self, AlignJob, Aligned, WindowOutcome};

#[expect(
    clippy::too_many_arguments,
    reason = "The signature is shared by the pinned ASR acquisition callers and kernel"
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
        return Err("emission length differs from frames x classes".into());
    }
    if classes > 256 || blank >= classes || star > classes || blank == star {
        return Err("invalid CTC class geometry".into());
    }
    let valid_logp = |p: f32| p.is_finite() || p == f32::NEG_INFINITY;
    if !valid_logp(star_logp) {
        return Err("invalid wildcard log probability".into());
    }
    for (lo, hi, labels) in jobs {
        if lo > hi || *hi > total {
            return Err("window outside the emission".into());
        }
        if labels.is_empty()
            || labels.iter().any(|&label| {
                label < 0
                    || label as usize == blank
                    || label as usize > classes
                    || (label as usize == classes && star != classes)
            })
        {
            return Err("invalid CTC target labels".into());
        }
        let rows = &emission[lo * classes..hi * classes];
        if rows.chunks_exact(classes).any(|row| {
            row.iter()
                .enumerate()
                .any(|(label, &p)| label != star && !valid_logp(p))
        }) {
            return Err("invalid CTC emission log probability".into());
        }
    }

    let mut outcomes = ctc_kernel::ctc_forced_align(
        emission, classes, total, jobs, blank, star, star_logp, threads,
    )?;
    for ((lo, hi, labels), outcome) in jobs.iter().zip(&mut outcomes) {
        if let WindowOutcome::Aligned(aligned) = outcome {
            let rows = &emission[lo * classes..hi * classes];
            let possible = |range: std::ops::Range<usize>, label: usize| {
                if range.is_empty() {
                    return true;
                }
                if label == star {
                    return star_logp.is_finite();
                }
                rows[range.start * classes..range.end * classes]
                    .chunks_exact(classes)
                    .all(|row| row[label].is_finite())
            };
            if !trace_is_possible(aligned, labels, hi - lo, blank, possible) {
                *outcome = WindowOutcome::Infeasible(
                    "no feasible CTC path covers the requested target".into(),
                );
            }
        }
    }
    Ok(outcomes)
}

fn trace_is_possible(
    aligned: &Aligned,
    labels: &[i32],
    frames: usize,
    blank: usize,
    possible: impl Fn(std::ops::Range<usize>, usize) -> bool,
) -> bool {
    if aligned.tokens != labels
        || aligned.spans.len() != 2 * labels.len()
        || aligned.scores.len() != frames
        || aligned.scores.iter().any(|p| !p.is_finite())
    {
        return false;
    }
    let mut at = 0;
    for (&label, &[start, end]) in labels.iter().zip(aligned.spans.as_chunks::<2>().0) {
        if start < at as i64
            || end <= start
            || end > frames as i64
            || !possible(at..start as usize, blank)
            || !possible(start as usize..end as usize, label as usize)
        {
            return false;
        }
        at = end as usize;
    }
    possible(at..frames, blank)
}
