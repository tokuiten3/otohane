use std::sync::Arc;

use rustfft::{num_complex::Complex, Fft, FftPlanner};

use crate::dialogue_gap::{
    LINE_GAP_CUT_SNAP_SECONDS, LINE_GAP_KEEP_AFTER_SECONDS, LINE_GAP_KEEP_BEFORE_SECONDS,
};
use crate::silence::{levels_db, quiet_cutoff_db, window_rms, WINDOW_SECONDS};

pub fn window_frames(rate: u32) -> usize {
    ((f64::from(rate) * WINDOW_SECONDS).round() as usize).max(1)
}

pub struct BandMeter {
    spectrum: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
    fft: Arc<dyn Fft<f64>>,
    low_bins: Option<usize>,
}

pub struct WindowPower {
    pub mean_square: [f64; 2],
    pub low_energy: f64,
    pub energy: f64,
}

impl BandMeter {
    pub fn new(rate: u32) -> Self {
        let frames = window_frames(rate);
        let fft = FftPlanner::new().plan_fft_forward(frames);
        let scratch = vec![Complex::default(); fft.get_inplace_scratch_len()];
        const UPPER_BAND_START_HZ: usize = 200;
        let low_bins = (rate != 0).then(|| {
            (UPPER_BAND_START_HZ * frames)
                .div_ceil(rate as usize)
                .min(frames / 2 + 1)
        });
        Self {
            spectrum: vec![Complex::default(); frames],
            scratch,
            fft,
            low_bins,
        }
    }

    /// A short last window is zero-padded for the spectrum only, keeping the same bin frequencies.
    pub fn measure(&mut self, samples: &[f64], channels: usize) -> WindowPower {
        self.finite_power(samples, channels).unwrap_or(WindowPower {
            mean_square: [f64::NAN; 2],
            low_energy: f64::NAN,
            energy: f64::NAN,
        })
    }

    fn finite_power(&mut self, samples: &[f64], channels: usize) -> Option<WindowPower> {
        let low_bins = self.low_bins?;
        if !matches!(channels, 1 | 2)
            || samples.is_empty()
            || !samples.len().is_multiple_of(channels)
            || samples.len() / channels > self.spectrum.len()
        {
            return None;
        }
        let frames = samples.len() / channels;
        let mut energy = 0.0;
        let mut low_energy = 0.0;
        let mut mean_square = [0.0; 2];
        let fft_frames = self.spectrum.len();
        for (channel, power) in mean_square.iter_mut().take(channels).enumerate() {
            self.spectrum.fill(Complex::default());
            let mut sum = 0.0;
            for (bin, sample) in self
                .spectrum
                .iter_mut()
                .zip(samples[channel..].iter().step_by(channels))
            {
                bin.re = *sample;
                sum += sample * sample;
            }
            *power = sum / frames as f64;
            energy += sum;
            self.fft
                .process_with_scratch(&mut self.spectrum, &mut self.scratch);
            let low = self.spectrum[..low_bins]
                .iter()
                .enumerate()
                .map(|(i, bin)| {
                    if i == 0 || i * 2 == fft_frames {
                        bin.norm_sqr()
                    } else {
                        2.0 * bin.norm_sqr()
                    }
                })
                .sum::<f64>();
            low_energy += low / fft_frames as f64;
        }
        (energy.is_finite() && low_energy.is_finite()).then_some(WindowPower {
            mean_square,
            low_energy,
            energy,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Levels {
    pub window: i64,
    pub db: Vec<f32>,
    pub quiet_below_db: f32,
    pub floor_db: f32,
}

pub struct LevelMeter {
    channels: usize,
    window: usize,
    window_samples: Option<usize>,
    pending: Vec<f32>,
    rms: Vec<f32>,
}

impl LevelMeter {
    pub fn new(rate: u32, channels: usize) -> Self {
        let window = window_frames(rate);
        let window_samples = window
            .checked_mul(channels)
            .filter(|&size| rate > 0 && size > 0);
        Self {
            channels,
            window,
            window_samples,
            pending: Vec::new(),
            rms: Vec::new(),
        }
    }

    pub fn push(&mut self, interleaved: &[f64]) {
        let Some(size) = self.window_samples else {
            return;
        };
        self.pending.extend(interleaved.iter().map(|&v| v as f32));
        let whole = self.pending.len() / size * size;
        if whole > 0 {
            self.rms.extend(window_rms(
                &self.pending[..whole],
                self.channels,
                self.window,
            ));
            self.pending.drain(..whole);
        }
    }

    pub fn finish(mut self) -> Option<Levels> {
        self.window_samples?;
        if !self.pending.len().is_multiple_of(self.channels) {
            return None;
        }
        if !self.pending.is_empty() {
            self.rms
                .extend(window_rms(&self.pending, self.channels, self.window));
        }
        let db = levels_db(self.rms);
        let (floor_db, quiet_below_db) = quiet_cutoff_db(&db)?;
        Some(Levels {
            window: self.window as i64,
            db,
            quiet_below_db,
            floor_db,
        })
    }
}

impl Levels {
    fn quietest(&self, lo: i64, hi: i64, prefer_late: bool) -> Option<i64> {
        let w = self.window;
        if w <= 0 {
            return None;
        }
        let first = i64::try_from((lo.max(0) as u64).div_ceil(w as u64)).ok()?;
        let last = hi / w;
        (first..last.min(self.db.len() as i64))
            .filter_map(|i| Some((i, *self.db.get(usize::try_from(i).ok()?)?)))
            .min_by(|x, y| {
                x.1.total_cmp(&y.1).then(if prefer_late {
                    y.0.cmp(&x.0)
                } else {
                    x.0.cmp(&y.0)
                })
            })
            .map(|(i, _)| i * w + w / 2)
    }

    fn level_at(&self, frame: i64) -> Option<f32> {
        if self.window <= 0 {
            return None;
        }
        let i = (frame / self.window).min(self.db.len() as i64 - 1);
        self.db.get(usize::try_from(i).ok()?).copied()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Edge {
    Start,
    End,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CutMethod {
    Margin,
    Proportional,
    LineEdge,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cut {
    pub frame: i64,
    pub method: CutMethod,
    pub level_db: Option<f32>,
    pub quiet: bool,
}

pub fn cut(edge: Edge, gap: (i64, i64), levels: &Levels, rate: f64) -> Cut {
    let r = |s: f64| i128::from((s * rate).round() as i64);
    let (lo, hi) = (i128::from(gap.0), i128::from(gap.1));
    let (after, before, snap) = (
        r(LINE_GAP_KEEP_AFTER_SECONDS),
        r(LINE_GAP_KEEP_BEFORE_SECONDS),
        r(LINE_GAP_CUT_SNAP_SECONDS),
    );
    let (frame, method) = if hi <= lo || !rate.is_finite() || rate <= 0.0 {
        let at = if edge == Edge::Start { hi } else { lo };
        (at, CutMethod::LineEdge)
    } else {
        let (anchor, floor, ceiling, method) = if hi - lo >= after + before {
            let bounds = (lo + after, hi - before);
            (
                if edge == Edge::Start {
                    bounds.1
                } else {
                    bounds.0
                },
                bounds.0,
                bounds.1,
                CutMethod::Margin,
            )
        } else {
            let split = lo + (hi - lo) * after / (after + before);
            (split, lo, hi, CutMethod::Proportional)
        };
        let at = match edge {
            Edge::Start => levels.quietest((anchor - snap).max(floor) as i64, anchor as i64, true),
            Edge::End => levels.quietest(anchor as i64, (anchor + snap).min(ceiling) as i64, false),
        };
        (at.map_or(anchor, i128::from), method)
    };
    let frame = frame as i64;
    let level_db = levels.level_at(frame);
    Cut {
        frame,
        method,
        level_db,
        quiet: level_db.is_some_and(|db| db < levels.quiet_below_db),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn levels(db: Vec<f32>) -> Levels {
        Levels {
            window: 10,
            db,
            quiet_below_db: -40.0,
            floor_db: -46.0,
        }
    }

    #[test]
    fn unmeasurable_windows_report_nan_energy() {
        let rate = 1000;
        let mut meter = BandMeter::new(rate);
        let oversized = vec![0.5; window_frames(rate) + 1];
        for (samples, channels) in [
            (&oversized[..], 1),
            (&[0.5, f64::NAN][..], 1),
            (&[0.5][..], 2),
            (&[][..], 1),
        ] {
            let power = meter.measure(samples, channels);
            assert!(power.energy.is_nan() && power.low_energy.is_nan());
            assert!(power.mean_square.iter().all(|x| x.is_nan()));
        }
        assert_eq!(meter.measure(&[0.5, -0.5], 1).energy, 0.5);
        assert!(BandMeter::new(0).measure(&[0.5], 1).energy.is_nan());
    }

    #[test]
    fn margin_cut_snaps_outward_to_the_quietest_window() {
        let mut db = vec![-20.0; 40];
        db[21] = -60.0;
        let l = levels(db);
        let start = cut(Edge::Start, (0, 380), &l, 100.0);
        assert_eq!(start.method, CutMethod::Margin);
        assert_eq!(start.frame, 215);
        assert!(start.quiet);
        let end = cut(Edge::End, (20, 400), &l, 100.0);
        assert_eq!(end.method, CutMethod::Margin);
        assert!(end.frame >= 110 && end.frame <= 160);
    }

    #[test]
    fn short_and_empty_gaps() {
        let mut db = vec![-20.0; 40];
        db[4] = -50.0;
        db[11] = -70.0;
        let l = levels(db);
        let short = cut(Edge::Start, (30, 130), &l, 100.0);
        assert_eq!(short.method, CutMethod::Proportional);
        assert_eq!(short.frame, 45);
        let none = cut(Edge::End, (90, 90), &l, 100.0);
        assert_eq!(none.method, CutMethod::LineEdge);
        assert_eq!(none.frame, 90);
        assert!(!none.quiet);
    }

    #[test]
    fn streamed_levels_equal_one_pass() {
        let rate = 1000;
        let samples: Vec<f64> = (0..2 * 1234)
            .map(|i| ((i % 37) as f64 - 18.0) / 40.0)
            .collect();
        let mut whole = LevelMeter::new(rate, 2);
        whole.push(&samples);
        let mut parts = LevelMeter::new(rate, 2);
        for block in samples.chunks(2 * 7) {
            parts.push(block);
        }
        assert_eq!(whole.finish(), parts.finish());
    }

    #[test]
    fn sounding_cut_reports_stereo_energy_in_both_phases() {
        let rate = 48_000;
        let window = window_frames(rate);
        let frame = (window / 2) as i64;
        for polarity in [1.0, -1.0] {
            let mut samples = Vec::new();
            for i in 0..window {
                let phase = std::f64::consts::TAU * (i % 96) as f64 / 96.0;
                let sample = (phase.sin() * 0.17 * 32_768.0).round() / 32_768.0;
                samples.extend([sample, polarity * sample]);
            }
            samples.resize(20 * window, 0.0);
            let mut meter = LevelMeter::new(rate, 2);
            meter.push(&samples);
            let levels = meter.finish().unwrap();
            let edge = cut(Edge::Start, (frame, frame), &levels, f64::from(rate));
            let db = edge.level_db.unwrap();
            assert!((db + 18.40).abs() < 0.01, "polarity {polarity}: {db}");
            assert!(!edge.quiet);
        }
    }
}
