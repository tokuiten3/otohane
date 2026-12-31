/// Interpolates linearly between the two nearest ranks. Sorts `values` in place.
pub fn quantile(values: &mut [f64], q: f64) -> Option<f64> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(f64::total_cmp);
    let position = q * (values.len() - 1) as f64;
    let (low, high) = (position.floor() as usize, position.ceil() as usize);
    Some(values[low] + (values[high] - values[low]) * (position - low as f64))
}

/// Averages the two middle values of an even count. Sorts `values` in place and panics when it is
/// empty.
pub fn median(values: &mut [f64]) -> f64 {
    values.sort_by(f64::total_cmp);
    let middle = values.len() / 2;
    if values.len().is_multiple_of(2) {
        (values[middle - 1] + values[middle]) / 2.0
    } else {
        values[middle]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_interpolate_between_unsorted_neighbors() {
        let values = [-31.7, -80.3, -12.9, -55.1, -47.6, -23.4];
        for (q, expected) in [
            (0.05, -80.3 + (-55.1 - -80.3) * 0.25),
            (0.1, -80.3 + (-55.1 - -80.3) * 0.5),
            (0.5, -47.6 + (-31.7 - -47.6) * 0.5),
            (0.9, -23.4 + (-12.9 - -23.4) * 0.5),
        ] {
            assert_eq!(quantile(&mut values.clone(), q), Some(expected));
        }
        assert_eq!(quantile(&mut [-3.5], 0.9), Some(-3.5));
        assert_eq!(quantile(&mut [], 0.5), None);
    }

    #[test]
    fn medians_average_the_middle_pair() {
        assert_eq!(median(&mut [7.0, -2.0, 3.0]), 3.0);
        assert_eq!(median(&mut [7.0, -2.0, 3.0, 4.0]), 3.5);
        assert_eq!(median(&mut [-3.5]), -3.5);
    }
}
