use crate::commands::util::{ensure, InvalidResultExt};
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use crate::commands::util::canonicalize_existing_ancestor;
use otohane_io::{
    analysis,
    build_artifacts::{inspect_build, BuildArtifacts, BuildCheckout},
    filesystem::{publish_directory, replace_file},
    script::Script,
    snapshot::hash_path,
    work::Work,
};
use otohane_plan::decisions::SourceBinding;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::Value;

use super::{
    acceptance,
    build_report::{probe_build_report, BuildReceipt},
    digest,
    edit::{identity, read_ledger, EDIT_FILE},
    invalid, read, ProbeBuild,
};
use crate::{commands::probe::timeline::Timeline, workflow::Status};

mod clips;
mod dropped;
mod mechanical;
pub(super) use mechanical::short_repeats;

use clips::{Clip, Section};
use mechanical::MechanicalChecks;

const MANIFEST: &str = "manifest.json";
const MANIFEST_SCHEMA: &str = "otohane.verify.manifest.v1";
const ANSWERS_SCHEMA: &str = "otohane.verify.answers.v1";
const MIX_RATE: u32 = 48_000;

pub(crate) struct Inputs<'a> {
    pub work: &'a Path,
    pub track: &'a str,
    pub build_report: &'a Path,
    pub edit: Option<&'a Path>,
    pub post_mix_asr: Option<&'a Path>,
    pub answers: Option<&'a Path>,
    pub out: &'a Path,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    work_id: String,
    track_id: String,
    build_id: String,
    mix_sha256: String,
    timeline_sha256: String,
    manifest_sha256: String,
    sample_rate: u32,
    program_frames: i64,
    required_clips: Vec<Clip>,
    sections: Vec<Section>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    dropped_clips: Vec<dropped::DroppedClip>,
    mechanical_checks: MechanicalChecks,
}

impl Manifest {
    fn add_dropped_clips(&mut self, dropped: Vec<dropped::DroppedClip>) {
        for clip in &dropped {
            for line in &clip.non_lexical_lines {
                self.mechanical_checks.bind_non_lexical_drop_energy(
                    &clip.segment_id,
                    line,
                    clip.non_quiet_wait_drop,
                );
            }
            if let Some(required) = clip.required_clip() {
                self.mechanical_checks
                    .warn_non_quiet_drop(&clip.clip_id, &clip.segment_id);
                self.required_clips.push(required);
            }
        }
        self.mechanical_checks.prioritize_post_gain_findings();
        self.dropped_clips = dropped;
    }

    fn listening_digest(&self) -> io::Result<String> {
        let bytes = serde_json::to_vec(&(
            &self.schema,
            &self.work_id,
            &self.track_id,
            &self.build_id,
            &self.mix_sha256,
            &self.timeline_sha256,
            self.sample_rate,
            self.program_frames,
            &self.required_clips,
            &self.sections,
        ))
        .or_invalid()?;
        Ok(digest(&bytes)?.to_hex())
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Answers {
    schema: String,
    build_id: String,
    manifest_sha256: String,
    verdicts: Vec<ClipVerdict>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ClipVerdict {
    clip_id: String,
    verdict: Verdict,
    note: Option<String>,
}

#[derive(Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Pass,
    Fail,
    Review,
}

#[derive(Serialize)]
pub(crate) struct Verification {
    stage: &'static str,
    pub status: Status,
    exit_code: i32,
    manifest: PathBuf,
    build_id: String,
    manifest_sha256: String,
    missing_clip_ids: Vec<String>,
    non_passing_verdicts: Vec<ClipVerdict>,
    mechanical_checks: MechanicalChecks,
}

struct ValidatedAnswers {
    seen: BTreeSet<String>,
    non_passing_verdicts: Vec<ClipVerdict>,
}

fn validate_answers(manifest: &Manifest, answers: Option<&Path>) -> io::Result<ValidatedAnswers> {
    let required: BTreeSet<_> = manifest
        .required_clips
        .iter()
        .map(|clip| clip.clip_id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    let mut non_passing_verdicts = Vec::new();
    if let Some(path) = answers {
        let answers: Answers = load(path)?;
        if answers.schema != ANSWERS_SCHEMA
            || answers.build_id != manifest.build_id
            || answers.manifest_sha256 != manifest.manifest_sha256
        {
            return Err(invalid(
                "聴取回答の schema、build ID、manifest SHA-256 のいずれかが一致しません",
            ));
        }
        for verdict in answers.verdicts {
            let id = &verdict.clip_id;
            ensure!(
                required.contains(id.as_str()),
                format!("未知のクリップ ID {id}")
            );
            ensure!(
                seen.insert(id.clone()),
                format!("クリップ ID が重複しています {id}")
            );
            if verdict.verdict != Verdict::Pass {
                if verdict
                    .note
                    .as_deref()
                    .is_none_or(|note| note.trim().is_empty())
                {
                    return Err(invalid(format!(
                        "{id} の fail / review には note が必要です"
                    )));
                }
                non_passing_verdicts.push(verdict);
            }
        }
    }
    Ok(ValidatedAnswers {
        seen,
        non_passing_verdicts,
    })
}

fn evaluate(manifest: Manifest, answers: ValidatedAnswers, out: &Path) -> Verification {
    let ValidatedAnswers {
        seen,
        non_passing_verdicts,
    } = answers;
    let missing_clip_ids: Vec<_> = manifest
        .required_clips
        .iter()
        .filter(|clip| !seen.contains(&clip.clip_id))
        .map(|clip| clip.clip_id.clone())
        .collect();
    let status = if !missing_clip_ids.is_empty()
        || !non_passing_verdicts.is_empty()
        || manifest.mechanical_checks.blocking
    {
        Status::Incomplete
    } else {
        Status::Complete
    };
    Verification {
        stage: "verify",
        status,
        exit_code: status.exit_code(),
        manifest: out.join(MANIFEST),
        build_id: manifest.build_id,
        manifest_sha256: manifest.manifest_sha256,
        missing_clip_ids,
        non_passing_verdicts,
        mechanical_checks: manifest.mechanical_checks,
    }
}

pub(crate) fn run(input: Inputs<'_>, project_config: &ProjectConfig) -> io::Result<Verification> {
    let _verify =
        otohane_render::build_timing::start(otohane_render::build_timing::TimingStage::Verify);
    let (work_id, project_id, _) = Work::probe_track(input.work, input.track, false)?;
    let report_path = std::env::current_dir()?.join(input.build_report);
    let root = report_path
        .parent()
        .ok_or_else(|| invalid("--build-report には親ディレクトリのあるファイルを指定します"))?;
    let (build, report) = probe_build_report(&report_path)?;
    if report.speakers.is_some() {
        let work = Work::load(input.work)?;
        let track = work
            .tracks
            .iter()
            .find(|t| t.name == input.track)
            .ok_or_else(|| invalid("missing track"))?;
        let verified = super::speaker_qa::verify(root, track)?;
        let script = Script::load(&root.join("script/active/script.yaml"))?;
        if let Some(edit) = input.edit {
            if super::speaker_qa::decision_hash(edit, &script)? != build.decisions_sha256 {
                return Err(invalid("speaker ledger differs from build"));
            }
        }
        let timeline = verified.timeline;
        let physical = otohane_render::physical_qc::verified_mix_peak_findings(
            &root.join("mix.wav"),
            build.mix_sha256,
        )?;
        let mut mechanical_checks =
            mechanical::speakers(&input, &build, &report, &timeline, &script, project_config)?;
        mechanical_checks.blocking |= physical;
        let edit_bytes = read(&root.join(EDIT_FILE))?;
        otohane_persistence::strict_json_loads(&edit_bytes)?;
        let ledgers = otohane_io::edit_v4::decode(&edit_bytes, &script.voice_slots()?)?;
        let mut speaker_drops = BTreeMap::new();
        for (speaker, voice) in &ledgers {
            let count = voice
                .edit()
                .resolved_segments()
                .filter(|(segment, _)| {
                    matches!(
                        segment.kind,
                        otohane_plan::edit_v3::SegmentKindV3::Drop { .. }
                    )
                })
                .count();
            if count > 0 {
                speaker_drops.insert(speaker.clone(), count);
            }
        }
        record_unmeasured_speaker_drops(&mut mechanical_checks, &speaker_drops);
        let (required_clips, sections) = clips::speaker_sections(&timeline)?;
        let out = pack_destination(input.out, Some(root))?;
        let mut manifest = Manifest {
            schema: MANIFEST_SCHEMA.into(),
            work_id,
            track_id: input.track.into(),
            build_id: build.id.to_hex(),
            mix_sha256: build.mix_sha256.to_hex(),
            timeline_sha256: build.timeline_sha256.to_hex(),
            manifest_sha256: String::new(),
            sample_rate: timeline.program_clock,
            program_frames: timeline.program_frames,
            required_clips,
            sections,
            dropped_clips: vec![],
            mechanical_checks,
        };
        let answers = publish_pack(
            &out,
            &root.join("mix.wav"),
            &build,
            &mut manifest,
            &input,
            None,
            dropped::Plan::default(),
        )?;
        return Ok(evaluate(manifest, answers, &out));
    }
    let ledger_mismatch = || {
        invalid(
        "指定の --edit と公開済み edit.json は build が束縛した編集台帳と一致する必要があります",
    )
    };
    let published_edit = root.join(EDIT_FILE);
    let published = if published_edit.is_file() {
        let published = read_ledger(&published_edit)?;
        if identity(&published)? != build.decisions_sha256 {
            return Err(ledger_mismatch());
        }
        Some(published)
    } else {
        None
    };
    let supplied = input.edit.map(read_ledger).transpose()?;
    if supplied
        .as_ref()
        .map(identity)
        .transpose()?
        .is_some_and(|id| id != build.decisions_sha256)
    {
        return Err(if published.is_some() {
            ledger_mismatch()
        } else {
            invalid("指定の --edit が build の編集台帳と一致しません")
        });
    }
    let ledger = supplied.as_ref().or(published.as_ref());
    let project_output = root.parent().ok_or_else(|| {
        invalid("--build-report がある build ディレクトリに親ディレクトリがありません")
    })?;
    match inspect_build(
        project_output,
        build.id,
        BuildCheckout::UncommittedOrUnknown,
    )? {
        BuildArtifacts::Verified(_) => (),
        BuildArtifacts::Conflict(reason) => return Err(invalid(reason)),
        BuildArtifacts::Missing => return Err(invalid("公開済み build が見つかりません")),
    }
    let timeline_bytes = read(&root.join("timeline.json"))?;
    let timeline = Timeline::decode(&timeline_bytes, &build, &project_id)?;
    let (sample_rate, program_frames) = timeline.program_geometry();
    ensure!(
        sample_rate == MIX_RATE,
        "完成音のサンプルレートは 48 kHz が必要です"
    );
    let source = timeline.source_binding(&work_id, input.track)?;
    let analysis_bytes = read(&root.join(analysis::FILE))?;
    let (archived, dialogue_positions, source_asr) =
        analysis::decode_archived_with_dialogue_and_asr(&analysis_bytes, &source)?;
    if report.acceptance.is_some() {
        let published = published
            .as_ref()
            .ok_or_else(|| invalid("所見の受領を検証するには公開済み edit.json が必要です"))?;
        acceptance::verify_saved(&report, published)?;
    }
    let analysis_doc: Value = serde_json::from_slice(&analysis_bytes).or_invalid()?;
    let timeline_doc: Value = serde_json::from_slice(&timeline_bytes).or_invalid()?;
    let program: Value = load(&root.join("program-list.json"))?;
    let placements: Value = load(&root.join("se-placements.json"))?;
    bind_program_views(&timeline_doc, &program, &placements, &build)?;

    let compiled = root.join("script/active/script.yaml");
    let script = Script::load(&if compiled.is_file() {
        compiled
    } else {
        root.join("script.txt")
    })?;
    if analysis_doc["provenance"]["script_revision"] != script.sha256 {
        return Err(invalid("保存した台本が build の解析台本と一致しません"));
    }
    let mut checks = mechanical::run(&input, &build, &report, &timeline, &script, project_config)?;
    let mut dropped_plan = dropped::Plan::default();
    let applied_gain_db = report
        .gain
        .tracks
        .get(input.track)
        .and_then(|track| track.applied_gain_db);
    if let Some(edit) = ledger {
        let dialogue_ranges = crate::commands::map::v3_dialogue_ranges(
            &script,
            &source,
            &archived,
            &dialogue_positions,
            &source_asr,
            project_config,
        )?;
        let mechanical::CheckedDropEvidence {
            audible,
            quiet_floor_dbfs,
            non_lexical_drops,
        } = checks.check_edit(
            mechanical::EditEvidence {
                ledger: edit,
                options: &input,
                source: &source,
                timeline: &timeline,
                program: &program,
                script: &script,
                analysis: &analysis_doc,
                marker: archived.marker,
                dialogue_ranges,
                dialogue_positions: &dialogue_positions,
                source_asr: &source_asr,
                clip_ranges: report.edit_clip_ranges,
                recorded_proofs: &report.drop_proofs,
            },
            project_config,
        )?;
        if let Some(applied_gain_db) = applied_gain_db {
            dropped_plan = dropped::plan(
                edit,
                &audible,
                &timeline,
                applied_gain_db,
                quiet_floor_dbfs,
                &non_lexical_drops,
                published.is_some(),
            )?;
        } else if edit.resolved_segments().any(|(segment, _)| {
            matches!(
                segment.kind,
                otohane_plan::edit_v3::SegmentKindV3::Drop { .. }
            )
        }) {
            checks.missing_drop_gain();
        }
    }
    let out = pack_destination(input.out, Some(root))?;
    let (required_clips, sections) = clips::plan(&timeline, &placements, &script)?;
    let mut manifest = Manifest {
        schema: MANIFEST_SCHEMA.into(),
        work_id,
        track_id: input.track.into(),
        build_id: build.id.to_hex(),
        mix_sha256: build.mix_sha256.to_hex(),
        timeline_sha256: build.timeline_sha256.to_hex(),
        manifest_sha256: String::new(),
        sample_rate,
        program_frames,
        required_clips,
        sections,
        dropped_clips: Vec::new(),
        mechanical_checks: checks,
    };
    let answers = publish_pack(
        &out,
        &root.join("mix.wav"),
        &build,
        &mut manifest,
        &input,
        Some(&source),
        dropped_plan,
    )?;
    Ok(evaluate(manifest, answers, &out))
}

fn bind_program_views(
    timeline: &Value,
    program: &Value,
    placement: &Value,
    build: &ProbeBuild,
) -> io::Result<()> {
    let timeline_sha = build.timeline_sha256.to_hex();
    if program["schema"] != "otohane.program-list.v2"
        || placement["schema"] != "otohane.se-placements.v2"
        || program["timeline_sha256"] != timeline_sha
        || placement["timeline_sha256"] != timeline_sha
        || program["program_frames"] != timeline["program_frames"]
        || program["program_items"] != timeline["items"]
        || program["seams"] != timeline["seams"]
        || program["se"] != timeline["se"]
        || placement["placements"] != timeline["se"]
    {
        return Err(invalid(
            "program-list.json または se-placements.json が build の timeline と一致しません",
        ));
    }
    Ok(())
}

pub(super) fn pack_destination(out: &Path, build_root: Option<&Path>) -> io::Result<PathBuf> {
    let out = std::env::current_dir()?.join(out);
    let name = out
        .file_name()
        .ok_or_else(|| invalid("--out にはディレクトリ名が必要です"))?;
    let parent = out
        .parent()
        .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    let build_root = build_root.map(Path::canonicalize).transpose()?;
    let outside = |path: &Path| {
        if build_root
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
        {
            return Err(invalid("--out は公開 build ディレクトリの外に指定します"));
        }
        Ok(())
    };
    let (_, existing) = canonicalize_existing_ancestor(parent, |path| {
        path.is_dir().then(|| path.canonicalize()).transpose()
    })?
    .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    outside(&existing)?;
    fs::create_dir_all(parent)?;
    let out = parent.canonicalize()?.join(name);
    outside(&out)?;
    Ok(out)
}

fn publish_pack(
    out: &Path,
    mix: &Path,
    build: &ProbeBuild,
    manifest: &mut Manifest,
    input: &Inputs<'_>,
    source: Option<&SourceBinding>,
    dropped_plan: dropped::Plan,
) -> io::Result<ValidatedAnswers> {
    let _publish = otohane_render::build_timing::start(
        otohane_render::build_timing::TimingStage::PublishVerify,
    );
    let parent = out
        .parent()
        .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    let manifest_path = out.join(MANIFEST);
    let directory = match fs::symlink_metadata(out) {
        Ok(metadata) if metadata.is_dir() && fs::read_dir(out)?.next().is_none() => None,
        Ok(metadata) if metadata.is_dir() => Some(otohane_persistence::lock_directory(out)?),
        Ok(_) => return Err(invalid("--out はディレクトリである必要があります")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error),
    };
    match directory {
        None => {
            let staging = tempfile::tempdir_in(parent)?;
            let staged = staging.path().join("pack");
            let mut answers = None;
            publish_directory(&staged, |stage| {
                for dir in ["seams", "se", "sections"] {
                    fs::create_dir(stage.join(dir))?;
                }
                clips::read_mix(mix, build, manifest, |reader, clip| {
                    clips::cut(reader, clip, Some(&stage.join(&clip.wav)))
                })?;
                if let Some(source) = source {
                    let (clips, pending) =
                        dropped::prepare(stage, input, source, dropped_plan, None)?;
                    manifest.add_dropped_clips(clips);
                    pending.publish(stage)?;
                }
                manifest.manifest_sha256 = manifest.listening_digest()?;
                answers = Some(validate_answers(manifest, input.answers)?);
                serde_json::to_writer_pretty(fs::File::create_new(stage.join(MANIFEST))?, manifest)
                    .or_invalid()
            })?;
            #[cfg(windows)]
            if out.exists() {
                fs::remove_dir(out)?;
            }
            otohane_foundation::platform::rename(staged, out)?;
            answers.ok_or_else(|| invalid("missing verification answers state"))
        }
        Some(_directory) => {
            let previous: Manifest = load(&manifest_path)?;
            if previous.schema != MANIFEST_SCHEMA || previous.build_id != manifest.build_id {
                return Err(invalid("--out には別の検証パックがあります"));
            }
            if previous.listening_digest()? != previous.manifest_sha256 {
                return Err(listening_index_changed());
            }
            clips::read_mix(mix, build, manifest, |reader, clip| {
                let expected = clips::cut(reader, clip, None)?;
                if hash_path(&out.join(&clip.wav))?.to_hex() != expected {
                    return Err(invalid(format!(
                        "クリップが完成音と一致しません {}",
                        clip.clip_id
                    )));
                }
                Ok(expected)
            })?;
            let pending = if let Some(source) = source {
                let (clips, pending) =
                    dropped::prepare(out, input, source, dropped_plan, Some(&previous))?;
                manifest.add_dropped_clips(clips);
                pending
            } else {
                dropped::PendingClips::default()
            };
            manifest.manifest_sha256 = manifest.listening_digest()?;
            if previous.manifest_sha256 != manifest.manifest_sha256 {
                return Err(listening_index_changed());
            }
            manifest
                .mechanical_checks
                .bind_previous_asr(previous.mechanical_checks)?;
            let answers = validate_answers(manifest, input.answers)?;
            pending.publish(out)?;
            replace_file(&manifest_path, parent, |file| {
                serde_json::to_writer_pretty(file, manifest).or_invalid()
            })?;
            Ok(answers)
        }
    }
}

fn listening_index_changed() -> io::Error {
    invalid("--out の聴取索引が現在の build と一致しません。別の --out を指定します")
}

fn record_unmeasured_speaker_drops(
    checks: &mut MechanicalChecks,
    speaker_drops: &BTreeMap<String, usize>,
) {
    if speaker_drops.is_empty() {
        return;
    }
    checks.blocking = true;
    checks.warnings.push(serde_json::json!({
        "kind": "dropped_clips",
        "state": "unmeasured",
        "reason": "multi_speaker_dropped_clips_unmeasured",
        "speakers": speaker_drops,
    }));
}

fn load<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&read(path)?)
        .map_err(|error| invalid(format!("{}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_speaker_drops_fail_closed_when_unmeasured() {
        let base = serde_json::json!({
            "blocking": false,
            "build_status": "complete",
            "post_mix_asr": {
                "state": "measured",
                "sha256": null,
                "segment_count": 0,
                "findings": []
            },
            "script_duplicate": {
                "state": "measured",
                "findings": []
            },
            "edit_findings": [],
            "performance_attributions": {},
            "warnings": []
        });
        let mut checks: MechanicalChecks = serde_json::from_value(base).unwrap();
        record_unmeasured_speaker_drops(&mut checks, &BTreeMap::new());
        assert!(!checks.blocking);

        let drops = BTreeMap::from([("a".to_owned(), 2usize)]);
        record_unmeasured_speaker_drops(&mut checks, &drops);
        assert!(checks.blocking);
        let serialized = serde_json::to_value(&checks).unwrap();
        assert_eq!(serialized["warnings"].as_array().unwrap().len(), 1);
        assert_eq!(serialized["warnings"][0]["kind"], "dropped_clips");
        assert_eq!(serialized["warnings"][0]["state"], "unmeasured");
        assert_eq!(serialized["warnings"][0]["speakers"]["a"], 2);
    }
}
