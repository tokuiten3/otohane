/// Merge touching or overlapping half-open frame ranges, discarding empty ranges.
pub fn merge<R>(mut ranges: Vec<R>) -> Vec<R>
where
    R: Copy + Into<[i64; 2]> + From<[i64; 2]>,
{
    ranges.sort_unstable_by_key(|&range| range.into());
    let mut merged: Vec<R> = Vec::new();
    for range in ranges {
        let [start, end] = range.into();
        if start >= end {
            continue;
        }
        if let Some(last) = merged.last_mut() {
            let [left, right] = (*last).into();
            if start <= right {
                *last = [left, right.max(end)].into();
                continue;
            }
        }
        merged.push(range);
    }
    merged
}

/// Subtract sorted, merged coverage from sorted, merged target ranges.
pub fn subtract<R>(target: &[R], covered: &[R]) -> Vec<R>
where
    R: Copy + Into<[i64; 2]> + From<[i64; 2]>,
{
    let mut missing = Vec::new();
    for &range in target {
        let [mut start, end] = range.into();
        for &mask in covered {
            let [from, to] = mask.into();
            if to <= start {
                continue;
            }
            if from >= end {
                break;
            }
            if from > start {
                missing.push([start, from].into());
            }
            start = to;
        }
        if start < end {
            missing.push([start, end].into());
        }
    }
    missing
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_touching_and_nested_ranges_have_one_union() {
        assert!(merge(vec![(4, 4), (7, 2)]).is_empty());
        assert_eq!(merge(vec![(6, 9), (2, 5), (5, 6), (3, 4)]), vec![(2, 9)]);
    }

    #[test]
    fn subtract_handles_full_coverage_and_empty_ranges() {
        let targets = [[2, 5], [7, 10]];
        assert_eq!(subtract(&targets, &[]), targets);
        assert!(subtract(&targets, &[[0, 12]]).is_empty());
        assert!(subtract(&[], &targets).is_empty());
        assert_eq!(
            subtract(&targets, &[[3, 4], [5, 7], [8, 11]]),
            vec![[2, 3], [4, 5], [7, 8]]
        );
    }
}
