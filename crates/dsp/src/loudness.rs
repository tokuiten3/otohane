/// Adapted from libebur128 v1.2.6 `ebur128_init_filter` (MIT; see LICENSE-LIBEBUR128.txt).
fn k_coefficients(sample_rate: u32) -> Result<[[f64; 5]; 2], &'static str> {
    let rate = sample_rate as f64;
    if rate / 2.0 <= 1681.974450955533 {
        return Err("K-weighting shelf frequency must be below Nyquist");
    }
    let k = (std::f64::consts::PI * 1681.974450955533 / rate).tan();
    let q = 0.7071752369554196;
    let vh = 10f64.powf(3.999843853973347 / 20.0);
    let vb = vh.powf(0.4996667741545416);
    let a = 1.0 + k / q + k * k;
    let shelf = [
        (vh + vb * k / q + k * k) / a,
        2.0 * (k * k - vh) / a,
        (vh - vb * k / q + k * k) / a,
        2.0 * (k * k - 1.0) / a,
        (1.0 - k / q + k * k) / a,
    ];
    let k = (std::f64::consts::PI * 38.13547087602444 / rate).tan();
    let q = 0.5003270373238773;
    let a = 1.0 + k / q + k * k;
    let highpass = [
        1.0,
        -2.0,
        1.0,
        2.0 * (k * k - 1.0) / a,
        (1.0 - k / q + k * k) / a,
    ];
    Ok([shelf, highpass])
}

fn biquad(x: f64, c: &[f64; 5], s: &mut [f64; 4]) -> f64 {
    let y = c[0] * x + c[1] * s[0] + c[2] * s[1] - c[3] * s[2] - c[4] * s[3];
    *s = [x, s[0], y, s[2]];
    y
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LoudnessBlock {
    pub start_frame: usize,
    pub end_frame: usize,
    pub weighted_energy: f64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BlockLoudness {
    pub blocks: Vec<LoudnessBlock>,
    pub integrated_lufs: Option<f64>,
}

pub fn measure_blocks<'a>(
    chunks: impl IntoIterator<Item = &'a [f64]>,
    channel_weights: &[f64],
    sample_rate: u32,
) -> Result<BlockLoudness, &'static str> {
    let mut meter = LoudnessMeter::new(channel_weights, sample_rate)?;
    for chunk in chunks {
        meter.consume(chunk)?;
    }
    meter.finish()
}

pub struct LoudnessMeter<'a> {
    weights: &'a [f64],
    filters: [[f64; 5]; 2],
    states: Vec<[[f64; 4]; 2]>,
    window: usize,
    hop: usize,
    pending: std::collections::VecDeque<f64>,
    start: usize,
    failed: bool,
    blocks: Vec<LoudnessBlock>,
}

impl<'a> LoudnessMeter<'a> {
    pub fn new(weights: &'a [f64], sample_rate: u32) -> Result<Self, &'static str> {
        Self::with_window(weights, sample_rate, 400)
    }

    pub fn with_window(
        weights: &'a [f64],
        sample_rate: u32,
        window_ms: u32,
    ) -> Result<Self, &'static str> {
        if window_ms < 100 {
            return Err("loudness window shorter than hop");
        }
        if weights.iter().any(|g| !g.is_finite() || *g < 0.0) || !weights.iter().any(|g| *g > 0.0) {
            return Err("invalid BS.1770 channel weights");
        }
        let filters = k_coefficients(sample_rate)?;
        let window =
            (f64::from(sample_rate) * f64::from(window_ms) / 1000.).round_ties_even() as usize;
        let hop = (f64::from(sample_rate) * 0.1).round_ties_even() as usize;
        Ok(Self {
            weights,
            filters,
            states: vec![[[0.0; 4]; 2]; weights.len()],
            window,
            hop,
            pending: std::collections::VecDeque::new(),
            start: 0,
            failed: false,
            blocks: Vec::new(),
        })
    }

    pub fn consume(&mut self, chunk: &[f64]) -> Result<(), &'static str> {
        let channels = self.weights.len();
        if !chunk.len().is_multiple_of(channels) {
            return Err("incomplete interleaved loudness frame");
        }
        if self.failed {
            return Err("loudness meter has failed");
        }
        let result = self.consume_frames(chunk);
        self.failed = result.is_err();
        result
    }

    fn consume_frames(&mut self, chunk: &[f64]) -> Result<(), &'static str> {
        let channels = self.weights.len();
        let [shelf, highpass] = &self.filters;
        for frame in chunk.chunks_exact(channels) {
            let energy = frame
                .iter()
                .zip(self.weights)
                .zip(&mut self.states)
                .map(|((&sample, &weight), [s, h])| {
                    let filtered = biquad(biquad(sample, shelf, s), highpass, h);
                    filtered * filtered * weight
                })
                .sum::<f64>();
            if !energy.is_finite() {
                return Err("nonfinite BS.1770 energy");
            }
            self.pending.push_back(energy);
            if self.pending.len() == self.window {
                let end = self
                    .start
                    .checked_add(self.window)
                    .ok_or("loudness frame index overflow")?;
                let weighted_energy = self.pending.iter().sum::<f64>() / self.window as f64;
                if !weighted_energy.is_finite() {
                    return Err("nonfinite BS.1770 block energy");
                }
                self.blocks.push(LoudnessBlock {
                    start_frame: self.start,
                    end_frame: end,
                    weighted_energy,
                });
                self.pending.drain(..self.hop);
                self.start = self
                    .start
                    .checked_add(self.hop)
                    .ok_or("loudness frame index overflow")?;
            }
        }
        Ok(())
    }

    pub fn finish(self) -> Result<BlockLoudness, &'static str> {
        if self.failed {
            return Err("loudness meter has failed");
        }
        Ok(BlockLoudness {
            integrated_lufs: gated_lufs(self.blocks.iter().map(|x| x.weighted_energy))?,
            blocks: self.blocks,
        })
    }
}

pub fn integrated_lufs(energies: &[f64]) -> Result<Option<f64>, &'static str> {
    if energies.iter().any(|e| !e.is_finite() || *e < 0.0) {
        return Err("invalid energy");
    }
    gated_lufs(energies.iter().copied())
}

fn gated_lufs(energies: impl Iterator<Item = f64> + Clone) -> Result<Option<f64>, &'static str> {
    let to_lufs = |e: f64| -0.691 + 10.0 * e.log10();
    let absolute = energies.filter(|&e| e > 0.0 && to_lufs(e) > -70.0);
    let mean = |(sum, count): (f64, usize)| {
        if !sum.is_finite() {
            return Err("nonfinite BS.1770 gated energy");
        }
        Ok((count > 0).then(|| sum / count as f64))
    };
    let accumulate = |(sum, count), energy| (sum + energy, count + 1);
    let Some(average) = mean(absolute.clone().fold((0.0, 0), accumulate))? else {
        return Ok(None);
    };
    let relative = to_lufs(average) - 10.0;
    let gated = absolute.filter(|&e| to_lufs(e) > relative);
    Ok(mean(gated.fold((0.0, 0), accumulate))?.map(to_lufs))
}

/// Ungated K-weighted loudness for clips shorter than the BS.1770 block window.
pub fn ungated_k_weighted_lufs(
    samples: &[f64],
    channel_weights: &[f64],
    sample_rate: u32,
) -> Result<Option<f64>, &'static str> {
    if channel_weights.is_empty()
        || !samples.len().is_multiple_of(channel_weights.len())
        || samples.iter().any(|x| !x.is_finite())
        || channel_weights.iter().any(|x| !x.is_finite() || *x < 0.0)
        || !channel_weights.iter().any(|x| *x > 0.0)
    {
        return Err("invalid interleaved loudness input");
    }
    let [shelf, highpass] = k_coefficients(sample_rate)?;
    let mut states = vec![[[0.0; 4]; 2]; channel_weights.len()];
    let mut energy = 0.0;
    for frame in samples.chunks_exact(channel_weights.len()) {
        energy += frame
            .iter()
            .zip(channel_weights)
            .zip(&mut states)
            .map(|((&sample, &weight), [s, h])| {
                let filtered = biquad(biquad(sample, &shelf, s), &highpass, h);
                filtered * filtered * weight
            })
            .sum::<f64>();
    }
    let frames = samples.len() / channel_weights.len();
    if frames == 0 {
        return Ok(None);
    }
    let mean = energy / frames as f64;
    if !mean.is_finite() {
        return Err("nonfinite BS.1770 energy");
    }
    Ok((mean > 0.0).then(|| -0.691 + 10.0 * mean.log10()))
}

#[cfg(test)]
mod short_clip_tests {
    use super::ungated_k_weighted_lufs;

    #[test]
    fn measures_a_short_clip_without_a_400ms_block() {
        let samples: Vec<f64> = (0..9_600)
            .map(|i| 0.1 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin())
            .collect();
        let measured = ungated_k_weighted_lufs(&samples, &[1.0], 48_000).unwrap();
        assert!(measured.is_some_and(f64::is_finite));
        assert_eq!(ungated_k_weighted_lufs(&[], &[1.0], 48_000).unwrap(), None);
    }
}
