use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

use otohane_audio::output::wav::float_wave_header;
use otohane_io::{audio::AudioReader, snapshot::hash_path};
use otohane_plan::snapshot::ContentHash;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{digest, read};
use crate::util::{invalid, merge_intervals};

pub(crate) mod attest;
pub(crate) mod facts;
mod log_check;
pub(crate) mod pack;
mod receipt;
pub(crate) mod reconcile;
mod rollout;
mod se_reconcile;
mod waveform;

pub(crate) type Frames = [i64; 2];

const FFPROBE_TIMEOUT: Duration = Duration::from_secs(60);
const FFMPEG_MP4_TIMEOUT: Duration = Duration::from_secs(900);

pub(super) fn enum_value<'a, T: Deserialize<'a>>(text: &'a str) -> Option<T> {
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(text)).ok()
}

pub(super) fn scratch_dir() -> io::Result<tempfile::TempDir> {
    let root = otohane_foundation::tempspace::resolve_temp_root()?;
    otohane_foundation::platform::create_private_dir_all(&root)?;
    tempfile::tempdir_in(&root)
}

pub(super) fn scratch_file() -> io::Result<fs::File> {
    let root = otohane_foundation::tempspace::resolve_temp_root()?;
    otohane_foundation::platform::create_private_dir_all(&root)?;
    tempfile::tempfile_in(&root)
}

pub(super) fn ffmpeg() -> io::Result<PathBuf> {
    otohane_perception::setup::local_ffmpeg().map_err(invalid)
}

fn ffprobe(encoder: &Path) -> io::Result<PathBuf> {
    let sibling = encoder.with_file_name(otohane_foundation::platform::program("ffprobe"));
    if sibling.is_file() && otohane_perception::setup::require_executable(&sibling).is_ok() {
        return Ok(sibling);
    }
    if let Some(found) = otohane_foundation::platform::search("ffprobe") {
        if otohane_perception::setup::require_executable(&found).is_ok() {
            return Ok(found);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "cannot find `ffprobe`; install ffmpeg/ffprobe or set OTOHANE_FFMPEG",
    ))
}

fn probe_duration(encoder: &Path, media: &Path) -> io::Result<f64> {
    let program = ffprobe(encoder)?;
    let scratch = scratch_dir()?;
    let out_file = scratch.path().join("duration.txt");
    let mut source = OsString::from("file:");
    source.push(media);
    let spec = otohane_perception::stage::StageCommand {
        program: program.into_os_string(),
        args: vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file"),
            OsString::from("-show_entries"),
            OsString::from("format=duration"),
            OsString::from("-of"),
            OsString::from("default=noprint_wrappers=1:nokey=1"),
            source,
        ],
        environment: otohane_perception::stage::media_environment(scratch.path()),
        stdout: Some(out_file.clone()),
    };
    otohane_perception::stage::run("ffprobe", &spec, FFPROBE_TIMEOUT, &AtomicBool::new(false))
        .map_err(|error| invalid(format!("ffprobe failed: {error}")))?;
    let bytes = read(&out_file)?;
    String::from_utf8_lossy(&bytes)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| invalid("ffprobe could not measure the encoded movie"))
}

// Video-indexed listeners drop audio past the last whole second, so the picture always covers it.
pub(super) fn encode_wav_mp4(encoder: &Path, wav: &Path, mp4: &Path) -> io::Result<f64> {
    let info = AudioReader::open(wav)?.info();
    let seconds = info.frames.div_ceil(u64::from(info.sample_rate));
    let scratch = scratch_dir()?;
    let mut source = OsString::from("file:");
    source.push(wav);
    let spec = otohane_perception::stage::StageCommand {
        program: encoder.as_os_str().to_os_string(),
        args: vec![
            OsString::from("-nostdin"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-y"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from(format!("color=black:s=320x180:r=1:d={seconds}")),
            OsString::from("-protocol_whitelist"),
            OsString::from("file"),
            OsString::from("-i"),
            source,
            OsString::from("-map"),
            OsString::from("0:v"),
            OsString::from("-map"),
            OsString::from("1:a"),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-c:a"),
            OsString::from("aac"),
            OsString::from("-b:a"),
            OsString::from("320k"),
            mp4.as_os_str().to_os_string(),
        ],
        environment: otohane_perception::stage::media_environment(scratch.path()),
        stdout: None,
    };
    otohane_perception::stage::run(
        "encode_mp4",
        &spec,
        FFMPEG_MP4_TIMEOUT,
        &AtomicBool::new(false),
    )
    .map_err(|error| invalid(format!("ffmpeg mp4 encoding failed: {error}")))?;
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

pub(super) fn merge_ranges(ranges: Vec<Frames>) -> Vec<Frames> {
    merge_intervals(
        ranges
            .into_iter()
            .filter(|[start, end]| start < end)
            .collect(),
    )
}

pub(super) fn subtract(target: Vec<Frames>, covered: Vec<Frames>) -> Vec<Frames> {
    let covered = merge_ranges(covered);
    let mut missing = Vec::new();
    for [mut start, end] in merge_ranges(target) {
        for &[from, to] in &covered {
            if to <= start || from >= end {
                continue;
            }
            if from > start {
                missing.push([start, from]);
            }
            start = to;
        }
        if start < end {
            missing.push([start, end]);
        }
    }
    missing
}

pub(super) fn write_audio_ranges(
    mut out: impl Write,
    reader: &mut AudioReader,
    ranges: &[Frames],
    gap_frames: i64,
) -> io::Result<()> {
    let info = reader.info();
    let channels = info.channels as usize;
    let audio: i64 = ranges.iter().map(|[a, b]| b - a).sum();
    let total = gap_frames
        .checked_mul(ranges.len().saturating_sub(1) as i64)
        .and_then(|gaps| gaps.checked_add(audio))
        .ok_or_else(|| invalid("reel frame count overflow"))?;
    out.write_all(&float_wave_header(info.channels, info.sample_rate, total).map_err(invalid)?)?;
    let mut buffer = vec![0.0; 4096 * channels];
    let mut pcm = Vec::with_capacity(buffer.len() * 4);
    let silence = vec![0u8; 4096 * channels * 4];
    for (index, &[start, end]) in ranges.iter().enumerate() {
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

pub(super) fn normalized_hash(value: &str) -> io::Result<String> {
    ContentHash::parse_hex(value)
        .map(ContentHash::to_hex)
        .map_err(|_| invalid("SHA-256 must be 64 hexadecimal characters"))
}

struct VoiceSpan {
    speaker: Option<String>,
    segment_id: Option<String>,
    utterance_id: Option<String>,
    program: Frames,
    source: Frames,
}

impl VoiceSpan {
    fn read(speaker: Option<&str>, segment_field: &str, clip: &Value) -> Option<Self> {
        let span = |field: &str| Some([clip[field][0].as_i64()?, clip[field][1].as_i64()?]);
        let text = |field: &str| clip[field].as_str().map(str::to_owned);
        Some(Self {
            speaker: speaker.map(str::to_owned),
            segment_id: text(segment_field),
            utterance_id: text("utterance_id"),
            program: span("program")?,
            source: span("source")?,
        })
    }
}

fn published_voice_spans(mix: &pack::SealedMix) -> io::Result<Vec<VoiceSpan>> {
    let expected = normalized_hash(&mix.receipt.timeline_sha256)?;
    let bytes = match read(&mix.dir.join("timeline.json")) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    if digest(&bytes)?.to_hex() != expected {
        return Err(invalid(
            "timeline.json does not match the sealed build report",
        ));
    }
    let timeline: Value = serde_json::from_slice(&bytes).map_err(invalid)?;
    if let Some(items) = timeline["items"].as_array() {
        return Ok(items
            .iter()
            .filter(|item| item["kind"] == "voice")
            .filter_map(|item| VoiceSpan::read(None, "id", item))
            .collect());
    }
    let mut spans = Vec::new();
    for (speaker, lane) in timeline["lanes"].as_object().into_iter().flatten() {
        let clips = lane["clips"].as_array().into_iter().flatten();
        spans.extend(clips.filter_map(|clip| VoiceSpan::read(Some(speaker), "segment", clip)));
    }
    Ok(spans)
}

fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut cleaned = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                cleaned.pop();
            }
            other => cleaned.push(other.as_os_str()),
        }
    }
    if let Some((ancestor, canonical)) =
        crate::util::canonicalize_existing_ancestor(&cleaned, |candidate| {
            match fs::canonicalize(candidate) {
                Ok(real) => Ok(Some(real)),
                Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(error) => Err(error),
            }
        })?
    {
        let suffix = cleaned.strip_prefix(ancestor).map_err(invalid)?;
        Ok(canonical.join(suffix))
    } else {
        Ok(cleaned)
    }
}

pub(super) fn reject_input_output_collision(
    out: &Path,
    inputs: &[(&str, &Path)],
) -> io::Result<()> {
    let out_resolved = resolve_path(out)?;
    let out_id = otohane_foundation::platform::path_id(out).ok();
    for &(flag, input) in inputs {
        let input_resolved = resolve_path(input)?;
        if out_resolved == input_resolved {
            return Err(invalid(format!(
                "--out must not be the same path as {flag}"
            )));
        }
        if input.is_dir() && out_resolved.starts_with(&input_resolved) {
            return Err(invalid(format!("--out must not be inside {flag}")));
        }
        if let (Some(oid), Ok(iid)) = (out_id, otohane_foundation::platform::path_id(input)) {
            if oid == iid {
                return Err(invalid(format!(
                    "--out must not refer to the same file as {flag}"
                )));
            }
        }
    }
    Ok(())
}

fn existing_matches(path: &Path, expected: &[u8]) -> io::Result<bool> {
    let mut file = otohane_io::filesystem::open_source(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(invalid(format!(
            "--out is not a regular file: {}",
            path.display()
        )));
    }
    if metadata.len() != expected.len() as u64 {
        return Ok(false);
    }
    let mut actual = Vec::with_capacity(expected.len());
    file.read_to_end(&mut actual)?;
    Ok(actual == expected)
}

pub(super) fn ensure_output_writable(path: &Path, expected: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            if existing_matches(path, expected)? {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "--out already exists with different content: {}",
                        path.display()
                    ),
                ))
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub(super) fn publish_json_bytes_exclusive(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    match otohane_io::filesystem::publish_file(path, |file| file.write_all(bytes)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            if existing_matches(path, bytes)? {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!(
                        "--out already exists with different content: {}",
                        path.display()
                    ),
                ))
            }
        }
        Err(error) => Err(error),
    }
}

pub(super) fn publish_json_exclusive<T: serde::Serialize>(
    path: &Path,
    value: &T,
) -> io::Result<()> {
    let bytes = serde_json::to_vec_pretty(value).map_err(invalid)?;
    publish_json_bytes_exclusive(path, &bytes)
}

#[cfg(test)]
mod test_support {
    use crate::pass::build_report::BuildReceipt;

    pub(super) fn receipt(timeline: &str) -> BuildReceipt {
        serde_json::from_value(serde_json::json!({
            "build_id": "aa".repeat(32), "snapshot_sha256": "s".repeat(64), "analysis_id": "n".repeat(64),
            "decisions_sha256": "d".repeat(64), "timeline_sha256": timeline, "status": "complete",
            "gain": {"median_lufs": -16.0, "common_gain_db": 0.0, "tracks": {}},
            "reasons": [], "checks": {}, "output_wav_sha256": {},
        }))
        .unwrap()
    }

    pub(super) fn sha(byte: char) -> String {
        byte.to_string().repeat(64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_keeps_only_the_uncovered_parts_of_a_target() {
        let target = vec![[0, 10], [20, 30]];
        assert_eq!(subtract(target.clone(), vec![]), target);
        assert!(subtract(target.clone(), vec![[0, 12], [15, 30]]).is_empty());
        assert_eq!(
            subtract(target, vec![[2, 4], [3, 6], [8, 8], [25, 40]]),
            [[0, 2], [6, 10], [20, 25]]
        );
    }

    #[test]
    fn sha256_rejects_invalid_values() {
        for invalid in [
            String::new(),
            "a".repeat(63),
            "a".repeat(65),
            "z".repeat(64),
            format!("{}g", "a".repeat(63)),
        ] {
            assert!(normalized_hash(&invalid).is_err(), "{invalid}");
        }
        let upper = "A".repeat(64);
        assert_eq!(normalized_hash(&upper).unwrap(), "a".repeat(64));
    }
}
