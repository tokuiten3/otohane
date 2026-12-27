use crate::commands::util::InvalidResultExt;
use std::{
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::{
    analysis::{AnalysisArtifact, FILE as ANALYSIS_FILE},
    work::{Track, Work},
};
use otohane_plan::{
    decisions::{ResolvedSpan, SpanAction},
    measurement::MeasurementState,
    snapshot::InputSnapshot,
};
use otohane_render::voice_build::VoiceBuildEvidence;
use serde::Serialize;
use serde_json::{json, Value};

use super::{build_report::BuildReceipt, digest, invalid, read};
use crate::workflow::Status;

pub(super) fn track_in_work<'a>(work: &'a Work, snapshot: &InputSnapshot) -> io::Result<&'a Track> {
    let binding = snapshot.source_binding();
    if work.work_id != binding.work_id().as_str()
        || work.analysis_config_for_track(binding.track_id().as_str())? != snapshot.config()
    {
        return Err(invalid("work settings differ from the build snapshot"));
    }
    work.tracks
        .iter()
        .find(|track| track.name == binding.track_id().as_str())
        .ok_or_else(|| invalid("work does not contain the build track"))
}

pub(super) fn wav_path(bus: &str) -> PathBuf {
    if bus == "mix" {
        PathBuf::from("mix.wav")
    } else {
        Path::new("soundcraft").join(format!("{bus}.wav"))
    }
}

pub(crate) fn replace_draft_mix(
    output: &Path,
    work: &Work,
    track: &Track,
    rendered: &Path,
) -> io::Result<PathBuf> {
    let state = output.join(work.state_dir_name());
    let drafts = state.join("drafts");
    for directory in [&state, &drafts] {
        otohane_persistence::durable_mkdirs(directory, 0o755).map_err(io::Error::other)?;
    }
    let destination = drafts.join(format!("{}.wav", track.project_id));
    match fs::symlink_metadata(&destination) {
        Ok(existing) => {
            if !existing.is_file() {
                return Err(invalid("draft destination must be a regular file"));
            }
            for audio in work
                .tracks
                .iter()
                .flat_map(|t| std::iter::once(&t.audio).chain(t.voices.values()))
            {
                for path in [
                    Some(&audio.edit),
                    audio.delivery.as_ref(),
                    audio.processed.as_ref(),
                    audio.marker.as_ref(),
                ]
                .into_iter()
                .flatten()
                {
                    if otohane_foundation::platform::path_id(&destination)?
                        == otohane_foundation::platform::path_id(path)?
                    {
                        return Err(invalid("draft destination is a work audio input"));
                    }
                }
            }
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    otohane_foundation::platform::rename(rendered, &destination)?;
    Ok(destination)
}

#[derive(Serialize)]
pub(super) struct ResolvedEdit {
    source: [i64; 2],
    action: &'static str,
    borrowable_deletion: bool,
}

pub(super) fn resolved_edits(spans: &[ResolvedSpan]) -> Vec<ResolvedEdit> {
    spans
        .iter()
        .map(|span| {
            let range = span.range;
            let action = match span.action {
                SpanAction::Keep => "keep",
                SpanAction::Delete => "delete",
                SpanAction::Review => "review",
            };
            ResolvedEdit {
                source: [range.start().value(), range.end().value()],
                action,
                borrowable_deletion: span.borrowable_deletion,
            }
        })
        .collect()
}

#[expect(
    clippy::too_many_arguments,
    reason = "Public views are derived from separate verified artifacts and previous publication state"
)]
pub(super) fn write_public_views(
    stage: &Path,
    track: &Track,
    snapshot: &InputSnapshot,
    archive: &AnalysisArtifact,
    receipt: &BuildReceipt,
    decided: &[ResolvedEdit],
    se_stops: &[super::se_program::SeStopReceipt],
    evidence: &VoiceBuildEvidence,
) -> io::Result<()> {
    otohane_foundation::platform::rename(
        stage.join("soundcraft/mix.wav"),
        stage.join(wav_path("mix")),
    )?;
    let engine_manifest = stage.join("soundcraft/render-manifest.json");
    let mut engine: Value = serde_json::from_slice(&read(&engine_manifest)?).or_invalid()?;
    let filename = &mut engine["wavs"]["mix"]["filename"];
    if filename.as_str() != Some("mix.wav") {
        return Err(invalid("SoundCraft manifest has no verified mix filename"));
    }
    *filename = json!("../mix.wav");
    write_json(&engine_manifest, &engine)?;

    let script = read(&track.script)?;
    if digest(&script)? != snapshot.script() {
        return Err(invalid("script was changed during the build"));
    }
    let script_path = otohane_io::script::Script::archive(&track.script, &script, stage)?;
    fs::write(stage.join(ANALYSIS_FILE), &archive.bytes)?;
    write_json(
        &stage.join("context.json"),
        &json!({
            "schema": "otohane.build-context.v2",
            "project_id": track.project_id,
            "snapshot_sha256": receipt.snapshot_sha256,
            "analysis_id": receipt.analysis_id,
            "status": if receipt.status == Status::Complete { "complete" } else { "draft" },
            "workflow_status": receipt.status,
            "reasons": receipt.reasons,
            "input_diagnostics": receipt.input_diagnostics,
            "config_sha256": snapshot.config().to_hex(),
            "script_sha256": snapshot.script().to_hex(),
            "profile_sha256": snapshot.profile().hash().to_hex(),
            "script": script_path,
            "analysis": ANALYSIS_FILE,
            "edit": super::edit::EDIT_FILE,
        }),
    )?;
    let timeline: Value =
        serde_json::from_slice(&read(&stage.join("timeline.json"))?).or_invalid()?;
    let analysis: Value = serde_json::from_slice(archive.bytes.as_slice()).or_invalid()?;
    let mut observations = analysis["observations"]
        .as_array()
        .cloned()
        .ok_or_else(|| invalid("verified analysis has no observations"))?;
    observations.sort_by_key(|item| item["start"].as_i64());
    write_json(
        &stage.join("program-list.json"),
        &json!({
            "schema": "otohane.program-list.v2",
            "timeline_sha256": receipt.timeline_sha256,
            "program_frames": timeline["program_frames"],
            "source_observations": observations,
            "program_items": timeline["items"],
            "seams": timeline["seams"],
            "se": timeline["se"],
            "resolved_spans": decided,
        }),
    )?;
    write_json(
        &stage.join("se-placements.json"),
        &json!({
            "schema": "otohane.se-placements.v2",
            "timeline_sha256": receipt.timeline_sha256,
            "placements": timeline["se"],
            "stops": se_stops,
        }),
    )?;
    write_json(
        &stage.join("output-check.json"),
        &json!({
            "schema": "otohane.output-check.v2",
            "snapshot_sha256": receipt.snapshot_sha256,
            "timeline_sha256": receipt.timeline_sha256,
            "checks": receipt.checks,
        }),
    )?;
    let alignment = receipt
        .checks
        .get("voice.cutcheck.alignment")
        .ok_or_else(|| invalid("missing cutcheck alignment receipt"))?;
    let script = receipt
        .checks
        .get("voice.cutcheck.script-match")
        .ok_or_else(|| invalid("missing cutcheck transcript receipt"))?;
    let (duplicates, clicks) = match evidence.qc.cutcheck.state() {
        MeasurementState::Measured(metrics) => (Some(&metrics.m2), Some(&metrics.m5)),
        _ => (None, None),
    };
    let observations = |duplicates| {
        alignment
            .findings
            .iter()
            .filter(|finding| {
                finding
                    .id
                    .starts_with("voice.cutcheck.alignment.duplicate-")
                    == duplicates
            })
            .collect::<Vec<_>>()
    };
    write_json(
        &stage.join("cutcheck-result.json"),
        &json!({
            "schema": "otohane.cutcheck-result.v2",
            "timeline_sha256": receipt.timeline_sha256,
            "metrics": {
                "m1": script,
                "source_ctc_boundary": receipt.checks[otohane_render::cutcheck::ctc_boundary::ID],
                "m2": {
                    "state": alignment.state, "reason": alignment.reason,
                    "pcm_sha256": alignment.pcm_sha256, "items": duplicates, "findings": observations(true),
                },
                "m5": {
                    "state": alignment.state, "reason": alignment.reason,
                    "pcm_sha256": alignment.pcm_sha256, "items": clicks, "findings": observations(false),
                },
            },
        }),
    )
}

fn write_json(path: &Path, document: &Value) -> io::Result<()> {
    fs::write(path, serde_json::to_vec_pretty(document).or_invalid()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_cannot_replace_a_recording_used_by_another_track() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path();
        let drafts = root.join("edit/.otohane/drafts");
        fs::create_dir_all(&drafts).unwrap();
        let recording = drafts.join("test_Tr1.wav");
        fs::write(&recording, b"recording").unwrap();
        fs::write(root.join("voice.wav"), b"other track").unwrap();
        fs::write(root.join("script.txt"), "test").unwrap();
        fs::write(
            root.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: test\nscript: script.txt\noutput: edit\naudio: {edit: voice.wav}\ntracks:\n  - id: Tr1\n  - id: Tr2\n    audio: {edit: edit/.otohane/drafts/test_Tr1.wav}\n",
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let rendered = root.join("render.wav");
        fs::write(&rendered, b"new mix").unwrap();
        assert!(replace_draft_mix(&work.output, &work, &work.tracks[0], &rendered).is_err());
        assert_eq!(fs::read(recording).unwrap(), b"recording");
    }
}
