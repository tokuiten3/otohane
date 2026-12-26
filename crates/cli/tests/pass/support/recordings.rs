use super::audio::RATE;
use super::files::write_json;
use serde_json::{json, Value};
use std::path::Path;

pub(crate) fn recording(profile: &str, binary: &Path, tracks: Value) -> Value {
    recording_inputs(profile, binary, tracks)
}

pub(crate) fn recorded_asr(hash: &str, coverage: Value, segments: Value) -> Value {
    json!({"schema":"otohane.v2-recorded-asr.v1", "edit_sha256": hash,
           "coverage":coverage, "segments":segments})
}

pub(crate) fn two_readings(
    first: &str,
    second: &str,
    start: f64,
    restart: f64,
    step: f64,
) -> Value {
    let times: Vec<_> = [(first, start), (second, restart)]
        .into_iter()
        .flat_map(|(text, at)| (0..text.chars().count()).map(move |i| at + i as f64 * step))
        .collect();
    json!({"text":format!("{first}{second}"), "times":times})
}

pub(crate) fn recorded_asset(work: &Path, id: &str, path: &Path, frames: i64) -> Value {
    let sha = otohane_io::snapshot::hash_path(&work.join(path))
        .unwrap()
        .to_hex();
    json!({"id":id,"rate":RATE,"channels":2,"frames":frames,"path":path,"sha256":sha})
}

pub(crate) fn recorded_tracks(
    work: &Path,
    renderer: &Path,
    profile: &str,
    asr: &str,
    tracks: &[&str],
    segments: Value,
    frames: i64,
) -> Value {
    let hash = otohane_io::snapshot::hash_path(&work.join("edit.wav"))
        .unwrap()
        .to_hex();
    write_json(
        work.join(asr),
        &recorded_asr_frames(&hash, frames, segments),
    );
    let inputs = tracks
        .iter()
        .map(|&track| (track.to_owned(), json!({"asr": asr})))
        .collect();
    recording(profile, renderer, Value::Object(inputs))
}

pub(crate) fn recorded_asr_frames(sha: impl AsRef<str>, frames: i64, segments: Value) -> Value {
    recorded_asr(sha.as_ref(), json!([[0, frames]]), segments)
}

pub(crate) fn recording_inputs(
    profile: &str,
    renderer: impl serde::Serialize,
    tracks: Value,
) -> Value {
    json!({"schema":"otohane.v2-recorded-inputs.v1","profile_id":profile,"profile_version":"v1",
        "soundcraft":renderer,"tracks":tracks})
}

pub(crate) fn profile_recording(profile: &str, tracks: Value) -> Value {
    let mut settings = recording_inputs(profile, env!("CARGO_BIN_EXE_otohane"), tracks);
    settings["default_profile"] = json!("profile.json");
    settings
}

pub(crate) fn recorded_segments(segments: &[(&str, i64, i64, bool)]) -> Value {
    segments.iter().copied().map(recorded_segment).collect()
}

fn recorded_segment((text, start, end, verified): (&str, i64, i64, bool)) -> Value {
    json!({"text":text,"range":[start,end],"position_verified":verified})
}

pub(crate) fn recorded_verified(
    sha: impl AsRef<str>,
    frames: i64,
    lines: &[(&str, i64, i64)],
) -> Value {
    let segments = lines
        .iter()
        .map(|&(text, start, end)| recorded_segment((text, start, end, true)))
        .collect();
    recorded_asr_frames(sha, frames, segments)
}
