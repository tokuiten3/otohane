use crate::audio::{AudioReader, StableSource, VerifiedFileStamp};
use crate::observation_cache::{CacheSource, ObservationCache};
use crate::snapshot::VerifiedAudioRegistry;
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

pub const ENVELOPE_SCHEMA: u32 = 1;
pub const ENVELOPE_METHOD_VERSION: u32 = 1;
pub(crate) const MAX_ENVELOPE_WINDOWS: u64 = 100_000_000;

static ENVELOPE_MEASUREMENTS: AtomicU64 = AtomicU64::new(0);
static ENVELOPE_CACHE_HITS: AtomicU64 = AtomicU64::new(0);
static ENVELOPE_CACHE_MISSES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EnvelopeRole {
    Edit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EnvelopeGeometry {
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: u64,
    pub window_frames: u32,
}

impl EnvelopeGeometry {
    pub fn window_count(self) -> Option<u64> {
        if self.window_frames == 0 || self.channels == 0 {
            return None;
        }
        Some(self.frames.div_ceil(u64::from(self.window_frames)))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EnvelopeKey {
    pub source_sha256: ContentHash,
    pub audio_role: EnvelopeRole,
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: u64,
    pub window_frames: u32,
    pub method_sha256: ContentHash,
}

impl EnvelopeKey {
    pub(crate) fn geometry(self) -> EnvelopeGeometry {
        EnvelopeGeometry {
            sample_rate: self.sample_rate,
            channels: self.channels,
            frames: self.frames,
            window_frames: self.window_frames,
        }
    }

    pub fn window_count(self) -> Option<u64> {
        self.geometry().window_count()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WindowLevels {
    pub mean_square: [f64; 2],
    /// Linear RMS per channel, using the historical `sqrt(mean).min(peak)`
    /// operation order.  Mono mirrors the left channel into the right slot.
    pub rms: [f64; 2],
}

impl WindowLevels {
    pub fn validate(self) -> bool {
        self.mean_square
            .iter()
            .chain(self.rms.iter())
            .all(|value| value.is_finite() && *value >= 0.0)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct EnvelopeLevels {
    key: EnvelopeKey,
    windows: Arc<Vec<WindowLevels>>,
}

impl EnvelopeLevels {
    pub fn key(&self) -> &EnvelopeKey {
        &self.key
    }

    pub fn windows(&self) -> &[WindowLevels] {
        self.windows.as_slice()
    }

    pub fn validate(&self) -> bool {
        self.key.audio_role == EnvelopeRole::Edit
            && self.key.method_sha256 == method_identity()
            && self.key.window_count() == Some(self.windows.len() as u64)
            && self.windows.iter().copied().all(WindowLevels::validate)
    }

    pub fn max_channel_dbfs(&self) -> Vec<f32> {
        self.windows
            .iter()
            .map(|window| {
                let power = window.mean_square[0].max(window.mean_square[1]);
                (10.0 * power.max(1e-20).log10()) as f32
            })
            .collect()
    }

    pub fn channel_rms(&self, channel: usize) -> std::io::Result<Vec<f32>> {
        if channel >= self.key.channels as usize {
            return Err(crate::invalid("envelope channel is out of range"));
        }
        Ok(self
            .windows
            .iter()
            .map(|window| window.rms[channel] as f32)
            .collect())
    }

    pub(crate) fn from_parts(key: EnvelopeKey, windows: Vec<WindowLevels>) -> Self {
        Self {
            key,
            windows: Arc::new(windows),
        }
    }
}

pub fn method_identity() -> ContentHash {
    let mut hash = Sha256::new();
    hash.update(b"otohane.pcm-channel-envelope.v1\0");
    hash.update(ENVELOPE_METHOD_VERSION.to_le_bytes());
    hash.update(b"rust-riff normalized f64 PCM\0");
    hash.update(b"fixed windows from frame zero; partial-final retained\0");
    hash.update(b"mono mirrors left; mean=sum(sample*sample)/frames; rms=sqrt(mean).min(peak)\0");
    let digest: [u8; 32] = hash.finalize().into();
    ContentHash::from(digest)
}

pub fn measure(reader: &mut AudioReader, key: EnvelopeKey) -> std::io::Result<EnvelopeLevels> {
    let info = reader.info();
    if key.audio_role != EnvelopeRole::Edit
        || key.method_sha256 != method_identity()
        || key.sample_rate != info.sample_rate
        || key.channels != info.channels
        || key.frames != info.frames
        || !matches!(key.channels, 1 | 2)
    {
        return Err(crate::invalid(
            "audio geometry or method differs from the envelope observation key",
        ));
    }
    let window_frames = usize::try_from(key.window_frames).map_err(crate::invalid)?;
    let channels = key.channels as usize;
    let expected = key
        .window_count()
        .and_then(|count| usize::try_from(count).ok())
        .ok_or_else(|| crate::invalid("invalid envelope window geometry"))?;
    if expected > MAX_ENVELOPE_WINDOWS as usize {
        return Err(crate::invalid("envelope window count is too large"));
    }
    let window_samples = window_frames
        .checked_mul(channels)
        .ok_or_else(|| crate::invalid("envelope window size overflow"))?;
    let mut windows = Vec::new();
    windows
        .try_reserve_exact(expected)
        .map_err(std::io::Error::other)?;
    let mut samples = vec![0.0; window_samples];
    let mut filled = 0usize;
    let mut seen = 0u64;
    while seen < key.frames {
        let remaining_samples = (key.frames - seen)
            .checked_mul(u64::from(key.channels))
            .and_then(|count| usize::try_from(count).ok())
            .ok_or_else(|| crate::invalid("envelope frame count overflow"))?;
        let capacity = window_samples - filled;
        let requested = capacity.min(remaining_samples) / channels;
        if requested == 0 {
            return Err(crate::invalid("envelope window arithmetic overflow"));
        }
        let begin = filled * channels;
        let end = begin + requested * channels;
        let count = reader.read_frames(&mut samples[begin..end])?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "decoder ended before declared frame count",
            ));
        }
        if count > requested {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "decoder returned more frames than requested",
            ));
        }
        if samples[begin..begin + count * channels]
            .iter()
            .any(|sample| !sample.is_finite())
        {
            return Err(crate::invalid("non-finite source PCM sample"));
        }
        filled += count;
        seen += u64::try_from(count).map_err(crate::invalid)?;
        if filled == window_frames {
            windows.push(measure_window(&samples[..window_samples], channels)?);
            filled = 0;
        }
    }
    if filled != 0 {
        windows.push(measure_window(&samples[..filled * channels], channels)?);
    }
    if windows.len() != expected {
        return Err(crate::invalid("envelope window count changed during read"));
    }
    let mut extra = [0.0; 2];
    if reader.read_frames(&mut extra[..channels])? != 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "decoder produced more frames than declared",
        ));
    }
    let levels = EnvelopeLevels::from_parts(key, windows);
    if !levels.validate() {
        return Err(crate::invalid("invalid envelope observation"));
    }
    ENVELOPE_MEASUREMENTS.fetch_add(1, Ordering::Relaxed);
    Ok(levels)
}

fn measure_window(samples: &[f64], channels: usize) -> std::io::Result<WindowLevels> {
    let mut energy = [0.0_f64; 2];
    let mut peak = [0.0_f64; 2];
    for frame in samples.chunks_exact(channels) {
        for (channel, sample) in frame.iter().enumerate() {
            energy[channel] += sample * sample;
            peak[channel] = peak[channel].max(sample.abs());
        }
    }
    if channels == 1 {
        energy[1] = energy[0];
        peak[1] = peak[0];
    }
    let frames = (samples.len() / channels) as f64;
    let mean_square = [energy[0] / frames, energy[1] / frames];
    let rms = [
        mean_square[0].sqrt().min(peak[0]),
        mean_square[1].sqrt().min(peak[1]),
    ];
    let level = WindowLevels { mean_square, rms };
    if !level.validate() {
        return Err(crate::invalid("non-finite envelope observation"));
    }
    Ok(level)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EnvelopeObservationStats {
    pub measurements: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

pub fn stats() -> EnvelopeObservationStats {
    EnvelopeObservationStats {
        measurements: ENVELOPE_MEASUREMENTS.load(Ordering::Relaxed),
        cache_hits: ENVELOPE_CACHE_HITS.load(Ordering::Relaxed),
        cache_misses: ENVELOPE_CACHE_MISSES.load(Ordering::Relaxed),
    }
}

pub fn reset_stats() {
    ENVELOPE_MEASUREMENTS.store(0, Ordering::Relaxed);
    ENVELOPE_CACHE_HITS.store(0, Ordering::Relaxed);
    ENVELOPE_CACHE_MISSES.store(0, Ordering::Relaxed);
}

pub(crate) fn record_hit() {
    ENVELOPE_CACHE_HITS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_miss() {
    ENVELOPE_CACHE_MISSES.fetch_add(1, Ordering::Relaxed);
}

pub fn read_verified_levels(
    path: &std::path::Path,
    expected_sha256: ContentHash,
    cache: &ObservationCache,
) -> std::io::Result<Arc<EnvelopeLevels>> {
    let window = |rate| {
        u32::try_from(otohane_dsp::excerpt::window_frames(rate))
            .map_err(|_| crate::invalid("envelope window is too large"))
    };
    read_verified_levels_with_window(path, expected_sha256, cache, window)
}

pub fn read_verified_levels_with_window(
    path: &std::path::Path,
    expected_sha256: ContentHash,
    cache: &ObservationCache,
    window_frames: impl FnOnce(u32) -> std::io::Result<u32>,
) -> std::io::Result<Arc<EnvelopeLevels>> {
    read_levels(path, expected_sha256, cache, window_frames, None)
}

pub fn read_verified_levels_with_registry(
    path: &std::path::Path,
    expected_sha256: ContentHash,
    cache: &ObservationCache,
    window_frames: impl FnOnce(u32) -> std::io::Result<u32>,
    registry: &VerifiedAudioRegistry,
) -> std::io::Result<Arc<EnvelopeLevels>> {
    let entry = registry.verify(path, expected_sha256)?;
    read_levels(
        path,
        expected_sha256,
        cache,
        window_frames,
        Some(&entry.stamp),
    )
}

fn read_levels(
    path: &std::path::Path,
    expected_sha256: ContentHash,
    cache: &ObservationCache,
    window_frames: impl FnOnce(u32) -> std::io::Result<u32>,
    stamp: Option<&VerifiedFileStamp>,
) -> std::io::Result<Arc<EnvelopeLevels>> {
    let mut input = StableSource::open(path)?;
    if let Some(stamp) = stamp {
        if !stamp.matches_file(input.file())? {
            return Err(crate::invalid("verified source changed before observation"));
        }
    }
    let mut reader = AudioReader::open_file(input.file().try_clone()?)?;
    let info = reader.info();
    if !matches!(info.channels, 1 | 2) {
        return Err(crate::invalid(
            "envelope observation requires 1ch/2ch audio",
        ));
    }
    let key = EnvelopeKey {
        source_sha256: expected_sha256,
        audio_role: EnvelopeRole::Edit,
        sample_rate: info.sample_rate,
        channels: info.channels,
        frames: info.frames,
        window_frames: window_frames(info.sample_rate)?,
        method_sha256: method_identity(),
    };
    if key.window_count().is_none() {
        return Err(crate::invalid("invalid envelope window geometry"));
    }
    let mut verify_input = || match stamp {
        Some(stamp) => {
            stamp.verify_current()?;
            input.verify()
        }
        None => input.verify_sha256(expected_sha256),
    };
    let (levels, source) = cache.load_or_measure_envelope(key, || {
        let levels = measure(&mut reader, key)?;
        verify_input()?;
        Ok(levels)
    })?;
    if source == CacheSource::Measured {
        cache.store_envelope_nonfatal(&levels);
    } else {
        verify_input()?;
    }
    Ok(levels)
}

pub fn hex32(bytes: &[u8; 32]) -> String {
    ContentHash::from(*bytes).to_hex()
}
