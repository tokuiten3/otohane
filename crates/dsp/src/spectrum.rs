use rustfft::{num_complex::Complex, FftPlanner};

pub const EDGES: [u32; 7] = [0, 300, 1000, 3000, 6000, 12000, 20000];

pub fn relative_bands(samples: &[f64], channels: usize, rate: u32) -> [Option<f64>; 6] {
    const N: usize = 2048;
    const H: usize = N / 2;
    if !matches!(channels, 1 | 2) || rate == 0 || !samples.len().is_multiple_of(channels) {
        return [None; 6];
    }
    let frames = samples.len() / channels;
    let fft = FftPlanner::new().plan_fft_forward(N);
    let mut buf = vec![Complex::default(); N];
    let mut scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
    let window = (0..N)
        .map(|i| (std::f64::consts::PI * i as f64 / N as f64).sin().powi(2))
        .collect::<Vec<_>>();
    let mut power = [0.0; 6];
    for center in (0..frames + H).step_by(H) {
        for c in 0..channels {
            for (i, v) in buf.iter_mut().enumerate() {
                let t = center + i;
                let x = if (H..frames + H).contains(&t) {
                    samples[(t - H) * channels + c]
                } else {
                    0.0
                };
                *v = Complex::new(x * window[i], 0.0);
            }
            fft.process_with_scratch(&mut buf, &mut scratch);
            for (k, v) in buf.iter().enumerate().take(H).skip(1) {
                let hz = k as f64 * f64::from(rate) / N as f64;
                let band = EDGES.partition_point(|&edge| f64::from(edge) <= hz) - 1;
                if let Some(p) = power.get_mut(band) {
                    *p += v.norm_sqr();
                }
            }
        }
    }
    std::array::from_fn(|i| {
        (rate >= 2 * EDGES[i + 1] && rate >= 2000 && power[1] > 0.0 && power[i] > 0.0)
            .then(|| 10.0 * (power[i] / power[1]).log10())
            .filter(|v| v.is_finite())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bands_preserve_antiphase_and_reject_partial_bands() {
        let tone = (0..16000)
            .flat_map(|i| {
                let t = std::f64::consts::TAU * i as f64 / 16000.0;
                let x = (500.0 * t).sin() + 0.5 * (4000.0 * t).sin();
                [x, -x]
            })
            .collect::<Vec<_>>();
        let b = relative_bands(&tone, 2, 16000);
        assert!((b[3].unwrap() + 6.02).abs() < 0.05);
        assert_eq!(b[4], None);
        assert_eq!(relative_bands(&[0.0; 8], 1, 48000), [None; 6]);
    }
}
