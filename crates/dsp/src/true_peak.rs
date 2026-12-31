#[rustfmt::skip]
const SCIPY_1_17_1_KAISER5_HALF_TAPS_8X: [f64; 81] = [
    -1.4320060972665792e-18, -0.0005262845255495365, -0.001130630326646192, -0.0017011516041764096,
    -0.0021032287794222233, -0.0022040279421514882, -0.0019017230162046977, -0.001154043530412906,
    3.709148525424352e-18, 0.001430974828692569, 0.0029265988746738896, 0.0042174332519425125,
    0.005018676283901019, 0.005082504354909249, 0.004252442234159257, 0.002509520616389373,
    -6.98932474245222e-18, -0.0029635577303717383, -0.005932223664106273, -0.008380758985809563,
    -0.009791117560131582, -0.00974738715010772, -0.008026357935880005, -0.0046665317194615735,
    1.1214561846425573e-17, 0.005363702030614435, 0.010605397250452236, 0.014810523037220726,
    0.01711565076494322, 0.016865531847030452, 0.013754357450441334, 0.007924470740077521,
    -1.618442114629022e-17, -0.008958433804361144, -0.017579674427058684, -0.024376609040218884,
    -0.027984087539222, -0.02740456726717892, -0.022220529160845263, -0.012733809117321427,
    2.1565455267154926e-17, 0.014259654575299173, 0.02786772351742909, 0.03849978206534003,
    0.04405276003949534, 0.04301776529772326, 0.034796262585769865, 0.01990150689582975,
    -2.6923338939437574e-17, -0.022230738938573847, -0.04342434418040092, -0.05999450864108587,
    -0.0686905245310441, -0.06715958318076186, -0.054427067488826884, -0.03121040220359999,
    3.1773903242083447e-17, 0.03512924731484537, 0.06897433656384054, 0.09588566093586681,
    0.11059293327539116, 0.10906594731969751, 0.0892859346007704, 0.05180599978596962,
    -3.5645688995756664e-17, -0.06006364536310648, -0.12013782981442471, -0.17066272129902357,
    -0.20189027035230186, -0.2051336929948219, -0.17398278219113975, -0.10532123201945945,
    3.8144238230055815e-17, 0.13694048870145462, 0.29655140888920584, 0.46674771439937374,
    0.6334944353482358, 0.7822736532508426, 0.899658628631181, 0.9748036763340873,
    1.0006655482642264,
];

fn cardinal_dc_normalized_taps() -> [f64; 161] {
    let mut taps =
        std::array::from_fn(|i: usize| SCIPY_1_17_1_KAISER5_HALF_TAPS_8X[i.min(160 - i)]);
    for tap in taps.iter_mut().step_by(8) {
        *tap = 0.0;
    }
    taps[80] = 1.0;
    for phase in 1..8 {
        let sum: f64 = taps.iter().skip(phase).step_by(8).sum();
        for tap in taps.iter_mut().skip(phase).step_by(8) {
            *tap /= sum;
        }
    }
    taps
}

pub fn true_peak_8x_with(
    samples: &[f64],
    channels: usize,
    visit_above: f64,
    visit_magnitude_at_eighth_frame: impl FnMut(i64, usize, f64),
) -> Result<Vec<f64>, &'static str> {
    measure(
        samples,
        channels,
        visit_above,
        0,
        true,
        visit_magnitude_at_eighth_frame,
    )
}

const HISTORY_FRAMES: usize = 160 / 8;

/// Measures consecutive blocks of one stream exactly as `true_peak_8x_with` measures the whole.
#[derive(Debug, Clone)]
pub struct TruePeakMeter {
    channels: usize,
    visit_above: f64,
    window: Vec<f64>,
    window_start_frame: usize,
    peaks: Vec<f64>,
}

impl TruePeakMeter {
    pub fn new(channels: usize, visit_above: f64) -> Self {
        Self {
            channels,
            visit_above,
            window: Vec::new(),
            window_start_frame: 0,
            peaks: vec![0.0; channels],
        }
    }

    pub fn push(
        &mut self,
        samples: &[f64],
        last_block: bool,
        mut visit_magnitude_at_eighth_frame: impl FnMut(i64, usize, f64),
    ) -> Result<(), &'static str> {
        let measured_samples = self.window.len();
        self.window.extend_from_slice(samples);
        let origin = self.window_start_frame as i64 * 8;
        let peaks = measure(
            &self.window,
            self.channels,
            self.visit_above,
            measured_samples,
            last_block,
            |eighths, channel, magnitude| {
                visit_magnitude_at_eighth_frame(origin + eighths, channel, magnitude)
            },
        )?;
        for (peak, block_peak) in self.peaks.iter_mut().zip(peaks) {
            *peak = peak.max(block_peak);
        }
        let expired = self
            .window
            .len()
            .saturating_sub(HISTORY_FRAMES * self.channels);
        self.window.drain(..expired);
        self.window_start_frame += expired / self.channels;
        Ok(())
    }

    pub fn peaks(&self) -> &[f64] {
        &self.peaks
    }
}

fn measure(
    samples: &[f64],
    channels: usize,
    visit_above: f64,
    measured_samples: usize,
    last_block: bool,
    mut visit_magnitude_at_eighth_frame: impl FnMut(i64, usize, f64),
) -> Result<Vec<f64>, &'static str> {
    if channels == 0
        || !samples.len().is_multiple_of(channels)
        || samples.iter().any(|x| !x.is_finite())
    {
        return Err("invalid PCM geometry or non-finite sample");
    }
    let frames = samples.len() / channels;
    let mut peaks = Vec::new();
    peaks
        .try_reserve_exact(channels)
        .map_err(|_| "true peak channel allocation failed")?;
    peaks.resize(channels, 0.0_f64);
    if frames == 0 {
        return Ok(peaks);
    }
    let taps = cardinal_dc_normalized_taps();
    let last = (frames - 1)
        .checked_mul(8)
        .and_then(|n| n.checked_add(160))
        .filter(|&n| i64::try_from(n).is_ok())
        .ok_or("PCM too long")?;
    let phases: [Vec<f64>; 8] =
        std::array::from_fn(|p| taps.iter().skip(p).step_by(8).copied().collect());
    let measure = |range: std::ops::Range<usize>| {
        let mut peaks = vec![0.0_f64; channels];
        let mut visits = Vec::new();
        for t in range {
            let (q, p) = (t / 8, t % 8);
            let start = t.saturating_sub(160).div_ceil(8);
            let end = q.min(frames - 1);
            for (ch, peak) in peaks.iter_mut().enumerate() {
                let magnitude = if p == 0 {
                    t.checked_sub(80)
                        .map(|k| k / 8)
                        .filter(|&i| i < frames)
                        .map_or(0.0, |i| samples[i * channels + ch].abs())
                } else {
                    let mut y = 0.0;
                    let column = &phases[p][q - end..=q - start];
                    for (x, tap) in samples[start * channels + ch..]
                        .iter()
                        .step_by(channels)
                        .zip(column.iter().rev())
                    {
                        y += x * tap;
                    }
                    y.abs()
                };
                if !magnitude.is_finite() {
                    return Err("nonfinite FIR output");
                }
                *peak = peak.max(magnitude);
                if magnitude > visit_above {
                    visits.push((t as i64 - 80, ch, magnitude));
                }
            }
        }
        Ok((peaks, visits))
    };
    let workers = std::thread::available_parallelism().map_or(1, |n| n.get());
    let first = measured_samples / channels * 8;
    let total = if last_block { last + 1 } else { frames * 8 };
    const MAX_VISITS_PER_WORKER: usize = 65_536;
    let max_span = if visit_above < f64::INFINITY {
        (MAX_VISITS_PER_WORKER / channels).max(1)
    } else {
        total
    };
    let span = total.div_ceil(workers).max(1 << 16).min(max_span);
    let mut ranges = (first..total)
        .step_by(span)
        .map(|first| first..first.saturating_add(span).min(total));
    loop {
        let batch = ranges.by_ref().take(workers);
        let mut batch = batch.peekable();
        if batch.peek().is_none() {
            break;
        }
        let measured: Vec<_> = std::thread::scope(|scope| {
            let measure = &measure;
            let handles: Vec<_> = batch
                .map(|range| scope.spawn(move || measure(range)))
                .collect();
            handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                })
                .collect()
        });
        for part in measured {
            let (part_peaks, visits) = part?;
            for (peak, part_peak) in peaks.iter_mut().zip(part_peaks) {
                *peak = peak.max(part_peak);
            }
            for (eighths, channel, magnitude) in visits {
                visit_magnitude_at_eighth_frame(eighths, channel, magnitude);
            }
        }
    }
    Ok(peaks)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cardinal_phase_and_dc_gain_are_preserved() {
        let taps = cardinal_dc_normalized_taps();
        for (index, tap) in taps.iter().enumerate().step_by(8) {
            assert_eq!(*tap, if index == 80 { 1.0 } else { 0.0 });
        }
        for phase in 0..8 {
            let gain: f64 = taps.iter().skip(phase).step_by(8).sum();
            assert!((gain - 1.0).abs() <= 4.0 * f64::EPSILON);
        }
    }
}
