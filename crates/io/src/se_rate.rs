use crate::{
    audio::{read_all_frames, with_verified_audio, AudioInfo},
    invalid,
    snapshot::hash_path,
};
use otohane_audio::media::wave::write_pcm24;
use otohane_dsp::resample::{FilterDesign, SE_STOPBAND_DB};
use otohane_plan::{snapshot::ContentHash, time::SampleRate};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::OsStr,
    fs, io,
    path::{Path, PathBuf},
};

const SPEC_ID: &str = "otohane.se-rate.v1";
const OUTPUT_SUBTYPE: &str = "PCM_24";

pub struct RateConvertedMedia {
    pub path: PathBuf,
    pub record: RateRecord,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RateRecord {
    spec_id: String,
    key: ContentHash,
    key_fields: RateKey,
    filter_sha256: ContentHash,
    numtaps: usize,
    beta: f64,
    up: usize,
    down: usize,
    origin: Origin,
    pub output: Output,
    clipped_samples: usize,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RateKey {
    spec_id: String,
    stopband_db: f64,
    passband_hz: f64,
    stopband_edge_hz: f64,
    output: String,
    origin_stem: String,
    origin_sha256: ContentHash,
    origin_rate: u32,
    target_rate: i32,
    filter_sha256: ContentHash,
    runtime: Runtime,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Runtime {
    implementation: String,
    crate_version: String,
    product_code: String,
    reader_version: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Origin {
    path: String,
    content_sha256: ContentHash,
    sample_rate: u32,
    frame_count: u64,
    channels: u32,
    subtype: String,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Output {
    name: String,
    pub content_sha256: ContentHash,
    size: u64,
    sample_rate: i32,
    frame_count: usize,
    channels: u32,
    subtype: String,
}

impl RateKey {
    fn new(
        stem: &str,
        origin_sha256: ContentHash,
        origin_rate: u32,
        target_rate: i32,
        filter: &FilterDesign,
    ) -> Self {
        let mut taps = Sha256::new();
        for tap in &filter.taps {
            taps.update(tap.to_ne_bytes());
        }
        Self {
            spec_id: SPEC_ID.into(),
            stopband_db: SE_STOPBAND_DB,
            passband_hz: filter.pass_hz,
            stopband_edge_hz: filter.stop_hz,
            output: "wav-pcm24".into(),
            origin_stem: stem.into(),
            origin_sha256,
            origin_rate,
            target_rate,
            filter_sha256: taps.into(),
            runtime: Runtime {
                implementation: "otohane-rust-polyphase".into(),
                crate_version: env!("CARGO_PKG_VERSION").into(),
                product_code: otohane_foundation::product_code::current().into(),
                reader_version: otohane_audio::program::wav_readback::READER_VERSION.into(),
            },
        }
    }

    fn sha256(&self) -> io::Result<ContentHash> {
        let document = serde_json::to_vec(&serde_json::to_value(self)?)?;
        Ok(ContentHash::of(document))
    }
}

#[test]
fn reported_sample_names_are_stable() {
    for (format, name) in [
        (5, "PCM_U8"),
        (2, "PCM_16"),
        (3, "PCM_24"),
        (4, "PCM_32"),
        (6, "FLOAT"),
        (7, "DOUBLE"),
    ] {
        assert_eq!(
            source_subtype(AudioInfo {
                frames: 1,
                channels: 1,
                sample_rate: 48000,
                format
            }),
            name
        );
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

fn pcm24(sample: f64) -> (i32, bool) {
    let scaled = (sample * 8_388_608.0).round_ties_even();
    let clamped = scaled.clamp(-8_388_608.0, 8_388_607.0);
    ((clamped as i32).wrapping_shl(8), scaled != clamped)
}

fn convert(pcm: &[f64], channels: usize, filter: &FilterDesign) -> io::Result<(Vec<i32>, usize)> {
    let mut output = Vec::new();
    let mut clipped = 0;
    for channel in 0..channels {
        let input: Vec<_> = pcm
            .iter()
            .skip(channel)
            .step_by(channels)
            .copied()
            .collect();
        let converted = filter.resample(&input).map_err(invalid)?;
        output.resize(converted.len() * channels, 0);
        for (frame, value) in converted.into_iter().enumerate() {
            let (sample, clips) = pcm24(value);
            output[frame * channels + channel] = sample;
            clipped += usize::from(clips);
        }
    }
    Ok((output, clipped))
}

pub fn timeline_rate_media(
    source: &Path,
    expected: ContentHash,
    target: SampleRate,
    directory: &Path,
) -> io::Result<RateConvertedMedia> {
    let (Some(source_path), Some(stem)) =
        (source.to_str(), source.file_stem().and_then(OsStr::to_str))
    else {
        return Err(invalid("source path is not valid UTF-8"));
    };
    let target_rate = i32::try_from(target.hz())
        .map_err(|_| invalid("target sample rate exceeds audio boundary"))?;
    let name = format!("{stem}.wav");
    with_verified_audio(source, expected, |reader| {
        let info = reader.info();
        let filter = FilterDesign::new(info.sample_rate, target.hz()).map_err(invalid)?;
        let key_fields = RateKey::new(stem, expected, info.sample_rate, target_rate, &filter);
        let key = key_fields.sha256()?;
        let directory = directory.join(key.to_hex());
        let path = directory.join(&name);
        let record_path = directory.join("record.json");
        if record_path.exists() {
            let record = serde_json::from_slice(&fs::read(record_path)?)?;
            return Ok(RateConvertedMedia { path, record });
        }
        let (samples, clipped_samples) =
            convert(&read_all_frames(reader)?, info.channels as usize, &filter)?;
        fs::create_dir_all(&directory)?;
        write_pcm24(
            &path,
            &samples,
            target.hz(),
            u16::try_from(info.channels).map_err(io::Error::other)?,
        )?;
        let record = RateRecord {
            spec_id: SPEC_ID.into(),
            key,
            filter_sha256: key_fields.filter_sha256,
            key_fields,
            numtaps: filter.taps.len(),
            beta: filter.beta,
            up: filter.up,
            down: filter.down,
            origin: Origin {
                path: source_path.into(),
                content_sha256: expected,
                sample_rate: info.sample_rate,
                frame_count: info.frames,
                channels: info.channels,
                subtype: source_subtype(info).into(),
            },
            output: Output {
                name,
                content_sha256: hash_path(&path)?,
                size: fs::metadata(&path)?.len(),
                sample_rate: target_rate,
                frame_count: samples.len() / info.channels as usize,
                channels: info.channels,
                subtype: OUTPUT_SUBTYPE.into(),
            },
            clipped_samples,
        };
        fs::write(record_path, serde_json::to_vec(&record)?)?;
        Ok(RateConvertedMedia { path, record })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pcm24_rounds_ties_to_even_and_reports_clipping() {
        for (sample, expected) in [
            (-1.0, (i32::MIN, false)),
            (1.0, (2147483392, true)),
            (0.5 / 8388608.0, (0, false)),
            (1.5 / 8388608.0, (512, false)),
            (-1.5 / 8388608.0, (-512, false)),
        ] {
            assert_eq!(pcm24(sample), expected, "{sample}");
        }
    }
}
