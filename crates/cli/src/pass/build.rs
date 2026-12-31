use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use otohane_foundation::config::ContinuousSeOnset;
use otohane_io::{
    build_artifacts::{publish_build, BuildCheckout, BuildId, BuildPublication},
    work::{PauseBoundsConfig, PreparedTrack, Track, Work},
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
    edit::{self, DropEnergyCheck, EDIT_FILE},
    gain_reference,
    identity::{script_match_contract, VoiceBuildIdentity},
    post_build, publication,
    script_match::{script_match_inputs, script_match_takes},
    se_program::{self, PlannedSe},
    verification::{PreparedPublication, PublicationContext, PublicationInputs},
    work_gain::{GainReceipt, GainReferencePolicy},
    ExecutableIdentity, VoicePassError, VoicePassOptions, VoicePassOutcome,
};
use crate::workflow::{self, BuildOutput, OutcomeReason, Status};

#[derive(Clone, Copy)]
pub enum BuildDestination<'a> {
    Draft,
    Published { staging: Option<&'a Path> },
}

pub fn finish_edit(
    mut inputs: PublicationInputs<'_>,
    ready: &ReadyEditLedgerV3,
    mut warnings: Vec<OutcomeReason>,
    drop_energy: Option<&DropEnergyCheck>,
    destination: BuildDestination<'_>,
) -> Result<VoicePassOutcome, VoicePassError> {
    let _timing = otohane_render::build_timing::install();
    let track = inputs.track;
    let snapshot = &track.snapshot;
    let prepared = PreparedPublication::load(&inputs, ready, GainReferencePolicy::FreezeIfMissing)?;
    let non_quiet_drops =
        edit::non_quiet_drop_reasons(drop_energy, &prepared.work, snapshot, &prepared.gain)?;
    if let BuildDestination::Published { staging } = destination {
        if !non_quiet_drops.is_empty() {
            return Ok(VoicePassOutcome::incomplete(non_quiet_drops));
        }
        if prepared.executable.checkout() == BuildCheckout::VerifiedClean
            && inputs.options.referrals.is_empty()
        {
            let publication = PublicationContext::new(&inputs, &prepared)?;
            if let Some(outcome) = publication.reuse(ready)? {
                if let Some(reference) = &prepared.frozen_gain_reference {
                    gain_reference::stage_or_persist(
                        staging,
                        inputs.options.output,
                        &publication.definition.project_id,
                        reference,
                    )?;
                }
                inputs.cache.retained_measurements.persist();
                return Ok(outcome);
            }
        }
    }
    warnings.extend(non_quiet_drops);
    let PreparedPublication {
        work,
        archived,
        executable,
        program,
        gain,
        frozen_gain_reference,
    } = prepared;
    let rendered = render_voice_pass(
        track,
        &work,
        &archived,
        ready,
        &mut inputs.options,
        program,
        gain,
    )?;
    let (status, mut reasons, staged) = workflow::check_rendered_output(
        snapshot,
        &required_measurements(&inputs.options)?,
        rendered,
    )
    .map_err(VoicePassError::Workflow)?;
    reasons.extend(warnings);
    let definition = publication::track_in_work(&work, snapshot)?;
    inputs.context.verify_track_audio(definition, snapshot)?;
    inputs.context.verify_se_assets(track)?;
    let delivery = Delivery {
        track,
        options: &inputs.options,
        work: &work,
        archived: &archived,
        definition,
    };
    let outcome = {
        let _stage = otohane_render::build_timing::start(
            otohane_render::build_timing::TimingStage::PublishReport,
        );
        delivery
            .measure(ready.ledger(), executable, (status, reasons, staged))
            .and_then(|build| match destination {
                BuildDestination::Draft => delivery.replace_draft(&build),
                BuildDestination::Published { staging } => {
                    delivery.publish(&build, staging, frozen_gain_reference.as_ref())
                }
            })
    }
    .map_err(|error| match error {
        VoicePassError::Io(error) => VoicePassError::Publication(error),
        other => other,
    })?;
    if matches!(destination, BuildDestination::Published { .. }) {
        inputs.cache.retained_measurements.persist();
    }
    Ok(outcome)
}

struct Delivery<'a> {
    track: &'a PreparedTrack,
    options: &'a VoicePassOptions<'a>,
    work: &'a Work,
    archived: &'a LoadedAnalysis,
    definition: &'a Track,
}

struct MeasuredBuild {
    id: BuildId,
    checkout: BuildCheckout,
    decisions: ContentHash,
    ledger: EditLedgerV3,
    receipt: BuildReceipt,
    verdict: Option<acceptance::Verdict>,
    files: StagedFiles,
}

impl MeasuredBuild {
    fn outcome(&self, artifact: PathBuf) -> VoicePassOutcome {
        let (status, reasons) = match &self.verdict {
            Some(verdict) => (verdict.status, &verdict.reasons),
            None => (self.receipt.status, &self.receipt.reasons),
        };
        VoicePassOutcome {
            status,
            reasons: reasons.clone(),
            build_id: None,
            artifact: Some(artifact),
            draft_mix_sha256: None,
        }
    }
}

impl Delivery<'_> {
    fn measure(
        &self,
        ledger: &EditLedgerV3,
        executable: ExecutableIdentity,
        (status, reasons, staged): (Status, Vec<OutcomeReason>, Staged),
    ) -> Result<MeasuredBuild, VoicePassError> {
        let Self {
            track,
            options,
            work,
            archived,
            definition,
        } = self;
        let snapshot = &track.snapshot;
        let evidence = &staged.files.evidence;
        let renderer =
            ContentHash::parse_hex(&evidence.soundcraft.soundcraft.binary_sha256).or_invalid()?;
        let track_decisions =
            otohane_io::work::load_track_decisions(options.work_root, &definition.name)?;
        let ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
            ledger.clone(),
            track_decisions.as_ref(),
        )?;
        let decisions = edit::identity(&ledger)?;
        let unmeasured = match evidence.qc.cutcheck_script.state() {
            MeasurementState::Unmeasured { reason } => Some(reason.as_str()),
            _ => None,
        };
        let id = VoiceBuildIdentity {
            snapshot: snapshot.identity(),
            timeline: evidence.timeline_sha256,
            renderer,
            analysis_id: archived.analysis_id,
            decisions,
            settings: track.build_settings_sha256,
            gain: &staged.gain,
            drop_proofs: &staged.drop_proofs,
            local_voice_diff_lu: work.resolved_settings.qc.local_voice_diff_lu,
        }
        .build_id(script_match_contract(
            options.script_match.as_ref(),
            unmeasured,
        )?)?;
        let checks = check_receipts(&evidence.qc, &staged.script_reviews, &staged.se_notes);
        let inspection = post_build::measured(
            post_build::InspectionContext {
                snapshot: Some(snapshot),
                coverage: archived.coverage.as_ref(),
                script: Some(&track.script),
                reasons: &reasons,
                diagnostics: &staged.input_diagnostics,
            },
            post_build::RenderEvidence {
                ir: &staged.ir,
                checks: &checks,
                decisions,
                timeline: evidence.timeline_sha256,
            },
        );
        let checkout = executable.checkout();
        let receipt = BuildReceipt {
            speakers: None,
            build_id: id.to_hex(),
            snapshot_sha256: snapshot.identity().to_hex(),
            analysis_id: archived.analysis_id.to_hex(),
            timeline_sha256: evidence.timeline_sha256.to_hex(),
            decisions_sha256: decisions.to_hex(),
            build_settings_sha256: Some(track.build_settings_sha256.to_hex()),
            executable: Some(executable),
            gain: staged.gain,
            status,
            reasons,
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
            omitted_lines: ledger.omitted_lines().to_vec(),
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
        let verdict =
            acceptance::evaluate_with_decisions(&ledger, track_decisions.as_ref(), &receipt)?;
        Ok(MeasuredBuild {
            id,
            checkout,
            decisions,
            ledger,
            receipt,
            verdict,
            files: staged.files,
        })
    }

    fn replace_draft(&self, build: &MeasuredBuild) -> Result<VoicePassOutcome, VoicePassError> {
        let mix_sha256 = build
            .receipt
            .output_wav_sha256
            .get("mix")
            .ok_or_else(|| invalid("missing draft mix identity"))?;
        let mix = publication::replace_draft_mix(
            self.options.output,
            self.work,
            self.definition,
            &build.files.path.join("soundcraft/mix.wav"),
        )?;
        Ok(VoicePassOutcome {
            draft_mix_sha256: Some(mix_sha256.clone()),
            ..build.outcome(mix)
        })
    }

    fn publish(
        &self,
        build: &MeasuredBuild,
        staging: Option<&Path>,
        frozen_gain_reference: Option<&GainReference>,
    ) -> Result<VoicePassOutcome, VoicePassError> {
        let Self {
            track,
            options,
            archived,
            definition,
            ..
        } = self;
        let MeasuredBuild {
            id, receipt, files, ..
        } = build;
        let output = options.output.join(&definition.project_id);
        let report = serde_json::to_vec_pretty(receipt).or_invalid()?;
        let seal = ContentHash::of(&report).to_hex();
        let edit_bytes = edit::encode(&build.ledger)?;
        let publication_output = match staging {
            Some(root) if !output.join(id.to_hex()).exists() => root.join(&definition.project_id),
            _ => output,
        };
        let publication = publish_build(&publication_output, *id, build.checkout, |stage| {
            for entry in fs::read_dir(&files.path)? {
                let entry = entry?;
                fs::rename(entry.path(), stage.join(entry.file_name()))?;
            }
            fs::write(stage.join(EDIT_FILE), &edit_bytes)?;
            publication::write_public_views(
                stage,
                definition,
                &track.snapshot,
                &archived.analysis,
                receipt,
                &files.resolved_edits,
                &files.se_stops,
                &files.evidence,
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
                for (bus, wave) in &files.evidence.soundcraft.wavs {
                    let relative = publication::wav_path(bus);
                    if existing.file_sha256(&relative) != Some(wave.wav_sha256.as_str()) {
                        return Err(
                            invalid("published render differs from newly measured WAV").into()
                        );
                    }
                }
                if edit::identity(&edit::read_ledger(&existing.path.join(EDIT_FILE))?)?
                    != build.decisions
                {
                    return Err(invalid("published build has different decision choices").into());
                }
                let existing_seal = restore_report(&existing.path, &report)?;
                (existing.path, existing_seal)
            }
        };
        acceptance::publish(&path, build.verdict.as_ref(), &active_seal)?;
        if let Some(reference) = frozen_gain_reference {
            gain_reference::stage_or_persist(
                staging,
                options.output,
                &definition.project_id,
                reference,
            )?;
        }
        Ok(VoicePassOutcome {
            build_id: Some(*id),
            ..build.outcome(path)
        })
    }
}

struct StagedFiles {
    _scratch: tempfile::TempDir,
    path: PathBuf,
    evidence: VoiceBuildEvidence,
    resolved_edits: Vec<publication::ResolvedEdit>,
    se_stops: Vec<se_program::SeStopReceipt>,
}

struct Staged {
    files: StagedFiles,
    ir: TimelineIr,
    gain: GainReceipt,
    input_diagnostics: Vec<se_program::InputDiagnostic>,
    edit_clip_ranges: Option<super::build_report::ClipFrameRanges>,
    drop_proofs: BTreeMap<Id, DropProof>,
    se_notes: Vec<MeasurementResult<serde_json::Value>>,
    script_reviews: MeasurementResult<Vec<ScriptReview>>,
}

fn render_voice_pass(
    track: &PreparedTrack,
    work: &Work,
    archived: &LoadedAnalysis,
    edit: &ReadyEditLedgerV3,
    options: &mut VoicePassOptions<'_>,
    program: PlannedSe,
    gain: GainReceipt,
) -> Result<BuildOutput<Staged>, VoiceBuildError> {
    let not_run = VoiceBuildError::NotRun;
    fs::create_dir_all(options.output).map_err(not_run)?;
    let scratch = tempfile::Builder::new()
        .prefix(".otohane-voice-pass-")
        .tempdir_in(options.output)
        .map_err(not_run)?;
    let path = scratch.path().join("voice");
    let takes = script_match_takes(options, track, edit, &archived.analysis).map_err(not_run)?;
    let script_match = script_match_inputs(options, &track.script, &takes, &archived.analysis);
    let dialogue = archived
        .dialogue_gaps
        .as_ref()
        .map(|gaps| gaps.evidence(&program.ir))
        .transpose()
        .map_err(not_run)?;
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
    let labels = track.labels.as_ref().map(|labels| labels.sha256.to_hex());
    let voice_input_sha256 = voice_input_identity_with_fade(
        &edit_sha256,
        work.pause_bounds(),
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
    )?;
    let quality_failure = |source| VoiceBuildError::Stopped {
        stage: BuildStage::Quality,
        source,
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
        .map_err(quality_failure)?;
    let referrals = std::mem::take(&mut options.referrals);
    Ok(BuildOutput {
        artifact: Staged {
            files: StagedFiles {
                _scratch: scratch,
                path,
                evidence,
                resolved_edits: publication::resolved_edits(&resolved),
                se_stops: program.stops,
            },
            ir: program.ir,
            gain,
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
    pause: Option<PauseBoundsConfig>,
    labels: Option<&str>,
    fade: otohane_foundation::config::FadeParams,
) -> io::Result<String> {
    sha256_json(&serde_json::json!({
        "schema":"otohane.voice-build-inputs.v2",
        "edit_sha256":edit_sha256,
        "discontinuous_pause_s":pause.map(|bounds| serde_json::json!({
            "min_s_bits":bounds.min_s.to_bits(),
            "max_s_bits":bounds.max_s.to_bits(),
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
    use otohane_io::work::PauseBoundsConfig;

    #[test]
    fn voice_input_identity_covers_the_edit_pause_fade_and_labels() {
        let bounds = |min_s, max_s| Some(PauseBoundsConfig { min_s, max_s });
        let fade = FadeParams::default();
        let base = voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5), Some("labels"), fade)
            .unwrap();
        assert_eq!(
            base,
            voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5), Some("labels"), fade)
                .unwrap()
        );
        let mut alt_fade = fade;
        alt_fade.cut_in_ms += 1.0;
        for changed in [
            voice_input_identity_with_fade("edit-b", bounds(0.3, 0.5), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", bounds(0.3001, 0.5), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5001), Some("labels"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", None, Some("labels"), fade).unwrap(),
            voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5), Some("other"), fade)
                .unwrap(),
            voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5), None, fade).unwrap(),
            voice_input_identity_with_fade("edit-a", bounds(0.3, 0.5), Some("labels"), alt_fade)
                .unwrap(),
        ] {
            assert_ne!(base, changed);
        }
    }
}
