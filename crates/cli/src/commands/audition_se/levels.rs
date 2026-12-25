use std::io;

use otohane_io::audio::AudioReader;
use serde::Serialize;

use crate::commands::{invalid, wav::read_exact_frames};

const WINDOW_MS: usize = 100;
const ACTIVE_ABOVE_DBFS: f64 = -65.0;
const QUIET_BELOW_ASSET_DB: f64 = 25.0;

#[derive(Default)]
pub(super) struct Signal {
    peak: f64,
    power: f64,
    samples: usize,
}

impl Signal {
    pub(super) fn measure(samples: &[f64]) -> io::Result<Self> {
        let mut signal = Self::default();
        for &sample in samples {
            signal.push(sample);
        }
        if !signal.power.is_finite() {
            return Err(invalid("SE 試聴音声のレベルが有限範囲を超えています"));
        }
        Ok(signal)
    }

    pub(super) fn push(&mut self, sample: f64) {
        self.peak = self.peak.max(sample.abs());
        self.power += sample * sample;
        self.samples += 1;
    }

    pub(super) fn peak_dbfs(&self) -> Option<f64> {
        (self.peak > 0.0).then(|| 20.0 * self.peak.log10())
    }

    pub(super) fn rms_dbfs(&self) -> Option<f64> {
        rms_dbfs(self.power, self.samples)
    }
}

fn rms_dbfs(power: f64, samples: usize) -> Option<f64> {
    (power > 0.0).then(|| 10.0 * (power / samples as f64).log10())
}

fn window_frames(rate: u32) -> usize {
    (rate as usize / (1_000 / WINDOW_MS)).max(1)
}

#[derive(Default)]
struct Activity {
    peak_dbfs: Option<f64>,
    power: f64,
    active_power: f64,
    active_samples: usize,
}

impl Activity {
    fn add_window(&mut self, samples: &[f64]) -> io::Result<Option<f64>> {
        // Square interleaved samples before averaging so channel polarity cannot cancel.
        let signal = Signal::measure(samples)?;
        let peak = signal.peak_dbfs();
        if peak > self.peak_dbfs {
            self.peak_dbfs = peak;
        }
        self.power += signal.power;
        let level = signal.rms_dbfs().filter(|&db| db > ACTIVE_ABOVE_DBFS);
        if level.is_some() {
            self.active_power += signal.power;
            self.active_samples += signal.samples;
        }
        Ok(level)
    }

    fn active_rms_dbfs(&self) -> Option<f64> {
        rms_dbfs(self.active_power, self.active_samples)
    }
}

pub(super) struct AssetLevels {
    activity: Activity,
    peak_window_rms_dbfs: Option<f64>,
    active_range_s: Option<[f64; 2]>,
}

impl AssetLevels {
    pub(super) fn measure(reader: &mut AudioReader) -> io::Result<Self> {
        let info = reader.info();
        let rate = f64::from(info.sample_rate);
        let window_frames = window_frames(info.sample_rate) as u64;
        let channels = info.channels as usize;
        let mut samples = vec![0.0; window_frames as usize * channels];
        let mut activity = Activity::default();
        let mut windows = Vec::new();
        let mut strongest = None;
        let mut start = 0;
        while start < info.frames {
            let frames = window_frames.min(info.frames - start);
            let samples = &mut samples[..frames as usize * channels];
            read_exact_frames(reader, samples)?;
            let level = activity.add_window(samples)?;
            if level.is_some() && level > strongest.map(|(_, db)| db) {
                strongest = level.map(|db| (windows.len(), db));
            }
            windows.push(level);
            start += frames;
        }
        let active_range_s = strongest.map(|(at, strongest_db)| {
            let active = |level: &&Option<f64>| {
                level.is_some_and(|db| db > strongest_db - QUIET_BELOW_ASSET_DB)
            };
            let start = at - windows[..at].iter().rev().take_while(active).count();
            let end = at + windows[at..].iter().take_while(active).count();
            [
                (start as u64 * window_frames) as f64 / rate,
                (end as u64 * window_frames).min(info.frames) as f64 / rate,
            ]
        });
        Ok(Self {
            activity,
            peak_window_rms_dbfs: strongest.map(|(_, db)| db),
            active_range_s,
        })
    }

    pub(super) fn inspect_slice(
        &self,
        samples: &[f64],
        rate: u32,
        channels: u32,
        label: &str,
        pattern_number: Option<usize>,
        layer_number: Option<usize>,
    ) -> io::Result<Option<SliceWarning>> {
        let mut slice = Activity::default();
        for window in samples.chunks(window_frames(rate) * channels as usize) {
            slice.add_window(window)?;
        }
        let rms = slice.active_rms_dbfs();
        let quiet = rms.is_none_or(|db| {
            self.peak_window_rms_dbfs
                .is_some_and(|peak| db <= peak - QUIET_BELOW_ASSET_DB)
        });
        Ok(quiet.then(|| SliceWarning {
            kind: "se_slice_mostly_silent",
            label: label.to_owned(),
            pattern_number,
            layer_number,
            slice_rms_dbfs: rms_dbfs(slice.power, samples.len()),
            slice_active_rms_dbfs: rms,
            slice_peak_dbfs: slice.peak_dbfs,
            asset_peak_dbfs: self.activity.peak_dbfs,
            asset_active_rms_dbfs: self.activity.active_rms_dbfs(),
            asset_peak_window_rms_dbfs: self.peak_window_rms_dbfs,
            recommended_active_range_s: self.active_range_s,
        }))
    }
}

#[derive(Serialize)]
pub(super) struct SliceWarning {
    kind: &'static str,
    label: String,
    pattern_number: Option<usize>,
    layer_number: Option<usize>,
    slice_rms_dbfs: Option<f64>,
    slice_active_rms_dbfs: Option<f64>,
    slice_peak_dbfs: Option<f64>,
    asset_peak_dbfs: Option<f64>,
    asset_active_rms_dbfs: Option<f64>,
    asset_peak_window_rms_dbfs: Option<f64>,
    recommended_active_range_s: Option<[f64; 2]>,
}
