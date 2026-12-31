use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

use otohane_audio::output::wav::float_wave_header;
use otohane_io::{audio::AudioReader, snapshot::hash_path};
use otohane_plan::snapshot::ContentHash;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{destinations::resolve_path_lexically, read};
use crate::util::{invalid, merge_intervals};

pub(crate) mod attest;
pub(crate) mod facts;
mod log_check;
mod movie;
pub(crate) mod pack;
mod receipt;
pub(crate) mod reconcile;
mod rollout;
mod se_reconcile;
mod waveform;

fn set_once<'a, T>(
    slot: &mut Option<T>,
    flag: &'a str,
    help: &str,
    cursor: &mut crate::commands::cli_args::ArgCursor<'a>,
    parse: impl FnOnce(&'a str) -> io::Result<T>,
) -> io::Result<()> {
    let value = cursor
        .single(flag, slot)
        .map_err(|error| flag_error(error, help))?;
    *slot = Some(parse(value)?);
    Ok(())
}

fn set_switch(slot: &mut bool, flag: &str) -> io::Result<()> {
    crate::commands::cli_args::switch(flag, slot).map_err(|error| flag_error(error, ""))
}
fn flag_error(error: crate::commands::cli_args::FlagError<'_>, help: &str) -> io::Error {
    use crate::commands::cli_args::FlagError;
    match error {
        FlagError::Unknown(flag) => invalid(format!("unsupported argument {flag}\n{help}")),
        FlagError::Duplicate(flag) => invalid(format!("duplicate {flag}")),
        FlagError::MissingValue(_) => invalid(help),
    }
}

pub(crate) type Frames = [i64; 2];

pub(super) fn enum_value<'a, T: Deserialize<'a>>(text: &'a str) -> Option<T> {
    T::deserialize(serde::de::value::StrDeserializer::<serde::de::value::Error>::new(text)).ok()
}

fn private_temp_root() -> io::Result<PathBuf> {
    let root = otohane_foundation::tempspace::resolve_temp_root()?;
    otohane_foundation::platform::create_private_dir_all(&root)?;
    Ok(root)
}

pub(super) fn scratch_dir() -> io::Result<tempfile::TempDir> {
    tempfile::tempdir_in(private_temp_root()?)
}

pub(super) fn scratch_file() -> io::Result<fs::File> {
    tempfile::tempfile_in(private_temp_root()?)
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

pub(crate) fn hash_audio_range(reader: &mut AudioReader, range: Frames) -> io::Result<String> {
    let mut hasher = Sha256::new();
    write_audio_ranges(&mut hasher, reader, &[range], 0)?;
    Ok(format!("{:x}", hasher.finalize()))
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
    if ContentHash::of(&bytes).to_hex() != expected {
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

pub(super) fn reject_input_output_collision(
    out: &Path,
    inputs: &[(&str, &Path)],
) -> io::Result<()> {
    let out_resolved = resolve_path_lexically(out)?;
    let out_id = otohane_foundation::platform::path_id(out).ok();
    for &(flag, input) in inputs {
        let input_resolved = resolve_path_lexically(input)?;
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

fn output_conflict(path: &Path) -> String {
    format!(
        "--out already exists with different content: {}",
        path.display()
    )
}

pub(super) fn ensure_output_writable(path: &Path, expected: &[u8]) -> io::Result<()> {
    crate::util::check_republish(path, expected, || output_conflict(path))
}

pub(super) fn publish_json_bytes_exclusive(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    crate::util::publish_idempotent(path, bytes, || output_conflict(path))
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
    use serde_json::Value;
    use std::path::{Path, PathBuf};

    pub(super) fn sealed_build(dir: &Path, build_id: &str, timeline: &Value) -> PathBuf {
        use crate::util::sha256_hex;
        use otohane_io::snapshot::hash_path;
        use serde_json::json;
        use std::fs;
        fs::create_dir_all(dir).expect("create build dir");
        let mix_path = dir.join("mix.wav");
        let frames = timeline["program_frames"].as_i64().unwrap_or(48_000);
        let mut wav = otohane_audio::output::wav::float_wave_header(2, 48_000, frames)
            .expect("float_wave_header");
        wav.resize(wav.len() + (frames as usize) * 2 * 4, 0);
        fs::write(&mix_path, wav).expect("write mix.wav");
        let mix_sha = hash_path(&mix_path).expect("hash mix").to_hex();
        let timeline_bytes = serde_json::to_vec(timeline).expect("serialize timeline");
        let timeline_sha = sha256_hex(&timeline_bytes);
        fs::write(dir.join("timeline.json"), timeline_bytes).expect("write timeline");
        fs::write(dir.join("se-placements.json"),serde_json::to_vec(&json!({"schema":"otohane.se-placements.v2","timeline_sha256":timeline_sha,"placements":[]})).unwrap()).unwrap();
        let receipt = json!({
            "build_id": build_id,
            "snapshot_sha256": "11".repeat(32),
            "analysis_id": "22".repeat(32),
            "decisions_sha256": "33".repeat(32),
            "timeline_sha256": timeline_sha,
            "status": "complete",
            "gain": {"median_lufs": -23.0, "common_gain_db": 0.0, "tracks": {}},
            "reasons": [],
            "checks": {},
            "output_wav_sha256": {"mix": mix_sha}
        });
        let report_bytes = serde_json::to_vec_pretty(&receipt).expect("serialize receipt");
        let report_sha = sha256_hex(&report_bytes);
        let report_path = dir.join("build-report.json");
        fs::write(&report_path, &report_bytes).expect("write report");
        fs::write(dir.join("build-report.sha256"), &report_sha).expect("write report sha");
        report_path
    }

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
