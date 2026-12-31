use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::{
    build_artifacts::{publish_build, BuildCheckout, BuildId, BuildInputs, BuildPublication},
    work::{ContinuousSeOnset, PreparationContext, PreparedTrack, Work},
};
use otohane_plan::{
    decisions::Id,
    edit::GainReference,
    edit_v3::{DropProof, EditLedgerV3, ReadyEditLedgerV3},
    measurement::{MeasurementResult, MeasurementState},
    snapshot::ContentHash,
    timeline::TimelineIr,
};
use otohane_render::build_cache::sha256_json;
use otohane_render::{
    build_cache::RenderCacheContext,
    cutcheck::script_review::ScriptReview,
    program::SE_TRANSITION_IN_SILENCE,
    voice_build::{
        render_with_work_and_qc_with_runtime, BuildStage, VoiceBuildError, VoiceBuildEvidence,
        VoiceBuildRuntime, VoiceQcInputs,
    },
};

use super::{
    acceptance,
    analysis::LoadedAnalysis,
    build_report::{restore_report, BuildReceipt, EXECUTABLE_FILE, REPORT_DIGEST, REPORT_FILE},
    checks::{check_receipts, erase, erase_with_findings, required_measurements},
    digest,
    edit::{self, DropEnergyCheck, EDIT_FILE},
    identity::{build_decisions_binding, drop_proof_contract, script_match_contract},
    post_build, publication,
    script_match::{script_match_inputs, script_match_takes},
    se_program::{self, PlannedSe},
    verification::{PreparedPublication, PublicationContext, PublicationInputs},
    work_gain::{GainReceipt, PassCache},
    ExecutableIdentity, VoicePassError, VoicePassOptions, VoicePassOutcome,
};
use crate::workflow::{self, BuildFailure, BuildOutput, OutcomeReason, Status, WorkflowError};

pub fn finish_edit(
    track: &PreparedTrack,
    root: &Path,
    id: ContentHash,
    ready: &ReadyEditLedgerV3,
    options: VoicePassOptions<'_>,
    warnings: Vec<workflow::OutcomeReason>,
) -> Result<VoicePassOutcome, VoicePassError> {
    finish_edit_with_drop_energy_cached(
        PublicationInputs {
            track,
            root,
            id,
            options,
            context: &PreparationContext::new(None),
            cache: &PassCache::default(),
        },
        ready,
        warnings,
        None,
        BuildDestination::Published { staging: None },
    )
}

#[derive(Clone, Copy)]
pub(crate) enum BuildDestination<'a> {
    Draft,
    Published { staging: Option<&'a Path> },
}

pub(crate) fn finish_edit_with_drop_energy_cached(
    mut inputs: PublicationInputs<'_>,
    ready: &ReadyEditLedgerV3,
    warnings: Vec<workflow::OutcomeReason>,
    drop_energy: Option<&DropEnergyCheck>,
    destination: BuildDestination<'_>,
) -> Result<VoicePassOutcome, VoicePassError> {
    let _timing = otohane_render::build_timing::install();
    let PublicationInputs {
        track,
        context,
        cache,
        ..
    } = inputs;
    let snapshot = &track.snapshot;
    let PreparedPublication {
        work,
        archived,
        executable,
        program,
        gain,
        frozen_gain_reference,
    } = PreparedPublication::load(&inputs, ready, true)?;
    let archived = &archived;
    let mut warnings = warnings;
    if let Some(outcome) = edit::stop_on_non_quiet_drop(drop_energy, &work, snapshot, &gain)? {
        if matches!(destination, BuildDestination::Published { .. }) {
            return Ok(outcome);
        }
        warnings.extend(outcome.reasons);
    }
    if matches!(destination, BuildDestination::Published { .. })
        && executable.checkout() == BuildCheckout::VerifiedClean
        && inputs.options.referrals.is_empty()
    {
        let publication = PublicationContext::new(
            track,
            &work,
            archived,
            &inputs.options,
            &program,
            &gain,
            &executable,
        )?;
        if let Some(outcome) = publication.reuse(ready)? {
            if let Some(reference) = frozen_gain_reference {
                let definition = publication::track_in_work(&work, snapshot)?;
                let staging = match destination {
                    BuildDestination::Published { staging } => staging,
                    BuildDestination::Draft => None,
                };
                stage_or_persist_gain_reference(
                    staging,
                    inputs.options.output,
                    work.state_dir_name(),
                    &definition.project_id,
                    &reference,
                )?;
            }
            cache.retained_measurements.persist();
            return Ok(outcome);
        }
    }
    let rendered = render_voice_pass(
        track,
        &work,
        archived,
        ready,
        &mut inputs.options,
        program,
        gain,
    )
    .map_err(workflow::build_error)
    .map_err(VoicePassError::Workflow)?;
    let mut checked = workflow::check_rendered_output(
        snapshot,
        &required_measurements(&inputs.options)?,
        rendered,
    )
    .map_err(VoicePassError::Workflow)?;
    checked.1.extend(warnings);
    let definition = publication::track_in_work(&work, snapshot)?;
    context.verify_track_audio(definition, snapshot)?;
    context.verify_se_assets(track)?;
    let published = publish_voice_pass(
        &inputs,
        &work,
        archived,
        ready.ledger(),
        executable,
        checked,
        frozen_gain_reference,
        destination,
    )
    .map_err(|error| match error {
        VoicePassError::Io(error) => VoicePassError::Publication(error),
        other => other,
    })?;
    if matches!(destination, BuildDestination::Published { .. }) {
        cache.retained_measurements.persist();
    }
    Ok(published)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Publication receives independent prepared context, verified render outputs, optional gain reference and destination"
)]
fn publish_voice_pass(
    input: &PublicationInputs<'_>,
    work: &Work,
    archive: &LoadedAnalysis,
    active: &EditLedgerV3,
    executable: ExecutableIdentity,
    (status, reasons, staged): (Status, Vec<OutcomeReason>, Staged),
    frozen_gain_reference: Option<GainReference>,
    destination: BuildDestination<'_>,
) -> Result<VoicePassOutcome, VoicePassError> {
    let _stage = otohane_render::build_timing::start(
        otohane_render::build_timing::TimingStage::PublishReport,
    );
    let PublicationInputs { track, options, .. } = input;
    let mut result = VoicePassOutcome {
        status,
        reasons,
        build_id: None,
        artifact: None,
        draft_mix_sha256: None,
    };
    let snapshot = &track.snapshot;
    let script = &track.script;
    let definition = publication::track_in_work(work, snapshot)?;
    let output = options.output.join(&definition.project_id);
    let analysis_id = archive.analysis_id;
    let evidence = &staged.evidence;
    let renderer =
        ContentHash::parse_hex(&evidence.soundcraft.soundcraft.binary_sha256).or_invalid()?;
    let track_decisions =
        otohane_io::work::load_track_decisions(options.work_root, &definition.name)?;
    let active = otohane_io::edit_v3::merge_track_decisions_heard_lines(
        active.clone(),
        track_decisions.as_ref(),
    )?;
    let decisions_hash = edit::identity(&active)?;
    let contract = script_match_contract(
        options.script_match.as_ref(),
        match evidence.qc.cutcheck_script.state() {
            MeasurementState::Unmeasured { reason } => Some(reason),
            _ => None,
        },
    )?;
    let contract = drop_proof_contract(contract, &staged.drop_proofs)?;
    let contract = qc_policy_contract(contract, work)?;
    let id = BuildId::from_inputs_bound_to_decisions(
        BuildInputs {
            snapshot: snapshot.identity(),
            timeline: evidence.timeline_sha256,
            renderer,
            product_code_sha: ExecutableIdentity::product_code_sha(),
            check_contract: contract,
        },
        analysis_id,
        build_decisions_binding(decisions_hash, &staged.gain, track.build_settings_sha256)?,
    );
    let checks = check_receipts(&evidence.qc, &staged.script_reviews, &staged.se_notes);
    let inspection = post_build::measured(
        post_build::InspectionContext {
            snapshot: Some(snapshot),
            coverage: archive.coverage.as_ref(),
            script: Some(script),
            reasons: &result.reasons,
            diagnostics: &staged.input_diagnostics,
        },
        post_build::RenderEvidence {
            ir: &staged.ir,
            checks: &checks,
            decisions: decisions_hash,
            timeline: evidence.timeline_sha256,
        },
    );
    let checkout = executable.checkout();
    let receipt = BuildReceipt {
        speakers: None,
        build_id: id.to_hex(),
        snapshot_sha256: snapshot.identity().to_hex(),
        analysis_id: analysis_id.to_hex(),
        timeline_sha256: evidence.timeline_sha256.to_hex(),
        decisions_sha256: decisions_hash.to_hex(),
        build_settings_sha256: Some(track.build_settings_sha256.to_hex()),
        executable: Some(executable),
        gain: staged.gain,
        status: result.status,
        reasons: result.reasons,
        checks,
        se_projection: evidence
            .se_report
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .or_invalid()?,
        acceptance: None,
        report_sha256: None,
        input_diagnostics: staged.input_diagnostics,
        omitted_lines: active.omitted_lines().to_vec(),
        edit_clip_ranges: staged.edit_clip_ranges,
        drop_proofs: staged
            .drop_proofs
            .iter()
            .map(|(id, proof)| (id.as_str().to_owned(), *proof))
            .collect(),
        acceptance_inspection: Some(inspection),
        output_wav_sha256: evidence
            .soundcraft
            .wavs
            .iter()
            .map(|(bus, wave)| (bus.clone(), wave.wav_sha256.clone()))
            .collect(),
    };
    let verdict = acceptance::evaluate_with_decisions(&active, track_decisions.as_ref(), &receipt)
        .map_err(|error| VoicePassError::Workflow(WorkflowError::Decision(error)))?;
    if let Some(verdict) = &verdict {
        result.status = verdict.status;
        result.reasons = verdict.reasons.clone();
    } else {
        result.reasons = receipt.reasons.clone();
    }
    let BuildDestination::Published { staging } = destination else {
        let mix_sha256 = receipt
            .output_wav_sha256
            .get("mix")
            .ok_or_else(|| invalid("missing draft mix identity"))?;
        result.artifact = Some(publication::replace_draft_mix(
            options.output,
            work,
            definition,
            &staged.path.join("soundcraft/mix.wav"),
        )?);
        result.draft_mix_sha256 = Some(mix_sha256.clone());
        return Ok(result);
    };
    let report = serde_json::to_vec_pretty(&receipt).or_invalid()?;
    let seal = digest(&report)?.to_hex();
    let edit_bytes = edit::encode(&active)?;
    let publication_output = match staging {
        Some(root) if !output.join(id.to_hex()).exists() => root.join(&definition.project_id),
        _ => output.clone(),
    };
    let publication = publish_build(&publication_output, id, checkout, |stage| {
        for entry in fs::read_dir(&staged.path)? {
            let entry = entry?;
            fs::rename(entry.path(), stage.join(entry.file_name()))?;
        }
        fs::write(stage.join(EDIT_FILE), &edit_bytes)?;
        publication::write_public_views(
            stage,
            definition,
            snapshot,
            &archive.analysis,
            &receipt,
            &staged.resolved_edits,
            &staged.se_stops,
            evidence,
        )?;
        fs::write(stage.join(REPORT_FILE), &report)?;
        fs::write(
            stage.join(EXECUTABLE_FILE),
            serde_json::to_vec_pretty(&receipt.executable).or_invalid()?,
        )?;
        fs::write(stage.join(REPORT_DIGEST), &seal)
    })?;
    let (path, active_seal) = match publication {
        BuildPublication::Published { path } => (path, seal.into_bytes()),
        BuildPublication::Reused(existing) => {
            for (bus, wave) in &evidence.soundcraft.wavs {
                let relative = publication::wav_path(bus);
                if existing.file_sha256(&relative) != Some(wave.wav_sha256.as_str()) {
                    return Err(invalid("published render differs from newly measured WAV").into());
                }
            }
            if edit::identity(&edit::read_ledger(&existing.path.join(EDIT_FILE))?)?
                != decisions_hash
            {
                return Err(invalid("published build has different decision choices").into());
            }
            let existing_seal = restore_report(&existing.path, &report)?;
            (existing.path, existing_seal)
        }
    };
    acceptance::publish(&path, verdict.as_ref(), &active_seal)?;
    if let Some(reference) = frozen_gain_reference {
        stage_or_persist_gain_reference(
            staging,
            options.output,
            work.state_dir_name(),
            &definition.project_id,
            &reference,
        )?;
    }
    result.build_id = Some(id);
    result.artifact = Some(path);
    Ok(result)
}

pub(super) fn qc_policy_contract(existing: ContentHash, work: &Work) -> io::Result<ContentHash> {
    let raw = work.resolved_settings.qc.local_voice_diff_lu;
    let limit = if raw == 0.0 { 0.0 } else { raw };
    digest(
        &serde_json::to_vec(&("otohane.qc-policy.v1", existing.to_hex(), limit.to_bits()))
            .or_invalid()?,
    )
}

pub(super) fn stage_or_persist_gain_reference(
    staging: Option<&Path>,
    output: &Path,
    state_dir_name: &str,
    project_id: &str,
    reference: &GainReference,
) -> Result<(), VoicePassError> {
    if let Some(staging_root) = staging {
        let staged_path = staging_root.join(format!("gain-reference-{project_id}.json"));
        match otohane_io::work::save_gain_reference(&staged_path, reference) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let existing = otohane_io::work::load_gain_reference(&staged_path)?;
                if existing.as_ref() == Some(reference) {
                    Ok(())
                } else {
                    Err(VoicePassError::Publication(error))
                }
            }
            Err(error) => Err(VoicePassError::Publication(error)),
        }
    } else {
        let ref_path = output.join(state_dir_name).join("gain-reference.json");
        super::speaker_qa::persist_gain_reference(&ref_path, reference)
    }
}

struct Staged {
    _scratch: tempfile::TempDir,
    path: PathBuf,
    evidence: VoiceBuildEvidence,
    ir: TimelineIr,
    gain: GainReceipt,
    resolved_edits: Vec<publication::ResolvedEdit>,
    se_stops: Vec<se_program::SeStopReceipt>,
    input_diagnostics: Vec<se_program::InputDiagnostic>,
    edit_clip_ranges: Option<crate::commands::map::ClipFrameRanges>,
    drop_proofs: BTreeMap<Id, DropProof>,
    se_notes: Vec<MeasurementResult<serde_json::Value>>,
    script_reviews: MeasurementResult<Vec<ScriptReview>>,
}

fn plan_failure(error: VoiceBuildError) -> BuildFailure<VoiceBuildError> {
    match error {
        VoiceBuildError::NotRun(_) => BuildFailure::NotRun(error),
        VoiceBuildError::Stopped { .. } => BuildFailure::Stopped(error),
    }
}

fn render_voice_pass(
    track: &PreparedTrack,
    work: &Work,
    archived: &LoadedAnalysis,
    edit: &ReadyEditLedgerV3,
    options: &mut VoicePassOptions<'_>,
    program: PlannedSe,
    gain: GainReceipt,
) -> Result<BuildOutput<Staged>, BuildFailure<VoiceBuildError>> {
    let not_run = |error| BuildFailure::NotRun(VoiceBuildError::NotRun(error));
    fs::create_dir_all(options.output).map_err(not_run)?;
    let scratch = tempfile::Builder::new()
        .prefix(".otohane-voice-pass-")
        .tempdir_in(options.output)
        .map_err(not_run)?;
    let path = scratch.path().join("voice");
    let takes = script_match_takes(options, track, edit, &archived.analysis).map_err(not_run)?;
    let script_match = script_match_inputs(options, &track.script, &takes, &archived.analysis);
    let pairs = archived
        .dialogue_gaps
        .as_ref()
        .map(|data| data.pairs(&program.ir))
        .transpose()
        .map_err(not_run)?;
    let dialogue = archived
        .dialogue_gaps
        .as_ref()
        .zip(pairs.as_ref())
        .map(|(data, pairs)| data.evidence(pairs));
    let track_decisions = otohane_io::work::load_track_decisions(
        options.work_root,
        track.snapshot.source_binding().track_id().as_str(),
    )
    .map_err(not_run)?;
    let merged_ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
        edit.ledger().clone(),
        track_decisions.as_ref(),
    )
    .map_err(not_run)?;
    let edit_sha256 = edit::identity(&merged_ledger).map_err(not_run)?.to_hex();
    let pause = match (
        work.resolved_settings.editing.pause.min_s,
        work.resolved_settings.editing.pause.max_s,
    ) {
        (Some(min_s), Some(max_s)) => Some((min_s, max_s)),
        _ => work
            .discontinuous_pause_s
            .map(|bounds| (bounds.min_s, bounds.max_s)),
    };
    let labels = track.labels.as_ref().map(|labels| labels.sha256.to_hex());
    let voice_input_sha256 = voice_input_identity_with_fade(
        &edit_sha256,
        pause,
        labels.as_deref(),
        work.resolved_settings.editing.fade,
    )
    .map_err(not_run)?;
    let runtime = VoiceBuildRuntime {
        cache: RenderCacheContext {
            voice_input_sha256: Some(voice_input_sha256),
        },
    };
    let evidence = render_with_work_and_qc_with_runtime(
        track,
        &program.ir,
        work,
        options.soundcraft_binary,
        &path,
        script_match,
        VoiceQcInputs {
            dialogue: dialogue.as_ref(),
            ledger: Some(&merged_ledger),
        },
        Some(&runtime),
    )
    .map_err(plan_failure)?;
    let quality_failure = |source| {
        BuildFailure::Stopped(VoiceBuildError::Stopped {
            stage: BuildStage::Quality,
            source,
        })
    };
    let resolved = edit::ledger_spans(edit.ledger()).expect("validated ready ledger");
    let (script_reviews, se_notes) =
        super::checks::review_edit(track, archived, &resolved, &program, &gain, &evidence.qc)
            .map_err(quality_failure)?;
    let qc = &evidence.qc;
    let measurements = qc
        .physical
        .iter()
        .map(erase)
        .chain(qc.seams.iter().map(erase))
        .chain(qc.fade_choices.iter().map(erase))
        .chain(qc.seam_gaps.iter().map(erase))
        .chain([erase(&qc.cutcheck), erase(&qc.cutcheck_script)])
        .chain(qc.attenuation.iter().map(erase))
        .chain(qc.onsets.iter().map(erase))
        .chain(qc.se_levels.iter().map(|result| {
            erase_with_findings(result, |finding| {
                track.continuous_se_onset == ContinuousSeOnset::RequireVoiceOverlap
                    || finding.id().as_str().rsplit('.').next() != Some(SE_TRANSITION_IN_SILENCE)
            })
        }))
        .chain(qc.dialogue_gaps.iter().map(erase))
        .chain(se_notes.iter().map(erase))
        .chain([erase(&script_reviews)])
        .collect::<io::Result<_>>()
        .map_err(|source| {
            BuildFailure::Stopped(VoiceBuildError::Stopped {
                stage: BuildStage::Quality,
                source,
            })
        })?;
    let referrals = std::mem::take(&mut options.referrals);
    Ok(BuildOutput {
        artifact: Staged {
            _scratch: scratch,
            path,
            evidence,
            ir: program.ir,
            gain,
            resolved_edits: publication::resolved_edits(&resolved),
            se_stops: program.stops,
            input_diagnostics: program.diagnostics,
            edit_clip_ranges: edit.known_clips().map(|clips| {
                clips
                    .iter()
                    .map(|(id, ranges)| {
                        (
                            id.clone(),
                            ranges
                                .iter()
                                .map(|range| [range.start().value(), range.end().value()])
                                .collect(),
                        )
                    })
                    .collect()
            }),
            drop_proofs: edit.drop_proofs().clone(),
            se_notes,
            script_reviews,
        },
        measurements,
        referrals,
    })
}

fn voice_input_identity_with_fade(
    edit_sha256: &str,
    pause: Option<(f64, f64)>,
    labels: Option<&str>,
    fade: otohane_foundation::config::FadeParams,
) -> io::Result<String> {
    sha256_json(&serde_json::json!({
        "schema":"otohane.voice-build-inputs.v2",
        "edit_sha256":edit_sha256,
        "discontinuous_pause_s":pause.map(|(min, max)| serde_json::json!({
            "min_s_bits":min.to_bits(),
            "max_s_bits":max.to_bits(),
        })),
        "fade_ms_bits":[
            fade.cut_in_ms.to_bits(),
            fade.cut_out_ms.to_bits(),
            fade.quiet_crossfade_ms.to_bits(),
            fade.nondialogue_crossfade_ms.to_bits(),
            fade.sounding_crossfade_ms.to_bits(),
        ],
        "se_labels_sha256":labels,
    }))
}

#[cfg(test)]
mod tests {
    use super::voice_input_identity_with_fade;
    use otohane_foundation::config::FadeParams;

    #[test]
    fn voice_input_identity_covers_the_edit_pause_fade_and_labels() {
        let fade = FadeParams::default();
        let base = voice_input_identity_with_fade("edit-a", Some((0.3, 0.5)), Some("labels"), fade)
            .unwrap();
        assert_eq!(
            base,
            voice_input_identity_with_fade("edit-a", Some((0.3, 0.5)), Some("labels"), fade)
                .unwrap()
        );
        let mut alt_fade = fade;
        alt_fade.cut_in_ms += 1.0;
        for changed in [
            voice_input_identity_with_fade("edit-b", Some((0.3, 0.5)), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", Some((0.3001, 0.5)), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", Some((0.3, 0.5001)), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", None, Some("labels"), fade).unwrap(),
            voice_input_identity_with_fade("edit-a", Some((0.3, 0.5)), Some("other"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", Some((0.3, 0.5)), None, fade).unwrap(),
            voice_input_identity_with_fade("edit-a", Some((0.3, 0.5)), Some("labels"), alt_fade)
                .unwrap(),
        ] {
            assert_ne!(base, changed);
        }
    }

    #[test]
    fn qc_policy_contract_changes_with_local_voice_diff_lu_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Tr1.txt"), "こんにちは\n").unwrap();
        std::fs::write(root.join("Tr1.wav"), b"").unwrap();
        let write_work = |qc: &str| {
            std::fs::write(
                root.join("otohane.yaml"),
                format!(
                    "schema: otohane.work.v1\nwork_id: demo\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\ntracks: [Tr1]\n{qc}"
                ),
            )
            .unwrap();
            otohane_io::work::Work::load(root).unwrap()
        };
        let base_work = write_work("qc: { local_voice_diff_lu: 6.0 }\n");
        let tighter_work = write_work("qc: { local_voice_diff_lu: 2.0 }\n");
        assert_eq!(
            base_work.stage_hashes.build,
            tighter_work.stage_hashes.build
        );
        let seed = otohane_plan::snapshot::ContentHash::from([7; 32]);
        let base_contract = super::qc_policy_contract(seed, &base_work).unwrap();
        let tighter_contract = super::qc_policy_contract(seed, &tighter_work).unwrap();
        assert_ne!(base_contract, tighter_contract);
    }
}
