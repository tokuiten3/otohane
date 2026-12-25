use crate::audio::{with_verified_audio, AudioInfo};
use otohane_persistence::{Error as PersistenceError, FileDigest};
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use std::{
    io,
    path::{Path, PathBuf},
};

pub const SE_RATE_SPEC_ID: &str = "otohane.se-rate.v1";
pub use otohane_dsp::resample::SE_STOPBAND_DB as STOPBAND_DB;
pub const OUTPUT_SUBTYPE: &str = "PCM_24";

#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct SeRateError(pub String);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateConvertedMedia {
    pub path: PathBuf,
    pub content_sha256: String,
    pub frame_count: i64,
    pub sample_rate: i64,
    pub channels: i64,
    pub origin_path: String,
    pub origin_content_sha256: String,
    pub origin_sample_rate: i64,
    pub origin_frame_count: i64,
    pub clipped_samples: i64,
    pub record_path: PathBuf,
}

pub fn sha256_hex<'a>(value: &'a str, name: &str) -> Result<&'a str, SeRateError> {
    if value.len() != 64
        || !value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(SeRateError(format!(
            "{name} must be 64 lowercase hexadecimal characters"
        )));
    }
    Ok(value)
}
pub fn positive_rate_bigint(value: &i64, name: &str) -> Result<i64, SeRateError> {
    if *value <= 0 {
        return Err(SeRateError(format!(
            "{name} must be a positive integer sample rate"
        )));
    }
    Ok(*value)
}

pub fn pcm24_int32(values: &[f64]) -> Result<(Vec<i32>, usize), SeRateError> {
    let mut clipped = 0;
    let mut result = Vec::with_capacity(values.len());
    for &v in values {
        if !v.is_finite() {
            return Err(SeRateError("audio contains non-finite samples".into()));
        }
        let s = (v * 8_388_608.0).round_ties_even();
        if s < -8_388_608.0 || s > 8_388_607.0 {
            clipped += 1;
        }
        let sample = s.clamp(-8_388_608.0, 8_388_607.0) as i32;
        result.push(sample.wrapping_shl(8));
    }
    Ok((result, clipped))
}

pub fn resample_poly(
    input: &[f64],
    up: usize,
    down: usize,
    taps: &[f64],
) -> Result<Vec<f64>, SeRateError> {
    otohane_dsp::resample::resample_poly(input, up, down, taps).map_err(|e| SeRateError(e.into()))
}

fn converted_frames(
    frames: usize,
    source_rate: u32,
    target_rate: i32,
) -> Result<usize, SeRateError> {
    let source_rate = source_rate as usize;
    frames
        .checked_mul(target_rate as usize)
        .and_then(|n| n.checked_add(source_rate - 1))
        .map(|n| n / source_rate)
        .ok_or_else(|| SeRateError("resampled length overflow".into()))
}

fn convert_pcm_to_wav(
    pcm: &[f64],
    info: AudioInfo,
    source: &Path,
    staging: &Path,
    filter: &FilterDesign,
    target_rate: i32,
) -> Result<(i64, i64), SeRateError> {
    let channels = info.channels as usize;
    let out_frames = converted_frames(pcm.len() / channels, info.sample_rate, target_rate)?;
    let size = out_frames
        .checked_mul(channels)
        .ok_or_else(|| SeRateError("resampled length overflow".into()))?;
    let written_frames = i64::try_from(out_frames).map_err(|e| SeRateError(e.to_string()))?;
    let mut output = Vec::new();
    output
        .try_reserve_exact(size)
        .map_err(|e| SeRateError(e.to_string()))?;
    output.resize(size, 0i32);
    let mut clipped = 0usize;
    for channel in 0..channels {
        let input: Vec<_> = pcm
            .iter()
            .skip(channel)
            .step_by(channels)
            .copied()
            .collect();
        let converted = resample_poly(&input, filter.up, filter.down, &filter.taps)?;
        if converted.len() != out_frames {
            return Err(SeRateError(format!(
                "resampled length {} differs from {}: {}",
                converted.len(),
                out_frames,
                source.display()
            )));
        }
        let (samples, over) = pcm24_int32(&converted)?;
        clipped += over;
        for (frame, sample) in samples.into_iter().enumerate() {
            output[frame * channels + channel] = sample;
        }
    }
    otohane_audio::media::wave::write_pcm24(staging, &output, target_rate, channels as i32)
        .map_err(|e| SeRateError(e.to_string()))?;
    Ok((
        i64::try_from(clipped).map_err(|e| SeRateError(e.to_string()))?,
        written_frames,
    ))
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateRecord {
    spec_id: String,
    key: String,
    key_fields: RateKey,
    filter_sha256: String,
    numtaps: usize,
    beta: f64,
    up: usize,
    down: usize,
    origin: Origin,
    output: Output,
    clipped_samples: i64,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateKey {
    spec_id: String,
    stopband_db: f64,
    passband_hz: f64,
    stopband_edge_hz: f64,
    output: String,
    origin_stem: String,
    origin_sha256: String,
    origin_rate: u32,
    target_rate: i32,
    filter_sha256: String,
    runtime: Runtime,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    implementation: String,
    crate_version: String,
    product_code: String,
    reader_version: String,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    path: String,
    content_sha256: String,
    sample_rate: i64,
    frame_count: i64,
    channels: u32,
    subtype: String,
}
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Output {
    name: String,
    content_sha256: String,
    size: u64,
    sample_rate: i64,
    frame_count: i64,
    channels: i64,
    subtype: String,
}
impl RateRecord {
    fn matches_conversion(
        &self,
        key: &str,
        fields: &RateKey,
        filter: &FilterDesign,
        info: AudioInfo,
        output_name: &str,
    ) -> bool {
        let frames = usize::try_from(info.frames)
            .ok()
            .and_then(|frames| converted_frames(frames, info.sample_rate, fields.target_rate).ok())
            .and_then(|frames| i64::try_from(frames).ok());
        self.key == key
            && self.key_fields == *fields
            && self.spec_id == fields.spec_id
            && self.filter_sha256 == fields.filter_sha256
            && (self.numtaps, self.beta, self.up, self.down)
                == (filter.taps.len(), filter.beta, filter.up, filter.down)
            && self.origin.content_sha256 == fields.origin_sha256
            && self.origin.sample_rate == i64::from(info.sample_rate)
            && u64::try_from(self.origin.frame_count).ok() == Some(info.frames)
            && self.origin.channels == info.channels
            && self.origin.subtype == source_subtype(info)
            && self.output.name == output_name
            && self.output.sample_rate == i64::from(fields.target_rate)
            && self.output.channels == i64::from(info.channels)
            && Some(self.output.frame_count) == frames
            && self.output.subtype == OUTPUT_SUBTYPE
            && (0..=self.output.frame_count.saturating_mul(self.output.channels))
                .contains(&self.clipped_samples)
    }

    fn same_conversion(&self, other: &Self) -> bool {
        self.key == other.key
            && self.key_fields == other.key_fields
            && self.spec_id == other.spec_id
            && self.filter_sha256 == other.filter_sha256
            && (self.numtaps, self.beta, self.up, self.down)
                == (other.numtaps, other.beta, other.up, other.down)
            && self.origin.content_sha256 == other.origin.content_sha256
            && self.origin.sample_rate == other.origin.sample_rate
            && self.origin.frame_count == other.origin.frame_count
            && self.origin.channels == other.origin.channels
            && self.origin.subtype == other.origin.subtype
            && self.output == other.output
            && self.clipped_samples == other.clipped_samples
    }

    fn verify_readback(&self, media: &Path) -> Result<(), SeRateError> {
        let expected = ContentHash::parse_hex(&self.output.content_sha256)
            .map_err(|_| cache_identity_changed(media))?;
        let mut source =
            crate::audio::StableSource::open(media).map_err(|e| SeRateError(e.to_string()))?;
        let size = source.byte_len();
        let info = crate::audio::AudioReader::open_file(
            source
                .file()
                .try_clone()
                .map_err(|e| SeRateError(e.to_string()))?,
        )
        .map_err(|e| SeRateError(e.to_string()))?
        .info();
        let digest =
            crate::snapshot::hash_file(source.file()).map_err(|e| SeRateError(e.to_string()))?;
        source.verify().map_err(|e| SeRateError(e.to_string()))?;
        if digest != expected
            || size != self.output.size
            || i64::from(info.sample_rate) != self.output.sample_rate
            || i64::from(info.channels) != self.output.channels
            || u64::try_from(self.output.frame_count).ok() != Some(info.frames)
            || source_subtype(info) != OUTPUT_SUBTYPE
        {
            return Err(cache_identity_changed(media));
        }
        Ok(())
    }

    fn into_media(self, path: PathBuf, record_path: PathBuf) -> RateConvertedMedia {
        RateConvertedMedia {
            path,
            record_path,
            content_sha256: self.output.content_sha256,
            frame_count: self.output.frame_count,
            sample_rate: self.output.sample_rate,
            channels: self.output.channels,
            origin_path: self.origin.path,
            origin_content_sha256: self.origin.content_sha256,
            origin_sample_rate: self.origin.sample_rate,
            origin_frame_count: self.origin.frame_count,
            clipped_samples: self.clipped_samples,
        }
    }
}

fn source_subtype(info: AudioInfo) -> &'static str {
    match info.format & 0xffff {
        1 => "PCM_S8",
        2 => "PCM_16",
        3 => "PCM_24",
        4 => "PCM_32",
        5 => "PCM_U8",
        6 => "FLOAT",
        7 => "DOUBLE",
        _ => "n/a",
    }
}

pub use otohane_dsp::resample::FilterDesign;

pub fn design(native: impl Into<i64>, target: impl Into<i64>) -> Result<FilterDesign, SeRateError> {
    use num_integer::Integer;
    let native = positive_rate_bigint(&native.into(), "native")?;
    let target = positive_rate_bigint(&target.into(), "target")?;
    let gcd = native.gcd(&target);
    let up_factor = target / gcd;
    let down_factor = native / gcd;
    let up = usize::try_from(up_factor)
        .map_err(|_| SeRateError("resampling factor too large".into()))?;
    let down = usize::try_from(down_factor)
        .map_err(|_| SeRateError("resampling factor too large".into()))?;
    fn half(n: i128) -> f64 {
        let bits = i128::BITS - n.leading_zeros();
        let shift = bits.saturating_sub(54);
        let mut top = n >> shift;
        if n != top << shift {
            top |= 1;
        }
        top as f64 * 2f64.powi(shift as i32 - 1)
    }
    let stop_hz = half(native.min(target).into());
    let fs_integer = i128::from(native) * i128::from(up_factor);
    let fs_half = half(fs_integer);
    let fs_up = fs_integer as f64;
    otohane_dsp::resample::kaiser_polyphase_100db(up, down, stop_hz, fs_up, fs_half)
        .map_err(SeRateError)
}

fn retry_source_changed(
    mut inspect: impl FnMut() -> otohane_persistence::Result<FileDigest>,
) -> otohane_persistence::Result<FileDigest> {
    let mut result = inspect();
    for _ in 0..20 {
        if !matches!(result, Err(PersistenceError::SourceChanged { .. })) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        result = inspect();
    }
    result
}

fn cache_identity_changed(media: &Path) -> SeRateError {
    SeRateError(format!(
        "SE rate cache identity changed: {}",
        media.display()
    ))
}

pub fn timeline_rate_media_native(
    source: &Path,
    expected: &str,
    target: impl Into<i64>,
    root: &Path,
) -> Result<RateConvertedMedia, SeRateError> {
    use otohane_persistence::{
        create_immutable_file_from_path, create_immutable_json, read_json,
        stream_hash_regular_file, strict_json_dumps, CopyStrategy, FilePublicationOptions,
        COPY_CHUNK_BYTES,
    };
    use sha2::{Digest, Sha256};
    let fail = |e: PersistenceError| SeRateError(e.to_string());
    let hash_file = |p: &Path| stream_hash_regular_file(p, None, COPY_CHUNK_BYTES, None);
    let expected_hash = ContentHash::parse_hex(sha256_hex(expected, "content_sha256")?)
        .map_err(|e| SeRateError(e.to_string()))?;
    let target = positive_rate_bigint(&target.into(), "target_sample_rate")?;
    let target = i32::try_from(target)
        .map_err(|_| SeRateError("target sample rate exceeds audio boundary".into()))?;
    source
        .to_str()
        .ok_or_else(|| SeRateError("source path is not valid UTF-8".into()))?;
    let stem = source
        .file_stem()
        .and_then(|x| x.to_str())
        .ok_or_else(|| SeRateError("source path is not valid UTF-8".into()))?;
    let output_name = format!("{stem}.wav");
    let load_record = |record_path: &Path| -> otohane_persistence::Result<RateRecord> {
        let value = read_json(record_path)?;
        serde_json::from_value(value).map_err(|e| PersistenceError::json(e.to_string()))
    };
    struct Cleanup(PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
    struct Staged {
        staging: Cleanup,
        key: String,
        fields: RateKey,
        filter_sha: String,
        filter: FilterDesign,
        info: AudioInfo,
        clipped: i64,
        frames: i64,
        recovery_record: Option<RateRecord>,
    }
    enum Prepared {
        Cached(RateConvertedMedia),
        Staged(Box<Staged>),
    }
    let prepared = with_verified_audio(source, expected_hash, |reader| {
        let info = reader.info();
        if !matches!(info.channels, 1 | 2) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "SE source must have one or two channels",
            ));
        }
        if info.sample_rate == target as u32 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "SE source already has the timeline rate {target}; no conversion is needed"
                ),
            ));
        }
        let filter = design(info.sample_rate, target).map_err(io::Error::other)?;
        let mut filter_hash = Sha256::new();
        for tap in &filter.taps {
            filter_hash.update(tap.to_ne_bytes());
        }
        let filter_sha = format!("{:x}", filter_hash.finalize());
        let fields = RateKey {
            spec_id: SE_RATE_SPEC_ID.into(),
            stopband_db: STOPBAND_DB,
            passband_hz: filter.pass_hz,
            stopband_edge_hz: filter.stop_hz,
            output: "wav-pcm24".into(),
            origin_stem: stem.into(),
            origin_sha256: expected.into(),
            origin_rate: info.sample_rate,
            target_rate: target,
            filter_sha256: filter_sha.clone(),
            runtime: Runtime {
                implementation: "otohane-rust-polyphase".into(),
                crate_version: env!("CARGO_PKG_VERSION").into(),
                product_code: otohane_foundation::product_code::current().into(),
                reader_version: otohane_audio::program::wav_readback::reader_version(),
            },
        };
        let key = format!(
            "{:x}",
            Sha256::digest(
                strict_json_dumps(&serde_json::to_value(&fields)?).map_err(io::Error::other)?
            )
        );
        let dir = root.join(&key);
        let media = dir.join(&output_name);
        let record_path = dir.join("record.json");
        let recovery_record = match std::fs::symlink_metadata(&record_path) {
            Ok(_) => {
                let record = load_record(&record_path).map_err(io::Error::other)?;
                if !record.matches_conversion(&key, &fields, &filter, info, &output_name) {
                    return Err(io::Error::other(cache_identity_changed(&media)));
                }
                match std::fs::symlink_metadata(&media) {
                    Ok(_) => {
                        record.verify_readback(&media).map_err(io::Error::other)?;
                        return Ok(Prepared::Cached(record.into_media(media, record_path)));
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => Some(record),
                    Err(e) => return Err(e),
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e),
        };
        let channels = info.channels as usize;
        let count = usize::try_from(info.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(channels))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PCM size overflow"))?;
        let mut pcm = Vec::new();
        pcm.try_reserve_exact(count).map_err(io::Error::other)?;
        pcm.resize(count, 0.0);
        for block in pcm.chunks_mut(channels * 4096) {
            if reader.read_frames(block)? != block.len() / channels {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "audio ended before declared frame count",
                ));
            }
        }
        std::fs::create_dir_all(&dir)?;
        let staging = Cleanup(dir.join(format!(".{}.staging.wav", uuid::Uuid::new_v4().simple())));
        let (clipped, frames) = convert_pcm_to_wav(&pcm, info, source, &staging.0, &filter, target)
            .map_err(io::Error::other)?;
        Ok(Prepared::Staged(Box::new(Staged {
            staging,
            key,
            fields,
            filter_sha,
            filter,
            info,
            clipped,
            frames,
            recovery_record,
        })))
    })
    .map_err(|e| SeRateError(e.to_string()))?;
    let Staged {
        staging,
        key,
        fields,
        filter_sha,
        filter,
        info,
        clipped,
        frames,
        recovery_record,
    } = match prepared {
        Prepared::Cached(result) => return Ok(result),
        Prepared::Staged(staged) => *staged,
    };
    let dir = root.join(&key);
    let media = dir.join(&output_name);
    let record_path = dir.join("record.json");
    let digest = hash_file(&staging.0).map_err(fail)?;
    let record = RateRecord {
        spec_id: SE_RATE_SPEC_ID.into(),
        key,
        key_fields: fields,
        filter_sha256: filter_sha,
        numtaps: filter.taps.len(),
        beta: filter.beta,
        up: filter.up,
        down: filter.down,
        origin: Origin {
            path: source.to_string_lossy().into_owned(),
            content_sha256: expected.into(),
            sample_rate: info.sample_rate.into(),
            frame_count: i64::try_from(info.frames).map_err(|e| SeRateError(e.to_string()))?,
            channels: info.channels,
            subtype: source_subtype(info).into(),
        },
        output: Output {
            name: output_name,
            content_sha256: digest.sha256.clone(),
            size: digest.size_bytes,
            sample_rate: target.into(),
            frame_count: frames,
            channels: info.channels.into(),
            subtype: OUTPUT_SUBTYPE.into(),
        },
        clipped_samples: clipped,
    };
    if recovery_record
        .as_ref()
        .is_some_and(|existing| !existing.same_conversion(&record))
    {
        return Err(cache_identity_changed(&media));
    }
    if let Err(e) = create_immutable_file_from_path(
        &media,
        &staging.0,
        otohane_persistence::ExpectedFile {
            sha256: &digest.sha256,
            size_bytes: digest.size_bytes,
        },
        0o644u32,
        COPY_CHUNK_BYTES,
        None,
        CopyStrategy::Auto,
    ) {
        if !matches!(e, PersistenceError::ImmutablePath(_)) {
            return Err(fail(e));
        }
        let existing = retry_source_changed(|| hash_file(&media));
        match existing {
            Ok(existing)
                if existing.sha256 == digest.sha256 && existing.size_bytes == digest.size_bytes => {
            }
            Ok(_) => {
                return Err(SeRateError(format!(
                    "SE rate media identity collision: {}",
                    media.display()
                )))
            }
            Err(_) => return Err(fail(e)),
        }
    }
    record.verify_readback(&media)?;
    if recovery_record.is_some() {
        let existing = load_record(&record_path).map_err(fail)?;
        if !existing.same_conversion(&record) {
            return Err(cache_identity_changed(&media));
        }
        return Ok(existing.into_media(media, record_path));
    } else if let Err(e) = create_immutable_json(
        &record_path,
        &serde_json::to_value(&record).map_err(|e| SeRateError(e.to_string()))?,
        FilePublicationOptions::default(),
    ) {
        match load_record(&record_path) {
            Ok(existing) if existing.same_conversion(&record) => {
                return Ok(existing.into_media(media, record_path));
            }
            Ok(_) => {
                return Err(SeRateError(format!(
                    "SE rate record collision: {}",
                    record_path.display()
                )))
            }
            Err(_) => return Err(fail(e)),
        }
    }
    Ok(record.into_media(media, record_path))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn i64_rate_validation() {
        let huge = i64::MAX;
        assert_eq!(positive_rate_bigint(&huge, "rate").unwrap(), huge);
        assert!(positive_rate_bigint(&0.into(), "rate").is_err());
        assert!(positive_rate_bigint(&(-1).into(), "rate").is_err());
    }
    #[test]
    fn rounding_and_clipping() {
        let (x, n) = pcm24_int32(&[
            -1.0,
            1.0,
            0.5 / 8388608.0,
            1.5 / 8388608.0,
            -1.5 / 8388608.0,
        ])
        .unwrap();
        assert_eq!(x, vec![i32::MIN, 2147483392, 0, 512, -512]);
        assert_eq!(n, 1);
    }
    #[test]
    fn impulse_centering() {
        assert_eq!(
            resample_poly(&[1.0, 0.0], 2, 1, &[0.25, 0.5, 0.25]).unwrap(),
            vec![1.0, 0.5, 0.0, 0.0]
        );
    }
}
