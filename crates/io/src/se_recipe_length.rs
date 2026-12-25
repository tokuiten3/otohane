use sha2::{Digest, Sha256};
use std::io;

const MAX_REPEATS: usize = 4;
const MAX_EXTENSIONS: usize = 64;
const DEFAULT_REPEAT_GAP_S: f64 = 1.5;

#[derive(Clone, Copy)]
pub struct LayerFrames {
    start: i128,
    length: i64,
    source: usize,
}

impl LayerFrames {
    pub fn new(start: u64, length: i64, source: usize) -> Self {
        Self {
            start: i128::from(start),
            length,
            source,
        }
    }

    fn end(self) -> i128 {
        self.start + i128::from(self.length)
    }
}

fn pattern_length(layers: &[LayerFrames]) -> i128 {
    layers.iter().map(|layer| layer.end()).max().unwrap_or(0)
}

fn seeded(seed: &str, tag: &str, count: usize) -> usize {
    let digest = Sha256::digest(format!("{seed}:{tag}").as_bytes());
    digest.iter().fold(0u128, |remainder, byte| {
        (remainder * 256 + u128::from(*byte)) % count as u128
    }) as usize
}

fn choose_pattern(lengths: &[i128], target: i128, seed: &str) -> usize {
    let mut tied = Vec::new();
    let mut best = u128::MAX;
    for (index, length) in lengths.iter().enumerate() {
        let delta = length.abs_diff(target);
        if delta < best {
            best = delta;
            tied.clear();
        }
        if delta == best {
            tied.push(index);
        }
    }
    if tied.len() == 1 {
        return tied[0];
    }
    tied[seeded(seed, "choose", tied.len())]
}

fn rank(length: i128, target: i128, index: usize) -> (u128, i128, usize) {
    (length.abs_diff(target), length, index)
}

fn split(layers: &[LayerFrames]) -> Option<(LayerFrames, Vec<LayerFrames>, LayerFrames)> {
    if layers.len() < 3 {
        return None;
    }
    let mut ordered = layers.to_vec();
    ordered.sort_by_key(|layer| layer.start);
    let last = (0..ordered.len()).max_by_key(|&index| (ordered[index].end(), index))?;
    if last == 0 {
        return None;
    }
    let tail = ordered.remove(last);
    let first = ordered.remove(0);
    Some((first, ordered, tail))
}

fn shrink(layers: &[LayerFrames], target: i128) -> Vec<LayerFrames> {
    let Some((first, middle, last)) = split(layers) else {
        return layers.to_vec();
    };
    let original_length = last.end();
    let mut best = (original_length.abs_diff(target), original_length, 0);
    let mut selection = None;
    let mut prefix_end = first.end();
    for (kept, next) in middle.iter().enumerate() {
        let tail = LayerFrames {
            start: last.start.min(prefix_end),
            ..last
        };
        let length = prefix_end.max(tail.end());
        let rank = (length.abs_diff(target), length, middle.len() - kept);
        if rank < best {
            best = rank;
            selection = Some((kept, tail));
        }
        prefix_end = prefix_end.max(next.end());
    }
    let Some((kept, tail)) = selection else {
        return layers.to_vec();
    };
    let mut result = Vec::with_capacity(kept + 2);
    result.push(first);
    result.extend_from_slice(&middle[..kept]);
    result.push(tail);
    result
}

fn extend(layers: &[LayerFrames], target: i128, seed: &str) -> Vec<LayerFrames> {
    let Some((first, middle, last)) = split(layers) else {
        return layers.to_vec();
    };
    let spacing = if let [layer] = middle.as_slice() {
        (layer.start - first.end()).max(0) + i128::from(layer.length)
    } else {
        let mut starts: Vec<_> = middle
            .windows(2)
            .map(|pair| pair[1].start - pair[0].start)
            .collect();
        starts.sort_unstable();
        let midpoint = starts.len() / 2;
        let median = if starts.len() % 2 == 1 {
            starts[midpoint]
        } else {
            let sum = starts[midpoint - 1] + starts[midpoint];
            let half = sum / 2;
            half + (sum % 2) * (half % 2)
        };
        median.max(1)
    };
    let mut start = middle.last().map_or(first.start, |layer| layer.start);
    let mut prefix_end = first.end().max(pattern_length(&middle));
    let mut best = rank(last.end(), target, 0);
    let mut additions = Vec::new();
    let mut chosen = 0;
    let mut total = last.end();
    for extension in 0..MAX_EXTENSIONS {
        if total >= target {
            break;
        }
        let index = seeded(seed, &format!("extend:{extension}"), middle.len());
        start += spacing;
        let layer = LayerFrames {
            start,
            ..middle[index]
        };
        additions.push(layer);
        prefix_end = prefix_end.max(layer.end());
        let count = extension + 1;
        total = prefix_end.max(last.end() + count as i128 * spacing);
        let candidate = rank(total, target, count);
        if candidate < best {
            best = candidate;
            chosen = count;
        }
    }
    if chosen == 0 {
        return layers.to_vec();
    }
    let mut fitted = Vec::with_capacity(middle.len() + chosen + 2);
    fitted.push(first);
    fitted.extend(middle);
    fitted.extend_from_slice(&additions[..chosen]);
    fitted.push(LayerFrames {
        start: last.start + chosen as i128 * spacing,
        ..last
    });
    fitted
}

fn repeat(layers: &[LayerFrames], length: i128, target: i128, gap: i128) -> Vec<LayerFrames> {
    let period = length + gap;
    let count = (1..=MAX_REPEATS)
        .min_by_key(|&count| {
            rank(
                length.max(length + (count - 1) as i128 * period),
                target,
                count,
            )
        })
        .unwrap_or(1);
    (0..count)
        .flat_map(|turn| {
            layers.iter().map(move |layer| LayerFrames {
                start: layer.start + turn as i128 * period,
                ..*layer
            })
        })
        .collect()
}

pub fn fit_recipe(
    patterns: &[Vec<LayerFrames>],
    target: Option<i64>,
    repeat_gap: Option<i64>,
    sample_rate: u32,
    seed: &str,
) -> io::Result<(usize, Vec<(usize, i64)>)> {
    if patterns
        .iter()
        .any(|pattern| pattern.is_empty() || pattern.iter().any(|layer| layer.length <= 0))
    {
        return Err(crate::invalid(
            "SE recipe layers must have a positive length",
        ));
    }
    let lengths: Vec<_> = patterns
        .iter()
        .map(|pattern| pattern_length(pattern))
        .collect();
    let maximum =
        lengths.iter().max().copied().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidData, "SE recipe has no patterns")
        })?;
    let target = target.map_or_else(
        || {
            let mut sorted = lengths.clone();
            sorted.sort_unstable();
            let midpoint = sorted.len() / 2;
            if sorted.len() % 2 == 1 {
                sorted[midpoint]
            } else {
                (sorted[midpoint - 1] + sorted[midpoint]).div_euclid(2)
            }
        },
        i128::from,
    );
    let chosen = choose_pattern(&lengths, target, seed);
    let layers = &patterns[chosen];
    let length = lengths[chosen];
    let fitted = if target > maximum {
        let gap = repeat_gap.map_or_else(
            || ((DEFAULT_REPEAT_GAP_S * f64::from(sample_rate)).round_ties_even() as i128).max(1),
            i128::from,
        );
        repeat(layers, length, target, gap)
    } else if length > target {
        shrink(layers, target)
    } else if length < target {
        extend(layers, target, seed)
    } else {
        layers.clone()
    };
    let fitted = fitted
        .into_iter()
        .map(|layer| {
            let offset = i64::try_from(layer.start).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidData, "SE layer frame overflow")
            })?;
            Ok((layer.source, offset))
        })
        .collect::<io::Result<_>>()?;
    Ok((chosen, fitted))
}

#[cfg(test)]
mod tests {
    use super::fit_recipe;
    use std::io;

    #[test]
    fn empty_recipe_reports_missing_patterns() {
        for target in [None, Some(48000)] {
            let error = fit_recipe(&[], target, None, 48000, "seed").unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::InvalidData);
            assert_eq!(error.to_string(), "SE recipe has no patterns");
        }
    }
}
