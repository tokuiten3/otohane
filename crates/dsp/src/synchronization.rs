use rustfft::{num_complex::Complex, Fft, FftPlanner};
use serde::{Deserialize, Serialize};

pub const DETECTOR_VERSION: &str = "otohane.gcc-phat.v2";

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyncProfile {
    pub window_frames: usize,
    pub search_lag_frames: usize,
    pub min_ac_rms: f64,
    pub min_correlation: f64,
    pub min_phat_peak_margin: f64,
    pub min_correlation_margin: f64,
}

impl SyncProfile {
    pub const CALIBRATED_48_KHZ: Self = Self {
        window_frames: 262_144,
        search_lag_frames: 33_471,
        min_ac_rms: 0.00016,
        min_correlation: 0.83,
        min_phat_peak_margin: 0.91,
        min_correlation_margin: 0.00015,
    };

    fn validate(self) -> Result<usize, &'static str> {
        let window = self.window_frames;
        let lag = self.search_lag_frames;
        if lag == 0
            || window.checked_sub(lag).is_none_or(|overlap| overlap < 2)
            || !self.min_ac_rms.is_finite()
            || self.min_ac_rms <= 0.0
            || [
                self.min_correlation,
                self.min_phat_peak_margin,
                self.min_correlation_margin,
            ]
            .iter()
            .any(|value| !(0.0 < *value && *value <= 1.0))
        {
            return Err("invalid synchronization profile");
        }
        window
            .checked_mul(2)
            .and_then(|size| size.checked_sub(1))
            .and_then(usize::checked_next_power_of_two)
            .ok_or("synchronization FFT length overflow")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Unmeasured {
    LowAcEnergy,
    WeakCorrelation,
    AmbiguousLag,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PeakEvidence {
    pub phat_peak: f64,
    pub other_phat_peak: f64,
    pub correlation: f64,
    pub other_correlation_magnitude: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AcRms {
    pub original: f64,
    pub processed: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LagCandidate {
    pub lag: i64,
    pub peaks: PeakEvidence,
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case", try_from = "RawChannelLag")]
pub enum ChannelLag {
    Measured {
        lag: i64,
        peaks: PeakEvidence,
    },
    PolarityInverted {
        lag: i64,
        peaks: PeakEvidence,
    },
    Unmeasured {
        reason: Unmeasured,
        ac_rms: AcRms,
        candidate: Option<LagCandidate>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
// Typed fields preserve serde_json arbitrary-precision numbers during deserialization.
struct RawChannelLag {
    status: String,
    lag: Option<i64>,
    peaks: Option<PeakEvidence>,
    reason: Option<Unmeasured>,
    ac_rms: Option<AcRms>,
    candidate: Option<LagCandidate>,
}
impl TryFrom<RawChannelLag> for ChannelLag {
    type Error = &'static str;
    fn try_from(raw: RawChannelLag) -> Result<Self, Self::Error> {
        let RawChannelLag {
            status,
            lag,
            peaks,
            reason,
            ac_rms,
            candidate,
        } = raw;
        match (status.as_str(), lag, peaks, reason, ac_rms, candidate) {
            ("measured", Some(lag), Some(peaks), None, None, None) => {
                Ok(Self::Measured { lag, peaks })
            }
            ("polarity_inverted", Some(lag), Some(peaks), None, None, None) => {
                Ok(Self::PolarityInverted { lag, peaks })
            }
            ("unmeasured", None, None, Some(reason), Some(ac_rms), candidate) => {
                Ok(Self::Unmeasured {
                    reason,
                    ac_rms,
                    candidate,
                })
            }
            _ => Err("invalid channel synchronization lag evidence"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LagWindow {
    pub start_frame: usize,
    pub end_frame: usize,
    pub left: ChannelLag,
    pub right: Option<ChannelLag>,
}

impl LagWindow {
    fn channels(&self) -> impl Iterator<Item = ChannelLag> {
        std::iter::once(self.left).chain(self.right)
    }

    pub fn zero_lags(&self) -> Option<(i64, Option<i64>)> {
        self.channels()
            .all(|ch| matches!(ch, ChannelLag::Measured { lag: 0, .. }))
            .then(|| (0, self.right.map(|_| 0)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncStatus {
    Synchronized,
    Misaligned,
    Unmeasured,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncPreprocessing {
    PeakNormalizeThenRemoveMean,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SyncReport<V = &'static str> {
    pub detector_version: V,
    pub frames: usize,
    pub profile: SyncProfile,
    pub preprocessing: SyncPreprocessing,
    pub windows: Vec<LagWindow>,
    pub status: SyncStatus,
}

impl SyncReport {
    pub fn proof_windows(&self) -> impl Iterator<Item = &LagWindow> {
        let proven = self.detector_version == DETECTOR_VERSION
            && self.status == SyncStatus::Synchronized
            && self.validated_status(self.channel_count()) == Ok(SyncStatus::Synchronized);
        let mut previous_end = 0;
        self.windows.iter().filter(move |window| {
            if !proven || window.start_frame < previous_end || window.zero_lags().is_none() {
                return false;
            }
            previous_end = window.end_frame;
            true
        })
    }
}

pub type StoredSyncReport = SyncReport<String>;

impl StoredSyncReport {
    pub fn from_report(report: &SyncReport) -> Self {
        report
            .clone()
            .with_version(report.detector_version.to_owned())
    }

    pub fn validate(
        &self,
        frames: usize,
        channels: usize,
        profile: SyncProfile,
    ) -> Result<(), &'static str> {
        if self.detector_version != DETECTOR_VERSION
            || self.frames != frames
            || self.profile != profile
            || self.preprocessing != SyncPreprocessing::PeakNormalizeThenRemoveMean
            || self.status != SyncStatus::Synchronized
            || !matches!(channels, 1 | 2)
        {
            return Err("cached synchronization evidence does not match the requested measurement");
        }
        if self.validated_status(channels)? != SyncStatus::Synchronized {
            return Err("cached synchronization evidence is not a synchronization proof");
        }
        Ok(())
    }

    pub fn into_report(self) -> Result<SyncReport, &'static str> {
        if self.detector_version != DETECTOR_VERSION {
            return Err("unsupported cached synchronization detector");
        }
        if self.validated_status(self.channel_count())? != self.status {
            return Err("stored synchronization status differs from its evidence");
        }
        Ok(self.with_version(DETECTOR_VERSION))
    }
}

impl<V> SyncReport<V> {
    fn channel_count(&self) -> usize {
        1 + usize::from(
            self.windows
                .first()
                .is_some_and(|first| first.right.is_some()),
        )
    }

    fn validated_status(&self, channels: usize) -> Result<SyncStatus, &'static str> {
        let invalid = "synchronization evidence has invalid windows";
        let mut windows = self.windows.iter();
        let mut each_third_proven = self.frames / self.profile.window_frames.max(1) >= 3;
        for starts in expected_window_regions(self.frames, self.profile)? {
            let mut proven = false;
            for start in starts {
                let window = windows.next().ok_or(invalid)?;
                if window.start_frame != start
                    || window.end_frame != start + self.profile.window_frames
                    || window.right.is_some() != (channels == 2)
                    || !window
                        .channels()
                        .all(|ch| valid_channel_evidence(ch, self.profile))
                {
                    return Err(invalid);
                }
                proven |= window.zero_lags().is_some();
            }
            each_third_proven &= proven;
        }
        if windows.next().is_some() {
            return Err(invalid);
        }
        Ok(synchronization_status(&self.windows, each_third_proven))
    }

    fn with_version<W>(self, detector_version: W) -> SyncReport<W> {
        let Self {
            frames,
            profile,
            preprocessing,
            windows,
            status,
            ..
        } = self;
        SyncReport {
            detector_version,
            frames,
            profile,
            preprocessing,
            windows,
            status,
        }
    }
}

#[derive(Debug)]
pub enum SyncReadError<E> {
    Invalid(&'static str),
    Read(E),
}

pub fn measure(
    original: &[f64],
    processed: &[f64],
    channels: usize,
    profile: SyncProfile,
) -> Result<SyncReport, &'static str> {
    if !matches!(channels, 1 | 2)
        || original.len() != processed.len()
        || !original.len().is_multiple_of(channels)
        || original
            .iter()
            .chain(processed)
            .any(|sample| !sample.is_finite())
    {
        return Err("invalid synchronization PCM geometry");
    }
    measure_windows(
        original.len() / channels,
        channels,
        profile,
        |start, a, b| {
            let begin = start * channels;
            a.copy_from_slice(&original[begin..begin + a.len()]);
            b.copy_from_slice(&processed[begin..begin + b.len()]);
            Ok::<(), &'static str>(())
        },
    )
    .map_err(|error| match error {
        SyncReadError::Invalid(error) | SyncReadError::Read(error) => error,
    })
}

pub fn measure_windows<E>(
    frames: usize,
    channels: usize,
    profile: SyncProfile,
    mut fill: impl FnMut(usize, &mut [f64], &mut [f64]) -> Result<(), E>,
) -> Result<SyncReport, SyncReadError<E>> {
    let fft_len = profile.validate().map_err(SyncReadError::Invalid)?;
    if !matches!(channels, 1 | 2) {
        return Err(SyncReadError::Invalid(
            "invalid synchronization channel count",
        ));
    }
    let width = profile.window_frames;
    let mut report = SyncReport {
        detector_version: DETECTOR_VERSION,
        frames,
        profile,
        preprocessing: SyncPreprocessing::PeakNormalizeThenRemoveMean,
        windows: Vec::new(),
        status: SyncStatus::Unmeasured,
    };
    if frames / width < 3 {
        return Ok(report);
    }

    let mut planner = FftPlanner::new();
    let forward = planner.plan_fft_forward(fft_len);
    let inverse = planner.plan_fft_inverse(fft_len);
    let samples = width
        .checked_mul(channels)
        .ok_or(SyncReadError::Invalid("window size overflow"))?;
    let mut original = vec![0.0; samples];
    let mut processed = vec![0.0; samples];
    let mut each_third_proven = true;
    for starts in expected_window_regions(frames, profile).map_err(SyncReadError::Invalid)? {
        let mut region_proven = false;
        for start in starts {
            original.fill(f64::NAN);
            processed.fill(f64::NAN);
            fill(start, &mut original, &mut processed).map_err(SyncReadError::Read)?;
            if original
                .iter()
                .chain(&processed)
                .any(|sample| !sample.is_finite())
            {
                return Err(SyncReadError::Invalid("nonfinite synchronization window"));
            }
            let end = start + width;
            let channels_at = |channel| {
                let samples = |pcm: &[f64]| {
                    pcm.iter()
                        .skip(channel)
                        .step_by(channels)
                        .copied()
                        .collect::<Vec<_>>()
                };
                measure_channel(
                    &samples(&original),
                    &samples(&processed),
                    &*forward,
                    &*inverse,
                    profile,
                )
            };
            let window = LagWindow {
                start_frame: start,
                end_frame: end,
                left: channels_at(0),
                right: (channels == 2).then(|| channels_at(1)),
            };
            region_proven |= window.zero_lags().is_some();
            report.windows.push(window);
        }
        each_third_proven &= region_proven;
    }
    report.status = synchronization_status(&report.windows, each_third_proven);
    Ok(report)
}

fn expected_window_regions(
    frames: usize,
    profile: SyncProfile,
) -> Result<impl Iterator<Item = impl Iterator<Item = usize>>, &'static str> {
    profile.validate()?;
    let width = profile.window_frames;
    let third = frames / 3;
    let boundaries = [0, third, frames - third, frames];
    let regions = (0..3)
        .take(if third >= width { 3 } else { 0 })
        .map(move |index| {
            let first = boundaries[index];
            let anchored_at_end = boundaries[index + 1] - width;
            let mut regular = (first..anchored_at_end)
                .step_by(width)
                .chain([anchored_at_end])
                .peekable();
            let mut midpoint = (index == 1).then(|| (frames - width) / 2);
            std::iter::from_fn(move || {
                if let Some(center) = midpoint {
                    if regular.peek().is_none_or(|&start| center <= start) {
                        midpoint = None;
                        if regular.peek() == Some(&center) {
                            regular.next();
                        }
                        return Some(center);
                    }
                }
                regular.next()
            })
        });
    Ok(regions)
}

fn synchronization_status(windows: &[LagWindow], each_third_proven: bool) -> SyncStatus {
    let mut proven = each_third_proven;
    for ch in windows.iter().flat_map(LagWindow::channels) {
        match ch {
            ChannelLag::PolarityInverted { .. } => return SyncStatus::Misaligned,
            ChannelLag::Measured { lag, .. } if lag != 0 => return SyncStatus::Misaligned,
            ChannelLag::Unmeasured {
                candidate: Some(c), ..
            } if c.lag != 0 || c.peaks.correlation <= 0.0 => proven = false,
            _ => {}
        }
    }
    if proven {
        SyncStatus::Synchronized
    } else {
        SyncStatus::Unmeasured
    }
}

fn valid_channel_evidence(value: ChannelLag, profile: SyncProfile) -> bool {
    let (lag, peaks) = match value {
        ChannelLag::Measured { lag, peaks } | ChannelLag::PolarityInverted { lag, peaks } => {
            (lag, peaks)
        }
        ChannelLag::Unmeasured {
            reason,
            ac_rms,
            candidate,
        } => {
            if ![ac_rms.original, ac_rms.processed]
                .into_iter()
                .all(|v| v.is_finite() && v >= 0.0)
            {
                return false;
            }
            let Some(candidate) = candidate else {
                return reason == Unmeasured::LowAcEnergy && ac_rms.low(profile);
            };
            if ac_rms.low(profile) || reason == Unmeasured::LowAcEnergy {
                return false;
            }
            (candidate.lag, candidate.peaks)
        }
    };
    let unit = 0.0..=1.0;
    let valid = profile.search_lag_frames <= i64::MAX as usize
        && lag.unsigned_abs() <= profile.search_lag_frames as u64
        && [
            peaks.phat_peak,
            peaks.other_phat_peak,
            peaks.other_correlation_magnitude,
            peaks.correlation.abs(),
        ]
        .into_iter()
        .all(|p| unit.contains(&p));
    valid
        && match (value, peaks.uncertain(profile)) {
            (ChannelLag::Measured { .. }, None) => peaks.correlation > 0.0,
            (ChannelLag::PolarityInverted { .. }, None) => peaks.correlation < 0.0,
            (ChannelLag::Unmeasured { reason, .. }, Some(expected)) => reason == expected,
            _ => false,
        }
}

impl AcRms {
    fn low(self, profile: SyncProfile) -> bool {
        self.original < profile.min_ac_rms || self.processed < profile.min_ac_rms
    }
}

impl PeakEvidence {
    fn uncertain(self, profile: SyncProfile) -> Option<Unmeasured> {
        let similarity = self.correlation.abs();
        if similarity < profile.min_correlation {
            Some(Unmeasured::WeakCorrelation)
        } else if self.phat_peak - self.other_phat_peak < profile.min_phat_peak_margin
            || similarity - self.other_correlation_magnitude < profile.min_correlation_margin
        {
            Some(Unmeasured::AmbiguousLag)
        } else {
            None
        }
    }
}

fn center(samples: &[f64]) -> (Vec<f64>, f64) {
    let peak = samples
        .iter()
        .fold(0.0_f64, |peak, sample| peak.max(sample.abs()));
    if peak == 0.0 {
        return (Vec::new(), 0.0);
    }
    let mut centered: Vec<_> = samples.iter().map(|sample| sample / peak).collect();
    let mean = centered.iter().sum::<f64>() / samples.len() as f64;
    centered.iter_mut().for_each(|sample| *sample -= mean);
    let rms =
        (centered.iter().map(|sample| sample * sample).sum::<f64>() / samples.len() as f64).sqrt();
    (centered, rms.min(1.0) * peak)
}

fn energy_prefix(samples: &[f64]) -> Vec<f64> {
    let mut sum = Vec::with_capacity(samples.len() + 1);
    sum.push(0.0);
    for &sample in samples {
        sum.push(sum.last().copied().unwrap_or_default() + sample * sample);
    }
    sum
}

fn measure_channel(
    original: &[f64],
    processed: &[f64],
    forward: &dyn Fft<f64>,
    inverse: &dyn Fft<f64>,
    profile: SyncProfile,
) -> ChannelLag {
    let (original, original_rms) = center(original);
    let (processed, processed_rms) = center(processed);
    let ac_rms = AcRms {
        original: original_rms,
        processed: processed_rms,
    };
    if ac_rms.low(profile) {
        return ChannelLag::Unmeasured {
            reason: Unmeasured::LowAcEnergy,
            ac_rms,
            candidate: None,
        };
    }
    let n = forward.len();
    let spectrum = |samples: &[f64]| {
        let mut values = vec![Complex::default(); n];
        for (cell, &sample) in values.iter_mut().zip(samples) {
            cell.re = sample;
        }
        forward.process(&mut values);
        values
    };
    let mut raw = spectrum(&original);
    for (reference, signal) in raw.iter_mut().zip(spectrum(&processed)) {
        *reference = reference.conj() * signal;
    }
    let mut phat: Vec<_> = raw
        .iter()
        .map(|&bin| {
            let magnitude = bin.norm();
            if magnitude > 0.0 {
                bin / magnitude
            } else {
                Complex::default()
            }
        })
        .collect();
    inverse.process(&mut phat);
    inverse.process(&mut raw);

    let x_energy = energy_prefix(&original);
    let y_energy = energy_prefix(&processed);
    let n_signal = original.len();
    let half = profile.search_lag_frames as i64;
    let scores: Vec<_> = (-half..=half)
        .map(|lag| {
            let offset = lag.unsigned_abs() as usize;
            let (index, x, y) = if lag < 0 {
                (n - offset, offset, 0)
            } else {
                (offset, 0, offset)
            };
            let count = n_signal - offset;
            let denominator =
                ((x_energy[x + count] - x_energy[x]) * (y_energy[y + count] - y_energy[y])).sqrt();
            let similarity = if denominator > 0.0 {
                (raw[index].re / n as f64 / denominator).clamp(-1.0, 1.0)
            } else {
                0.0
            };
            (lag, phat[index].re.abs() / n as f64, similarity)
        })
        .collect();
    let (winner, &(lag, peak, correlation)) = scores
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.1.total_cmp(&b.1))
        .expect("nonempty lag interval");
    let mut others = PeakEvidence {
        phat_peak: peak,
        other_phat_peak: 0.0,
        correlation,
        other_correlation_magnitude: 0.0,
    };
    for (index, &(_, alternate_peak, alternate_correlation)) in scores.iter().enumerate() {
        if index != winner {
            others.other_phat_peak = others.other_phat_peak.max(alternate_peak);
            others.other_correlation_magnitude = others
                .other_correlation_magnitude
                .max(alternate_correlation.abs());
        }
    }
    if let Some(reason) = others.uncertain(profile) {
        ChannelLag::Unmeasured {
            reason,
            ac_rms,
            candidate: Some(LagCandidate { lag, peaks: others }),
        }
    } else if correlation < 0.0 {
        ChannelLag::PolarityInverted { lag, peaks: others }
    } else {
        ChannelLag::Measured { lag, peaks: others }
    }
}
