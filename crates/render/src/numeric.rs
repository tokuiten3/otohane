pub(crate) use otohane_dsp::numeric::sum64;

pub(crate) fn python_float_sum(values: impl IntoIterator<Item = f64>) -> f64 {
    let mut sum = 0.0_f64;
    let mut compensation = 0.0_f64;
    for (index, x) in values.into_iter().enumerate() {
        if index == 0 {
            sum = 0.0 + x;
            continue;
        }
        let total = sum + x;
        compensation += if sum.abs() >= x.abs() {
            (sum - total) + x
        } else {
            (x - total) + sum
        };
        sum = total;
    }
    if compensation != 0.0 && compensation.is_finite() {
        sum + compensation
    } else {
        sum
    }
}
