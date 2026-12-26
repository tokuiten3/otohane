use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    path::Path,
    process::Command,
};

use otohane_audio::output::wav::float_wave_header;
use otohane_io::{audio::AudioReader, snapshot::hash_path};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::invalid;

pub(crate) mod attest;
pub(crate) mod evidence;
pub(crate) mod facts;
mod log_check;
mod migration;
pub(crate) mod pack;
mod receipt;
pub(crate) mod reconcile;
mod rollout;
pub(crate) mod se_reconcile;
mod waveform;

pub(crate) type Frames = (i64, i64);

pub(super) fn enum_value<'a, T: Deserialize<'a>>(text: &'a str) -> Option<T> {
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(text)).ok()
}

pub(super) fn launch_error(program: &OsStr, error: io::Error) -> io::Error {
    let program = program.to_string_lossy();
    let message = if error.kind() == io::ErrorKind::NotFound {
        format!("cannot find `{program}`; add the directory containing it to PATH ({error})")
    } else {
        format!("cannot launch `{program}`: {error}")
    };
    io::Error::new(error.kind(), message)
}

fn ffmpeg() -> OsString {
    std::env::var_os("OTOHANE_FFMPEG")
        .unwrap_or_else(|| otohane_foundation::platform::resolve("ffmpeg"))
}

fn probe_duration(encoder: &Path, media: &Path) -> io::Result<f64> {
    let sibling = encoder.with_file_name(format!("ffprobe{}", std::env::consts::EXE_SUFFIX));
    let program = if encoder.is_absolute() && sibling.is_file() {
        sibling.into_os_string()
    } else {
        otohane_foundation::platform::resolve("ffprobe")
    };
    let mut source = OsString::from("file:");
    source.push(media);
    let output = Command::new(&program)
        .args([
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-show_entries",
            "format=duration",
        ])
        .args(["-of", "default=noprint_wrappers=1:nokey=1"])
        .arg(source)
        .output()
        .map_err(|error| launch_error(&program, error))?;
    String::from_utf8_lossy(&output.stdout)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| output.status.success() && value.is_finite() && *value > 0.0)
        .ok_or_else(|| invalid("ffprobe could not measure the encoded movie"))
}

/// Video-indexed listeners drop audio past the last whole second, so the picture always covers it.
pub(super) fn encode_wav_mp4(encoder: &Path, wav: &Path, mp4: &Path) -> io::Result<f64> {
    let info = AudioReader::open(wav)?.info();
    let seconds = info.frames.div_ceil(u64::from(info.sample_rate));
    let program = encoder.as_os_str();
    let mut source = OsString::from("file:");
    source.push(wav);
    let status = Command::new(program)
        .args(["-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i"])
        .arg(format!("color=black:s=320x180:r=1:d={seconds}"))
        .args(["-protocol_whitelist", "file", "-i"])
        .arg(source)
        .args(["-map", "0:v", "-map", "1:a", "-c:v", "libx264"])
        .args(["-pix_fmt", "yuv420p", "-c:a", "aac", "-b:a", "320k"])
        .arg(mp4)
        .spawn()
        .map_err(|error| launch_error(program, error))?
        .wait()?;
    if !status.success() {
        return Err(invalid("ffmpeg mp4 encoding failed"));
    }
    check_duration(encoder, mp4, seconds)
}
fn check_duration(encoder: &Path, mp4: &Path, seconds: u64) -> io::Result<f64> {
    let measured = probe_duration(encoder, mp4)?;
    if (measured - seconds as f64).abs() > 0.1 {
        return Err(invalid(format!(
            "encoded movie lasts {measured}s instead of {seconds}s"
        )));
    }
    Ok(measured)
}

pub(super) fn merge_ranges(mut ranges: Vec<Frames>) -> Vec<Frames> {
    ranges.sort_unstable();
    let mut merged: Vec<Frames> = Vec::new();
    for (start, end) in ranges {
        if end <= start {
            continue;
        }
        if let Some(last) = merged.last_mut().filter(|last| start <= last.1) {
            last.1 = last.1.max(end);
        } else {
            merged.push((start, end));
        }
    }
    merged
}

pub(super) fn write_audio_ranges(
    mut out: impl Write,
    reader: &mut AudioReader,
    ranges: &[Frames],
    gap_frames: i64,
) -> io::Result<()> {
    let info = reader.info();
    let channels = info.channels as usize;
    let audio: i64 = ranges.iter().map(|(a, b)| b - a).sum();
    let total = gap_frames
        .checked_mul(ranges.len().saturating_sub(1) as i64)
        .and_then(|gaps| gaps.checked_add(audio))
        .ok_or_else(|| invalid("reel frame count overflow"))?;
    out.write_all(&float_wave_header(info.channels, info.sample_rate, total).map_err(invalid)?)?;
    let mut buffer = vec![0.0; 4096 * channels];
    let mut pcm = Vec::with_capacity(buffer.len() * 4);
    let silence = vec![0u8; 4096 * channels * 4];
    for (index, &(start, end)) in ranges.iter().enumerate() {
        let mut gap = if index > 0 { gap_frames } else { 0 };
        while gap > 0 {
            let count = gap.min(4096);
            out.write_all(&silence[..count as usize * channels * 4])?;
            gap -= count;
        }
        reader.seek_frame(start as u64)?;
        let mut left = end - start;
        while left > 0 {
            let count = (left.min(4096) as usize) * channels;
            let frames = reader.read_frames(&mut buffer[..count])?;
            if frames == 0 {
                return Err(invalid("聴取範囲の音声が途切れています"));
            }
            pcm.clear();
            for &sample in &buffer[..frames * channels] {
                pcm.extend((sample as f32).to_le_bytes());
            }
            out.write_all(&pcm)?;
            left -= frames as i64;
        }
    }
    out.flush()
}

/// Lists every regular file below `root` with its SHA-256; links and devices are refused.
pub(super) fn inventory(root: &Path) -> io::Result<BTreeMap<String, String>> {
    let mut files = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let key = path
                    .strip_prefix(root)
                    .map_err(invalid)?
                    .to_string_lossy()
                    .replace('\\', "/");
                files.insert(key, hash_path(&path)?.to_hex());
            } else {
                return Err(invalid("unexpected file type in pack directory"));
            }
        }
    }
    Ok(files)
}

struct HashWriter(Sha256);

impl Write for HashWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) fn hash_audio_range(reader: &mut AudioReader, range: Frames) -> io::Result<String> {
    let mut hasher = HashWriter(Sha256::new());
    write_audio_ranges(&mut hasher, reader, &[range], 0)?;
    Ok(format!("{:x}", hasher.0.finalize()))
}

pub(super) fn atomic_write_json<T: serde::Serialize>(path: &Path, value: &T) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    let bytes = serde_json::to_vec_pretty(value).map_err(invalid)?;
    otohane_persistence::atomic_write_bytes(path, &bytes, Default::default())
        .map(|_| ())
        .map_err(|error| match error {
            otohane_persistence::Error::Io(io_err) => io_err,
            other => io::Error::other(other),
        })
}

#[cfg(test)]
pub(super) mod test_support {
    use super::evidence::{normalized_hash, FrameRange, MixIdentity, ReviewSubject};
    use super::se_reconcile::{
        ReviewFindingId, SeMeasurementEvidence, SeMeasurementState, SePlacementEvidence,
    };

    pub(super) fn receipt(timeline: &str) -> crate::pass::build_report::BuildReceipt {
        serde_json::from_value(serde_json::json!({
            "build_id": "aa".repeat(32), "snapshot_sha256": "s".repeat(64), "analysis_id": "n".repeat(64),
            "decisions_sha256": "d".repeat(64), "timeline_sha256": timeline, "status": "complete",
            "gain": {"median_lufs": -16.0, "common_gain_db": 0.0, "tracks": {}},
            "reasons": [], "checks": {}, "output_wav_sha256": {},
        }))
        .unwrap()
    }

    pub(super) fn sha(byte: char) -> String {
        normalized_hash(&byte.to_string().repeat(64)).unwrap()
    }

    pub(super) fn mix(byte: char, frames: u64) -> MixIdentity {
        MixIdentity {
            mix_sha256: sha(byte),
            sample_rate: 48_000,
            channels: 2,
            frames,
        }
    }

    pub(super) fn whole_mix(frames: u64) -> ReviewSubject {
        ReviewSubject::whole_mix(mix('a', frames))
    }

    pub(super) fn placement(
        id: &str,
        asset: String,
        program: (u64, u64),
        measurement: SeMeasurementEvidence,
    ) -> SePlacementEvidence {
        SePlacementEvidence {
            placement_id: id.into(),
            asset_id: asset,
            program: FrameRange::new(program.0, program.1, 480_000).unwrap(),
            context: super::se_reconcile::ConfiguredPlayback {
                playback: crate::pass::build_report::SePlayback::Once,
                configured_gain_db: -6.0,
            },
            measurement,
            qc_findings: Vec::new(),
        }
    }

    pub(super) fn id(ordinal: u32) -> ReviewFindingId {
        ReviewFindingId::new(&sha('e'), ordinal)
    }

    pub(super) fn measurement(
        state: SeMeasurementState,
        digital_zero: Option<bool>,
    ) -> SeMeasurementEvidence {
        SeMeasurementEvidence {
            state,
            eligible_windows: Some(8),
            assessed_windows: Some(8),
            active_windows: Some(7),
            expected_active_windows: Some(7),
            assessed_expected_windows: Some(7),
            buried_windows: Some(0),
            digital_zero,
            with_voice: Some(otohane_render::program::LoudnessRatio {
                basis: otohane_render::program::RatioBasis::Median,
                windows: 6,
                lu: -24.0,
            }),
            voice_reference_lufs: Some(-16.0),
            activity_gate_lufs: Some(-40.0),
            ..Default::default()
        }
    }
}
