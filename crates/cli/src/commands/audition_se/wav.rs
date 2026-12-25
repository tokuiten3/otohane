use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};
use std::{
    collections::{btree_map::Entry, BTreeMap},
    io::{self, Write},
    ops::Range,
    path::Path,
};

use otohane_io::{
    audio::{with_verified_audio, AudioReader},
    se::Layer,
    se_rate,
};
use otohane_plan::{
    se::{resampled_length, resampled_offset},
    snapshot::ContentHash,
    time::SampleRate,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::commands::{invalid, wav};

use super::levels::{AssetLevels, Signal, SliceWarning};

pub(super) const PATTERN_RATE: u32 = 48_000;
const MONO_CENTER_DB: f64 = -3.0;
const TARGET_PEAK_DBFS: f64 = -1.0;

#[derive(Serialize)]
pub(super) struct Pair {
    sample_rate: u32,
    channels: u32,
    frames: usize,
    original_peak_dbfs: Option<f64>,
    original_rms_dbfs: Option<f64>,
    normalized: Version,
    provisional_mix: MixVersion,
}

#[derive(Serialize)]
struct Version {
    wav: String,
    gain_db: f64,
}

#[derive(Serialize)]
struct MixVersion {
    #[serde(flatten)]
    output: Version,
    provisional: bool,
    requested_gain_db: f64,
    headroom_reduction_db: f64,
}

pub(super) fn read_source(
    layer: &Layer,
    assets: &mut BTreeMap<String, AssetLevels>,
    label: &str,
    pattern_number: Option<usize>,
    layer_number: Option<usize>,
) -> io::Result<(Vec<f64>, Option<SliceWarning>)> {
    let asset = &layer.asset;
    with_wav(
        &asset.path,
        &asset.sha256,
        (asset.rate, asset.channels, asset.frames),
        |reader| {
            let levels = match assets.entry(asset.sha256.clone()) {
                Entry::Occupied(entry) => entry.into_mut(),
                Entry::Vacant(entry) => entry.insert(AssetLevels::measure(reader)?),
            };
            let samples = read_frames(reader, layer.start..layer.end)?;
            let warning = levels.inspect_slice(
                &samples,
                asset.rate,
                asset.channels,
                label,
                pattern_number,
                layer_number,
            )?;
            Ok((samples, warning))
        },
    )
}

fn with_wav<T>(
    path: &Path,
    sha: &str,
    geometry: (u32, u32, u64),
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    let sha = ContentHash::parse_hex(sha).map_err(invalid)?;
    with_verified_audio(path, sha, |reader| {
        let info = reader.info();
        if (info.sample_rate, info.channels, info.frames) != geometry {
            return Err(invalid("SE 素材の形式が検証時と一致しません"));
        }
        read(reader)
    })
}

fn read_frames(reader: &mut AudioReader, range: Range<u64>) -> io::Result<Vec<f64>> {
    let info = reader.info();
    if range.start >= range.end || range.end > info.frames {
        return Err(invalid("SE 範囲が素材のフレーム範囲を超えています"));
    }
    reader.seek_frame(range.start)?;
    let n = usize::try_from(range.end - range.start).map_err(invalid)?;
    let channels = info.channels as usize;
    let count = n
        .checked_mul(channels)
        .ok_or_else(|| invalid("SE 範囲が長すぎます"))?;
    let mut samples = Vec::new();
    samples.try_reserve_exact(count).map_err(io::Error::other)?;
    samples.resize(count, 0.0);
    for block in samples.chunks_mut(4096 * channels) {
        wav::read_exact_frames(reader, block)?;
    }
    Ok(samples)
}

fn read_converted_range(layer: &Layer, converted_dir: &Path) -> io::Result<Vec<f64>> {
    let asset = &layer.asset;
    let input = SampleRate::new(asset.rate).map_err(invalid)?;
    let target = SampleRate::new(PATTERN_RATE).map_err(invalid)?;
    // Production floors the converted source offset and rounds the duration up independently.
    let start = resampled_offset(i64::try_from(layer.start).map_err(invalid)?, input, target)
        .map_err(invalid)? as u64;
    let length = resampled_length(
        i64::try_from(layer.end - layer.start).map_err(invalid)?,
        input,
        target,
    )
    .map_err(invalid)? as u64;
    let frames = resampled_length(i64::try_from(asset.frames).map_err(invalid)?, input, target)
        .map_err(invalid)? as u64;
    let media = se_rate::timeline_rate_media_native(
        &asset.path,
        &asset.sha256,
        PATTERN_RATE,
        converted_dir,
    )
    .map_err(invalid)?;
    with_wav(
        &media.path,
        &media.content_sha256,
        (PATTERN_RATE, asset.channels, frames),
        |reader| read_frames(reader, start..start + length),
    )
}

fn amplitude(db: f64) -> f64 {
    10.0_f64.powf(db / 20.0)
}

pub(super) fn add_layer(
    pattern: &mut Vec<f64>,
    layer: &Layer,
    samples: &[f64],
    gain_db: f64,
    converted_dir: Option<&Path>,
    mut provisional: Option<(&mut Vec<f64>, f64)>,
) -> io::Result<()> {
    let at = usize::try_from(layer.at_s.to_frame(PATTERN_RATE)?).map_err(invalid)?;
    let channels = layer.asset.channels as usize;
    let pan_db = if channels == 1 { MONO_CENTER_DB } else { 0.0 };
    let gain = amplitude(gain_db + pan_db);
    let converted;
    let samples = if layer.asset.rate == PATTERN_RATE {
        samples
    } else {
        converted = read_converted_range(layer, converted_dir.expect("conversion directory"))?;
        converted.as_slice()
    };
    for output_channel in 0..2 {
        let input_channel = output_channel.min(channels - 1);
        let input = samples
            .iter()
            .skip(input_channel)
            .step_by(channels)
            .copied();
        add_channel(pattern, at, output_channel, gain, input.clone())?;
        if let Some((mix, db)) = &mut provisional {
            add_channel(mix, at, output_channel, amplitude(*db + pan_db), input)?;
        }
    }
    Ok(())
}

fn add_channel(
    pattern: &mut Vec<f64>,
    at: usize,
    channel: usize,
    gain: f64,
    samples: impl ExactSizeIterator<Item = f64>,
) -> io::Result<()> {
    let end = at
        .checked_add(samples.len())
        .and_then(|frames| frames.checked_mul(2))
        .ok_or_else(|| invalid("SE パターンが長すぎます"))?;
    if end > pattern.len() {
        pcm24_wave_header((end / 2) as u64, PATTERN_RATE, 2)?;
        pattern
            .try_reserve_exact(end - pattern.len())
            .map_err(io::Error::other)?;
        pattern.resize(end, 0.0);
    }
    for (target, sample) in pattern[at * 2 + channel..end]
        .iter_mut()
        .step_by(2)
        .zip(samples)
    {
        *target += sample * gain;
    }
    Ok(())
}

pub(super) fn write_pair(
    out: &Path,
    name: &str,
    samples: &[f64],
    rate: u32,
    channels: u32,
    requested_gain_db: f64,
    mix_samples: Option<&[f64]>,
) -> io::Result<Pair> {
    let frames = samples.len() / channels as usize;
    let signal = Signal::measure(samples)?;
    if !requested_gain_db.is_finite() {
        return Err(invalid("SE 試聴音声のレベルが有限範囲を超えています"));
    }
    let peak_dbfs = signal.peak_dbfs();
    let normalized_gain = peak_dbfs.map_or(0.0, |db| TARGET_PEAK_DBFS - db);
    let mix_peak_dbfs = match mix_samples {
        Some(samples) => Signal::measure(samples)?.peak_dbfs(),
        None => peak_dbfs,
    };
    let mix_gain = with_headroom(requested_gain_db, mix_peak_dbfs);
    let write = |suffix, samples, gain_db| -> io::Result<Version> {
        let wav = format!("{name}-{suffix}.wav");
        write_wav(&out.join(&wav), samples, rate, channels, gain_db, None)?;
        Ok(Version { wav, gain_db })
    };
    Ok(Pair {
        sample_rate: rate,
        channels,
        frames,
        original_peak_dbfs: peak_dbfs,
        original_rms_dbfs: signal.rms_dbfs(),
        normalized: write("timbre", samples, normalized_gain)?,
        provisional_mix: MixVersion {
            output: write("mix", mix_samples.unwrap_or(samples), mix_gain)?,
            provisional: true,
            requested_gain_db,
            headroom_reduction_db: requested_gain_db - mix_gain,
        },
    })
}

fn with_headroom(gain_db: f64, peak_dbfs: Option<f64>) -> f64 {
    match peak_dbfs {
        Some(db) if db + gain_db >= 0.0 => TARGET_PEAK_DBFS - db,
        _ => gain_db,
    }
}

#[derive(Serialize)]
pub(super) struct Step {
    offset_db: f64,
    effective_gain_db: f64,
    wav: String,
    wav_sha256: String,
    peak_dbfs: Option<f64>,
    rms_dbfs: Option<f64>,
}

pub(super) fn write_steps(
    out: &Path,
    prefix: &str,
    samples: &[f64],
    rate: u32,
    channels: u32,
    mix_gain_db: f64,
    offsets: &[f64],
) -> io::Result<Vec<Step>> {
    let Some(loudest_offset) = offsets.iter().copied().reduce(f64::max) else {
        return Ok(Vec::new());
    };
    let dir = out.join(prefix);
    if super::destination(&dir)? != dir {
        return Err(invalid("試聴候補の出力先に別の場所への参照があります"));
    }
    std::fs::create_dir_all(&dir)?;
    let peak_dbfs = Signal::measure(samples)?.peak_dbfs();
    let loudest_gain = mix_gain_db + loudest_offset;
    let limited_gain = with_headroom(loudest_gain, peak_dbfs);
    offsets
        .iter()
        .map(|&offset_db| {
            let effective_gain_db = if limited_gain < loudest_gain {
                limited_gain + (offset_db - loudest_offset)
            } else {
                mix_gain_db + offset_db
            };
            if !effective_gain_db.is_finite() {
                return Err(invalid("--steps の実効ゲインが有限範囲を超えています"));
            }
            let mut offset = offset_db.to_string();
            if offset.len() > 64 {
                offset = format!("{offset_db:e}");
            }
            let wav = format!("{prefix}/step_{offset}.wav");
            let mut measurements = (Sha256::new(), Signal::default());
            write_wav(
                &out.join(&wav),
                samples,
                rate,
                channels,
                effective_gain_db,
                Some(&mut measurements),
            )?;
            let (sha256, signal) = measurements;
            Ok(Step {
                offset_db,
                effective_gain_db,
                wav,
                wav_sha256: format!("{:x}", sha256.finalize()),
                peak_dbfs: signal.peak_dbfs(),
                rms_dbfs: signal.rms_dbfs(),
            })
        })
        .collect()
}

fn write_wav(
    path: &Path,
    samples: &[f64],
    rate: u32,
    channels: u32,
    gain_db: f64,
    mut measurements: Option<&mut (Sha256, Signal)>,
) -> io::Result<()> {
    let frames = samples.len() / channels as usize;
    let header = pcm24_wave_header(frames as u64, rate, channels as u16)?;
    let gain = amplitude(gain_db);
    let parent = path
        .parent()
        .ok_or_else(|| invalid("WAV の出力先に親ディレクトリがありません"))?;
    let mut file = NamedTempFile::new_in(parent)?;
    file.write_all(&header)?;
    if let Some((hash, _)) = measurements.as_deref_mut() {
        hash.update(header);
    }
    let mut bytes = Vec::with_capacity(4096 * 3);
    let mut block = [0.0; 4096];
    for input in samples.chunks(block.len()) {
        for (v, sample) in block.iter_mut().zip(input) {
            // A zero input stays silent even for gains larger than f64 can represent.
            *v = if *sample == 0.0 { 0.0 } else { sample * gain };
        }
        append_pcm24(&block[..input.len()], &mut bytes);
        file.write_all(&bytes)?;
        if let Some((hash, signal)) = measurements.as_deref_mut() {
            hash.update(&bytes);
            for &[a, b, c] in bytes.as_chunks::<3>().0 {
                let integer = i32::from_le_bytes([0, a, b, c]) >> 8;
                signal.push(f64::from(integer) / 8_388_608.0);
            }
        }
        bytes.clear();
    }
    let padding = riff_padding(samples.len() as u64 * 3);
    file.write_all(padding)?;
    if let Some((hash, _)) = measurements {
        hash.update(padding);
    }
    file.as_file().sync_all()?;
    file.persist(path).map_err(|error| error.error)?;
    Ok(())
}
