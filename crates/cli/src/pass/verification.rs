use crate::util::{invalid, InvalidResultExt};
use std::{io, path::Path};

use otohane_io::{
    build_artifacts::{inspect_build, BuildArtifacts, BuildId, QcReuse},
    snapshot::hash_path,
    timeline,
    work::{PreparationContext, PreparedTrack, Track, Work},
};
use otohane_plan::{
    edit::GainReference,
    edit_v3::ReadyEditLedgerV3,
    snapshot::{ContentHash, InputSnapshot},
    timeline::TimelineIr,
};
use otohane_render::{
    cutcheck::script::{ScriptMatchEvidence, ScriptMatchInputs},
    dialogue_qc::{DialogueEvidence, DIALOGUE_GAP_CHECK},
    program::{check_archived_se_levels, SE_LEVEL_CHECK},
    voice_build::{measure_published, VoiceQcInputs},
};

use super::{
    acceptance,
    analysis::{load_analysis, LoadedAnalysis},
    build_report::{verify_report, BuildReceipt, REPORT_DIGEST, REPORT_FILE},
    checks::{check_receipts, required_names, CheckReceipt, SCRIPT_MATCH_CHECK},
    edit::{self, CheckedEdit, EDIT_FILE},
    gain_reference,
    identity::{script_match_contract, VoiceBuildIdentity},
    post_build, publication, read,
    script_match::{script_match_inputs, script_match_takes},
    se_program::PlannedSe,
    work_gain::{self, GainReceipt, GainReferencePolicy, PassCache, VoicePlanner},
    ExecutableIdentity, VoicePassError, VoicePassOptions, VoicePassOutcome,
};
use crate::workflow::OutcomeReason;

pub fn check_published_edit(
    inputs: PublicationInputs<'_>,
    edit: &CheckedEdit,
    build: BuildId,
    update_acceptance: bool,
) -> Result<VoicePassOutcome, VoicePassError> {
    let Some(ready) = &edit.ready else {
        return Ok(VoicePassOutcome::incomplete(edit.reasons.clone()));
    };
    let PublicationInputs {
        track,
        options,
        context,
        ..
    } = &inputs;
    let build_work = track.load_build_work(options.work_root)?;
    if !published_gain_reference_matches(&build_work, options.output)? {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
    }
    let prepared = PreparedPublication::load(&inputs, ready, GainReferencePolicy::RequireFrozen)?;
    let non_quiet_drops = edit::non_quiet_drop_reasons(
        edit.drop_energy.as_ref(),
        &prepared.work,
        &track.snapshot,
        &prepared.gain,
    )?;
    if !non_quiet_drops.is_empty() {
        return Ok(VoicePassOutcome::incomplete(non_quiet_drops));
    }
    let publication = PublicationContext::new(&inputs, &prepared)?;
    context.verify_track_audio(publication.definition, &track.snapshot)?;
    context.verify_se_assets(track)?;
    verify_publication(
        &publication,
        ready,
        VerifyIntent::Check {
            build,
            update_acceptance,
        },
    )
}

pub(super) struct PreparedPublication {
    pub work: Work,
    pub archived: LoadedAnalysis,
    pub executable: ExecutableIdentity,
    pub program: PlannedSe,
    pub gain: GainReceipt,
    pub frozen_gain_reference: Option<GainReference>,
}

pub struct PublicationInputs<'a> {
    pub track: &'a PreparedTrack,
    pub root: &'a Path,
    pub id: ContentHash,
    pub options: VoicePassOptions<'a>,
    pub context: &'a PreparationContext,
    pub cache: &'a PassCache,
}

impl PreparedPublication {
    pub(super) fn load(
        input: &PublicationInputs<'_>,
        ready: &ReadyEditLedgerV3,
        reference_policy: GainReferencePolicy,
    ) -> Result<Self, VoicePassError> {
        let PublicationInputs {
            track,
            root,
            id,
            options,
            context,
            cache,
        } = input;
        let archived = load_analysis(root, &track.snapshot, *id)?;
        let executable = ExecutableIdentity::current()?;
        let work = track.load_build_work(options.work_root)?;
        let (program, gain, frozen_gain_reference) = otohane_render::build_timing::measure(
            otohane_render::build_timing::TimingStage::WorkGainResolve,
            || {
                work_gain::resolve(
                    VoicePlanner {
                        track,
                        work: &work,
                        archive: &archived,
                        ready,
                        program_clock: options.program_clock,
                        cache,
                        context: Some(context),
                    },
                    options,
                    reference_policy,
                )
            },
        )?;
        Ok(Self {
            work,
            archived,
            executable,
            program,
            gain,
            frozen_gain_reference,
        })
    }
}

pub(super) struct PublicationContext<'a> {
    inputs: &'a PublicationInputs<'a>,
    prepared: &'a PreparedPublication,
    pub(super) definition: &'a Track,
    timeline: ContentHash,
    renderer: ContentHash,
}

#[derive(Clone, Copy)]
enum VerifyIntent {
    ReuseMeasured,
    Check {
        build: BuildId,
        update_acceptance: bool,
    },
}

impl<'a> PublicationContext<'a> {
    pub(super) fn new(
        inputs: &'a PublicationInputs<'a>,
        prepared: &'a PreparedPublication,
    ) -> io::Result<Self> {
        let snapshot = &inputs.track.snapshot;
        Ok(Self {
            inputs,
            prepared,
            definition: publication::track_in_work(&prepared.work, snapshot)?,
            timeline: timeline::encode(snapshot, &prepared.program.ir)?.sha256,
            renderer: hash_path(inputs.options.soundcraft_binary)?,
        })
    }

    pub(super) fn reuse(
        &self,
        ready: &ReadyEditLedgerV3,
    ) -> Result<Option<VoicePassOutcome>, VoicePassError> {
        let outcome = verify_publication(self, ready, VerifyIntent::ReuseMeasured)?;
        Ok(outcome.artifact.is_some().then_some(outcome))
    }
}

fn published_gain_reference_matches(work: &Work, output: &Path) -> io::Result<bool> {
    let current =
        otohane_io::work::load_gain_reference(&otohane_io::work::gain_reference_path(output))?;
    Ok(gain_reference::is_current(
        work.resolved_settings.editing.voice.target_lufs,
        current.as_ref(),
    ))
}

fn verify_publication(
    context: &PublicationContext<'_>,
    ready: &ReadyEditLedgerV3,
    intent: VerifyIntent,
) -> Result<VoicePassOutcome, VoicePassError> {
    let PublicationContext {
        inputs: PublicationInputs { track, options, .. },
        prepared:
            PreparedPublication {
                work,
                archived,
                executable,
                program,
                gain,
                ..
            },
        definition,
        timeline,
        renderer,
    } = *context;
    let snapshot = &track.snapshot;
    let analysis_id = archived.analysis_id;
    let ir = &program.ir;
    let track_decisions = otohane_io::work::load_track_decisions(
        options.work_root,
        snapshot.source_binding().track_id().as_str(),
    )?;
    let merged_ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
        ready.ledger().clone(),
        track_decisions.as_ref(),
    )?;
    let ledger = &merged_ledger;
    let decisions_hash = edit::identity(ledger)?;
    let settings = track.build_settings_sha256;
    let identity = VoiceBuildIdentity {
        snapshot: snapshot.identity(),
        timeline,
        renderer,
        analysis_id,
        decisions: decisions_hash,
        settings,
        gain,
        drop_proofs: ready.drop_proofs(),
        local_voice_diff_lu: work.resolved_settings.qc.local_voice_diff_lu,
    };
    let source = options.script_match.as_ref();
    let (build_id, reusing, update) = match intent {
        VerifyIntent::ReuseMeasured => (
            identity.build_id(script_match_contract(source, None)?)?,
            true,
            true,
        ),
        VerifyIntent::Check {
            build,
            update_acceptance,
        } => (build, false, update_acceptance),
    };
    let output = options.output.join(&definition.project_id);
    let inspected = match inspect_build(&output, build_id, executable.checkout())? {
        BuildArtifacts::Missing => {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::MissingReport]))
        }
        BuildArtifacts::Conflict(reason) => {
            return Err(VoicePassError::InvalidReport(invalid(reason)))
        }
        BuildArtifacts::Verified(existing) => existing,
    };
    let path = &inspected.path;
    let qc_reuse = inspected.qc_reuse;
    if reusing && qc_reuse != QcReuse::Eligible {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::MissingReport]));
    }
    let report = match read(&path.join(REPORT_FILE)) {
        Ok(report) => report,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::MissingReport]));
        }
        Err(error) => return Err(error.into()),
    };
    let seal = read(&path.join(REPORT_DIGEST))?;
    let report = verify_report(&report, &seal).map_err(VoicePassError::InvalidReport)?;
    let same_executable = report.executable.as_ref() == Some(executable);
    let reusable_qc = qc_reuse == QcReuse::Eligible && same_executable;
    if reusing && !reusable_qc {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::MissingReport]));
    }
    let unmeasured = report
        .checks
        .get(SCRIPT_MATCH_CHECK)
        .filter(|check| check.state == "unmeasured")
        .and_then(|check| check.reason.as_deref());
    let sealed_final_asr_provider = if !reusing && options.script_match.is_none() {
        report
            .checks
            .get(SCRIPT_MATCH_CHECK)
            .and_then(CheckReceipt::final_asr_provider)
    } else {
        None
    };
    let script_match = match sealed_final_asr_provider {
        Some(provider) => ContentHash::of(
            serde_json::to_vec(&(required_names(), provider, unmeasured)).or_invalid()?,
        ),
        None => script_match_contract(source, unmeasured)?,
    };
    if build_id != identity.build_id(script_match)?
        || report.build_id != build_id.to_hex()
        || report.build_settings_sha256.as_deref() != Some(settings.to_hex().as_str())
        || report.analysis_id != analysis_id.to_hex()
        || report.snapshot_sha256 != snapshot.identity().to_hex()
        || report.timeline_sha256 != timeline.to_hex()
        || inspected.file_sha256(Path::new("timeline.json"))
            != Some(report.timeline_sha256.as_str())
        || report.decisions_sha256 != decisions_hash.to_hex()
        || report.gain.gain_reference != gain.gain_reference
        || serde_json::to_vec(&report.gain).or_invalid()?
            != serde_json::to_vec(gain).or_invalid()?
    {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
    }
    let published_matches =
        match edit::read_ledger(&path.join(EDIT_FILE)).and_then(|ledger| edit::identity(&ledger)) {
            Ok(identity) => identity == decisions_hash,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error.into()),
        };
    if !published_matches || !inspection_binding_matches(&report, snapshot, ir) {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
    }
    let enabled = options.script_match.is_some() || sealed_final_asr_provider.is_some();
    if report.checks.get(SCRIPT_MATCH_CHECK).is_none_or(|check| {
        let capability = check.conditions.get("capability").map(String::as_str);
        let invalid_state = if enabled {
            capability != Some("optional")
                || !matches!(check.state.as_str(), "measured" | "unmeasured")
        } else {
            capability != Some("out_of_scope")
                || check.state != "out_of_scope"
                || check.reason.as_deref() != Some(otohane_render::cutcheck::script::OFF)
                || check.value.is_some()
                || !check.findings.is_empty()
        };
        check.check_id != SCRIPT_MATCH_CHECK
            || check.required != enabled
            || check.target != "voice"
            || invalid_state
    }) {
        return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
    }
    for id in required_names() {
        if report
            .checks
            .get(id)
            .is_none_or(|check| check.check_id != id || !check.required)
        {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
        }
    }
    for placement in ir.se() {
        let id = format!("{SE_LEVEL_CHECK}.{}", placement.id().as_str());
        let scope = format!("se:{}", placement.id().as_str());
        if report.checks.get(&id).is_none_or(|check| {
            check.check_id != SE_LEVEL_CHECK || !check.required || check.target != scope
        }) {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
        }
    }
    let dialogue = archived
        .dialogue_gaps
        .as_ref()
        .map(|gaps| gaps.evidence(ir))
        .transpose()?;
    if dialogue.is_none() {
        let id = DIALOGUE_GAP_CHECK;
        if report.checks.get(id).is_none_or(|check| {
            check.check_id != id
                || !check.required
                || check.target != "voice"
                || check.state != "unmeasured"
        }) {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
        }
    }
    for pair in dialogue.iter().flat_map(|evidence| &evidence.pairs) {
        let id = pair.measurement_id();
        if report.checks.get(&id).is_none_or(|check| {
            check.check_id != DIALOGUE_GAP_CHECK || !check.required || check.target != "voice"
        }) {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
        }
    }
    verify_measurement_bindings(&report, ir)?;
    for bus in ["mix", "voice", "se"] {
        let Some(expected) = report.output_wav_sha256.get(bus) else {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::MissingReport]));
        };
        if inspected.file_sha256(&publication::wav_path(bus)) != Some(expected.as_str()) {
            return Err(
                invalid("build report WAV identity differs from the published audio").into(),
            );
        }
    }
    let mut outcome = VoicePassOutcome {
        status: report.status,
        reasons: report.reasons.clone(),
        build_id: Some(build_id),
        artifact: Some(path.clone()),
        draft_mix_sha256: None,
    };
    acceptance::verify_saved(&report, ledger).map_err(VoicePassError::InvalidReport)?;
    let has_decision_accepts = track_decisions
        .as_ref()
        .is_some_and(|decisions| !decisions.accepted_findings.is_empty());
    let update_acceptance = update
        && (!ledger.accepted_findings().is_empty()
            || has_decision_accepts
            || report.acceptance.is_some());
    if update_acceptance {
        if reusable_qc {
            eprintln!("otohane: published_qc=reused");
        } else {
            eprintln!("otohane: published_qc=remeasure_start");
            if !remeasured_checks_match(context, path, &report, ready, ledger, dialogue)? {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
        }
    }
    let verdict = acceptance::evaluate_with_decisions(ledger, track_decisions.as_ref(), &report)?;
    if update_acceptance {
        acceptance::publish(path, verdict.as_ref(), &seal).map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => VoicePassError::InvalidReport(error),
            _ => VoicePassError::Publication(error),
        })?;
    }
    if let Some(verdict) = verdict {
        if update
            || report
                .acceptance
                .as_ref()
                .is_some_and(|saved| saved.verdict == verdict)
        {
            outcome.status = verdict.status;
            outcome.reasons = verdict.reasons;
        }
    }
    Ok(outcome)
}

fn inspection_binding_matches(
    report: &BuildReceipt,
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
) -> bool {
    let Some(inspection) = &report.acceptance_inspection else {
        return true;
    };
    let binding = &inspection.binding;
    let script = snapshot.script().to_hex();
    let render = post_build::render_source(snapshot).map(|hash| hash.to_hex());
    let pcm = |key: &str| {
        report
            .checks
            .get(key)
            .map(|check| check.pcm_sha256.as_str())
    };
    binding.editing_snapshot_sha256.as_deref() == Some(report.snapshot_sha256.as_str())
        && binding.editing_script_sha256.as_deref() == Some(script.as_str())
        && binding.timeline_sha256.as_deref() == Some(report.timeline_sha256.as_str())
        && binding.decisions_sha256.as_deref() == Some(report.decisions_sha256.as_str())
        && binding.voice_pcm_sha256.as_deref() == pcm("voice.geometry")
        && binding.mix_pcm_sha256.as_deref() == pcm("mix.geometry")
        && binding.render_source_sha256 == render
        && binding.program_sample_rate == Some(u64::from(ir.clock().rate().hz()))
}

fn verify_measurement_bindings(report: &BuildReceipt, ir: &TimelineIr) -> io::Result<()> {
    for check in report.checks.values() {
        let bus = match check.target.as_str() {
            "mix" => "mix.geometry",
            "voice" => "voice.geometry",
            scope
                if scope
                    .strip_prefix("seam:")
                    .and_then(|index| index.parse::<usize>().ok())
                    .is_some_and(|index| index < ir.seams().len()) =>
            {
                "voice.geometry"
            }
            scope
                if scope.strip_prefix("se:").is_some_and(|id| {
                    ir.se()
                        .iter()
                        .any(|placement| placement.id().as_str() == id)
                }) =>
            {
                ContentHash::parse_hex(&check.pcm_sha256).or_invalid()?;
                if check.snapshot_sha256 != report.snapshot_sha256
                    || check.timeline_sha256 != report.timeline_sha256
                {
                    return Err(invalid(
                        "published SE measurement binds a different input or IR",
                    ));
                }
                continue;
            }
            _ => return Err(invalid("unknown scope in published measurement")),
        };
        if check.snapshot_sha256 != report.snapshot_sha256
            || check.timeline_sha256 != report.timeline_sha256
            || check.pcm_sha256 != report.checks[bus].pcm_sha256
        {
            return Err(invalid(
                "published measurement binds different inputs, IR or PCM",
            ));
        }
    }
    Ok(())
}

fn remeasured_checks_match(
    context: &PublicationContext<'_>,
    path: &Path,
    report: &BuildReceipt,
    ready: &ReadyEditLedgerV3,
    ledger: &otohane_plan::edit_v3::EditLedgerV3,
    dialogue: Option<DialogueEvidence<'_>>,
) -> Result<bool, VoicePassError> {
    let PublicationInputs { track, options, .. } = context.inputs;
    let PreparedPublication {
        work,
        archived,
        program,
        gain,
        ..
    } = context.prepared;
    let snapshot = &track.snapshot;
    let ir = &program.ir;
    let takes = script_match_takes(options, track, ready, &archived.analysis)?;
    let mut script_match = script_match_inputs(options, &track.script, &takes, &archived.analysis);
    if let Some(ScriptMatchInputs {
        evidence: ScriptMatchEvidence::Cloud(_, saved),
        ..
    }) = &mut script_match
    {
        let Some(response) = report.checks[SCRIPT_MATCH_CHECK]
            .value
            .as_ref()
            .and_then(|value| value.get("cloud_response"))
        else {
            return Ok(false);
        };
        *saved = Some(response);
    }
    let mix = path.join(publication::wav_path("mix"));
    let voice = path.join(publication::wav_path("voice"));
    let sha = |bus: &str| ContentHash::parse_hex(&report.output_wav_sha256[bus]).or_invalid();
    let mut measured = measure_published(
        snapshot,
        ir,
        context.timeline,
        work,
        (&mix, sha("mix")?),
        (&voice, sha("voice")?),
        script_match,
        VoiceQcInputs {
            dialogue: dialogue.as_ref(),
            ledger: Some(ledger),
        },
    )
    .map_err(VoicePassError::Publication)?;
    let local_voice_diff_lu = Some(work.resolved_settings.qc.local_voice_diff_lu);
    measured.se_levels = check_archived_se_levels(
        snapshot,
        ir,
        &path.join("soundcraft"),
        dialogue.as_ref(),
        local_voice_diff_lu,
    )
    .map_err(VoicePassError::Publication)?;
    let (script_reviews, se_notes) = super::checks::review_edit(
        track,
        archived,
        &edit::ledger_spans(ledger).expect("validated ready ledger"),
        program,
        gain,
        &measured,
    )?;
    Ok(check_receipts(&measured, &script_reviews, &se_notes) == report.checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::test_support::{
        analyze_recorded, asr, envelope, recorded, spans, voice_plan, write_wave,
    };
    use crate::workflow::Status;
    use otohane_io::work::PrepareOptions;
    use otohane_plan::{observation::AsrPositionEvidence, snapshot::AudioRole};
    use std::{collections::BTreeMap, fs};

    use otohane_render::voice_build::VoiceBuildError;

    #[test]
    fn single_speaker_published_verification_reports_stale_when_gain_reference_missing_or_drifted()
    {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let frames = 48_000_i64;
        write_wave(&root.join("Tr1.wav"), 48_000, frames, |frame| {
            let phase = (frame % 120) as f32 / 120.0;
            let sample = 0.08 * (std::f32::consts::TAU * phase).sin();
            [sample, sample]
        });
        fs::write(root.join("Tr1.txt"), "こんにちは。\n").unwrap();
        fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: single_gain_ref_demo\n",
                "editing:\n",
                "  voice:\n",
                "    target_lufs: -23.0\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "tracks: [Tr1]\n",
            ),
        )
        .unwrap();

        let work = Work::load(root).unwrap();
        let prepared = work
            .prepare_lane(
                &work.tracks[0],
                PrepareOptions {
                    clock_id: 1,
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: None,
                },
                &PreparationContext::discover(),
            )
            .unwrap();
        let clock = prepared.snapshot.bundle().clock();
        let audible = spans(clock, &[(0, frames)]);
        let empty = spans(clock, &[]);
        let asr_obs = recorded(
            &prepared.snapshot,
            "asr",
            AudioRole::Edit,
            asr(
                &prepared.snapshot,
                [(
                    0,
                    frames,
                    AsrPositionEvidence::ProviderVerified,
                    "こんにちは。",
                )],
            ),
            BTreeMap::new(),
        );
        let env_obs = recorded(
            &prepared.snapshot,
            "envelope",
            AudioRole::Edit,
            envelope(frames, 4_800, &audible, 0.08),
            [
                ("window_samples".into(), "4800".into()),
                ("hop_samples".into(), "4800".into()),
            ]
            .into(),
        );
        let analysis_root = root.join("analysis");
        let analysis_id = analyze_recorded(
            &prepared,
            &asr_obs,
            &env_obs,
            &audible,
            &empty,
            Some(&empty),
            &analysis_root,
        )
        .unwrap();
        let archived = load_analysis(&analysis_root, &prepared.snapshot, analysis_id).unwrap();
        let line_id = prepared.script.lines[0].id.as_str();
        let ready = crate::pass::test_support::edit_with_cues(
            &prepared.snapshot,
            &[(0, frames, None, Some(line_id))],
            &[],
        );

        let fake_soundcraft = root.join("soundcraft-fake");
        fs::write(&fake_soundcraft, b"fake").unwrap();
        let output = work.output.clone();
        let options = || VoicePassOptions {
            work_root: root,
            soundcraft_binary: &fake_soundcraft,
            output: &output,
            program_clock: voice_plan(clock).program_clock,
            work_gain_tracks: &[],
            referrals: vec![],
            script_match: None,
        };
        let cache = PassCache::default();
        let context = PreparationContext::discover();
        let planner = VoicePlanner {
            track: &prepared,
            work: &work,
            archive: &archived,
            ready: &ready,
            program_clock: options().program_clock,
            cache: &cache,
            context: Some(&context),
        };

        let (_, receipt, frozen) =
            work_gain::resolve(planner, &options(), GainReferencePolicy::FreezeIfMissing).unwrap();
        let frozen = frozen.expect("first build with target_lufs freezes gain reference");
        assert_eq!(receipt.gain_reference, Some(frozen));

        let ref_path = otohane_io::work::gain_reference_path(&output);
        otohane_io::work::save_gain_reference(&ref_path, &frozen).unwrap();

        let (_, verified_receipt, pending) =
            work_gain::resolve(planner, &options(), GainReferencePolicy::RequireFrozen).unwrap();
        assert_eq!(verified_receipt.gain_reference, Some(frozen));
        assert!(pending.is_none());

        fs::remove_file(&ref_path).unwrap();

        let missing_err =
            work_gain::resolve(planner, &options(), GainReferencePolicy::RequireFrozen)
                .unwrap_err();
        assert!(matches!(missing_err, VoiceBuildError::Stopped { .. }));

        let checked = CheckedEdit {
            ready: Some(ready),
            reasons: vec![],
            questions: vec![],
            performance_attributions: Default::default(),
            drop_energy: None,
        };
        let inputs = || PublicationInputs {
            track: &prepared,
            root: &analysis_root,
            id: analysis_id,
            options: options(),
            context: &context,
            cache: &cache,
        };
        let build_id = BuildId::parse_hex(&"1".repeat(64)).unwrap();
        let outcome = check_published_edit(inputs(), &checked, build_id, false).unwrap();
        assert_eq!(outcome.status, Status::Incomplete);
        assert_eq!(outcome.reasons, vec![OutcomeReason::StaleInputs]);

        let drifted = GainReference::new(frozen.voice_median_lufs, -20.0, -1.0).unwrap();
        otohane_io::work::save_gain_reference(&ref_path, &drifted).unwrap();
        let outcome = check_published_edit(inputs(), &checked, build_id, false).unwrap();
        assert_eq!(outcome.status, Status::Incomplete);
        assert_eq!(outcome.reasons, vec![OutcomeReason::StaleInputs]);
    }
}
