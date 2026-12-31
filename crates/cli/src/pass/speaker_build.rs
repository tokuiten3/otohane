use super::{
    build_report::{BuildReceipt, EXECUTABLE_FILE, REPORT_DIGEST, REPORT_FILE},
    checks::{self, PublishedSeverity::Known},
    speaker_qa::{qualify_finding_id, LaneMeasurement},
};
use crate::util::invalid;
use crate::workflow::{OutcomeReason, Status};
use otohane_foundation::config::CastMember;
use otohane_io::{
    build_artifacts::{
        inspect_build, publish_build, BuildArtifacts, BuildCheckout, BuildId, BuildInputs,
    },
    script::Script,
    snapshot::hash_path,
    timeline_v3::Timeline,
    work::Track,
};
use otohane_plan::{decisions::Severity, snapshot::ContentHash};
use otohane_render::soundcraft::render::{EarFinding, ProjectionRender};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct EarReview {
    finding: EarFinding,
    pub id: String,
    fingerprint: String,
    acceptance: Value,
}

impl EarReview {
    pub(crate) fn new(finding: &EarFinding) -> io::Result<Self> {
        let fingerprint = ContentHash::of(serde_json::to_vec(finding).map_err(invalid)?).to_hex();
        let id = format!(
            "{}.{}.{}.{}.{}-{}",
            finding.check,
            finding.speaker,
            finding.block_id,
            finding.ear,
            finding.range[0],
            finding.range[1]
        );
        Ok(Self {
            finding: finding.clone(),
            id,
            fingerprint,
            acceptance: Value::Null,
        })
    }
}

pub(crate) fn projection(
    script: &otohane_io::script::Script,
    timeline: &Timeline,
) -> io::Result<(String, String)> {
    let mut entries = Vec::new();
    for (speaker, lane) in &timeline.lanes {
        let mut selected = script.clone();
        selected.retain_voice(speaker)?;
        let mut seen = std::collections::BTreeSet::new();
        for clip in &lane.clips {
            if !seen.insert(&clip.utterance_id) {
                continue;
            }
            let (line, text) = selected
                .dialogue()
                .find(|(line, _)| line.id == clip.utterance_id)
                .ok_or_else(|| invalid("missing placed dialogue in script"))?;
            entries.push((
                clip.program[0],
                line.line_number,
                speaker,
                &clip.block_id,
                &clip.utterance_id,
                text.to_owned(),
            ));
        }
    }
    entries.sort();
    let mut output = String::new();
    for (frame, _, speaker, block, id, text) in entries {
        output += &format!(
            "[{frame}/{} {block} {id}] {speaker}：{text}\n",
            timeline.program_clock
        );
    }
    let sha = ContentHash::of(output.as_bytes()).to_hex();
    Ok((output, sha))
}

fn normalized_edit(bytes: &[u8], script: &Script) -> io::Result<Vec<u8>> {
    let ledgers = otohane_io::edit_v4::decode(bytes, &script.voice_slots()?)?;
    otohane_io::edit_v4::encode_without_accepts(&ledgers)
}

pub(crate) fn decision_hash(path: &Path, script: &Script) -> io::Result<ContentHash> {
    Ok(ContentHash::of(normalized_edit(
        &super::read(path)?,
        script,
    )?))
}

#[derive(Debug, Serialize, Deserialize)]
pub(crate) struct SpeakerGain {
    pub recording_session: String,
    pub normal_lufs: f64,
    pub offset_db: f64,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpeakerBuild {
    pub project: String,
    pub projection_sha256: String,
    pub settings: BTreeMap<String, String>,
    pub measurements: BTreeMap<String, LaneMeasurement>,
    pub ears: Vec<EarReview>,
    pub gains: BTreeMap<String, SpeakerGain>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct GainTrack {
    pub ledger: PathBuf,
    pub decisions: ContentHash,
    pub lanes: BTreeMap<String, GainLane>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct GainLane {
    pub archive_root: PathBuf,
    pub analysis_id: ContentHash,
    pub settings: ContentHash,
    pub snapshot: ContentHash,
    pub map: PathBuf,
    pub map_sha256: ContentHash,
    pub heard: Option<PathBuf>,
    pub heard_sha256: Option<String>,
    pub session: String,
    pub reference_lufs: Option<f64>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct GainTrackIdentity {
    pub decisions: ContentHash,
    pub lanes: BTreeMap<String, GainLaneIdentity>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct GainLaneIdentity {
    pub analysis_id: ContentHash,
    pub settings: ContentHash,
    pub snapshot: ContentHash,
    pub map_sha256: ContentHash,
    pub heard_sha256: Option<String>,
    pub session: String,
    pub reference_lufs: Option<f64>,
}

impl From<&GainTrack> for GainTrackIdentity {
    fn from(track: &GainTrack) -> Self {
        Self {
            decisions: track.decisions,
            lanes: track
                .lanes
                .iter()
                .map(|(speaker, lane)| {
                    (
                        speaker.clone(),
                        GainLaneIdentity {
                            analysis_id: lane.analysis_id,
                            settings: lane.settings,
                            snapshot: lane.snapshot,
                            map_sha256: lane.map_sha256,
                            heard_sha256: lane.heard_sha256.clone(),
                            session: lane.session.clone(),
                            reference_lufs: lane.reference_lufs,
                        },
                    )
                })
                .collect(),
        }
    }
}

pub(crate) struct Publication<'a> {
    pub out: &'a Path,
    pub staging: Option<&'a Path>,
    pub track: &'a Track,
    pub cast: &'a BTreeMap<String, CastMember>,
    pub edit: &'a Path,
    pub decisions: ContentHash,
    pub script: &'a Script,
    pub timeline: &'a Timeline,
    pub rendered: &'a Path,
    pub render: &'a ProjectionRender,
    pub projection: &'a str,
    pub speakers: SpeakerBuild,
    pub median_lufs: f64,
    pub common_gain_db: f64,
    pub local_voice_diff_lu: f64,
    pub gain_reference: Option<otohane_plan::edit::GainReference>,
    pub track_decisions: Option<&'a otohane_plan::edit::TrackDecisions>,
    pub ledgers: &'a BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
    pub reasons: &'a [OutcomeReason],
    pub assets: PathBuf,
    pub work_gain: &'a BTreeMap<String, GainTrack>,
}

pub(crate) struct PublishedSpeaker {
    pub build_id: BuildId,
    pub artifact: PathBuf,
    pub reused: bool,
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
}

fn clone_check_for_speaker(speaker: &str, check: &checks::CheckReceipt) -> checks::CheckReceipt {
    let mut qualified = check.clone();
    for finding in &mut qualified.findings {
        finding.id = qualify_finding_id(speaker, &finding.id);
    }
    qualified
}

fn build_receipt_checks(
    speakers: &SpeakerBuild,
    snapshot_sha256: &str,
    timeline_sha256: &str,
    mix_pcm_sha256: &str,
) -> BTreeMap<String, checks::CheckReceipt> {
    let mut all = BTreeMap::new();
    for (speaker, qa) in &speakers.measurements {
        for (key, check) in &qa.checks {
            all.insert(
                format!("{speaker}.{key}"),
                clone_check_for_speaker(speaker, check),
            );
        }
    }
    if !speakers.ears.is_empty() {
        let mut ear_findings = Vec::with_capacity(speakers.ears.len());
        let mut seen = std::collections::BTreeSet::new();
        for ear in &speakers.ears {
            if !seen.insert(&ear.id) {
                continue;
            }
            ear_findings.push(checks::CheckFinding {
                id: ear.id.clone(),
                fingerprint: ear.fingerprint.clone(),
                severity: Known(Severity::Review),
                reason: ear.finding.check.to_string(),
            });
        }
        all.insert(
            "speakers.ears".into(),
            checks::CheckReceipt::advisory(
                "speakers.ears",
                "mix".into(),
                snapshot_sha256.into(),
                timeline_sha256.into(),
                mix_pcm_sha256.into(),
                ear_findings,
            ),
        );
    }
    all
}

fn combined_speaker_ledger(
    ledgers: &BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
    speakers: &SpeakerBuild,
) -> io::Result<otohane_plan::edit_v3::EditLedgerV3> {
    let base = ledgers
        .first_key_value()
        .ok_or_else(|| invalid("empty speaker ledger set"))?
        .1
        .edit()
        .clone();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for (speaker, qa) in &speakers.measurements {
        for id in qa.review_ids() {
            owners.insert(id.to_owned(), speaker.clone());
        }
    }
    for ear in &speakers.ears {
        owners.insert(ear.id.clone(), ear.finding.speaker.clone());
    }
    let mut accepted = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (speaker, voice) in ledgers {
        for finding in voice.edit().accepted_findings() {
            if owners.get(finding.finding_id.as_str()) == Some(speaker)
                && seen.insert(finding.finding_id.clone())
            {
                accepted.push(finding.clone());
            }
        }
    }
    base.with_accepted_findings(accepted).map_err(invalid)
}

pub(crate) fn publish(input: Publication<'_>) -> Result<PublishedSpeaker, super::VoicePassError> {
    let Publication {
        out,
        staging,
        track,
        cast,
        edit,
        decisions,
        script,
        timeline,
        rendered,
        render,
        projection,
        speakers,
        median_lufs,
        common_gain_db,
        local_voice_diff_lu,
        gain_reference,
        track_decisions,
        ledgers,
        reasons,
        assets,
        work_gain,
    } = input;
    let hash = |v: &str| ContentHash::parse_hex(v).map_err(invalid);
    let pcm = render
        .wavs
        .iter()
        .map(|(name, wav)| (name, &wav.pcm_sha256))
        .collect::<BTreeMap<_, _>>();
    let inputs = speakers.measurements.iter().map(|(speaker,qa)| (speaker,json!({
        "map":qa.map_sha256, "heard":qa.heard_sha256, "script_match":qa.script_match_input_sha256
    }))).collect::<BTreeMap<_,_>>();
    let work_gain_identity: BTreeMap<&str, GainTrackIdentity> = work_gain
        .iter()
        .map(|(project_id, track)| (project_id.as_str(), GainTrackIdentity::from(track)))
        .collect();
    let local_limit = super::unsigned_zero(local_voice_diff_lu);
    let analysis_config = json!({
        "contract":"otohane.multi-speaker.v1",
        "speakers":timeline.lanes,
        "script_sha256":script.sha256,
        "recording_sha256":script.sha256,
        "decisions_sha256":decisions.to_hex(),
        "pcm":pcm, "settings":speakers.settings, "gains":speakers.gains,
        "inputs":inputs, "timeline_sha256":render.ir_sha256,
        "work_gain":work_gain_identity,
        "gain_reference":gain_reference,
        "local_voice_diff_lu":local_limit
    });
    let analysis = ContentHash::of(serde_json::to_vec(&analysis_config).map_err(invalid)?);
    let measured_status = if reasons.iter().all(OutcomeReason::is_advisory) {
        Status::Complete
    } else {
        Status::Incomplete
    };
    let check_contract = ContentHash::of(
        serde_json::to_vec(&(
            "otohane.multi-speaker.check-contract.v2",
            local_limit.to_bits(),
            &speakers,
            reasons,
            measured_status,
        ))
        .map_err(invalid)?,
    );
    let build = BuildId::from_inputs(BuildInputs {
        snapshot: render.snapshot_sha256,
        timeline: render.ir_sha256,
        renderer: hash(&render.soundcraft.binary_sha256)?,
        product_code_sha: super::ExecutableIdentity::product_code_sha(),
        check_contract,
        analysis,
        decisions,
    });
    let mix_pcm = render
        .wavs
        .get("mix")
        .map(|wav| wav.pcm_sha256.as_str())
        .unwrap_or("");
    let receipt_checks = build_receipt_checks(
        &speakers,
        &render.snapshot_sha256.to_hex(),
        &render.ir_sha256.to_hex(),
        mix_pcm,
    );
    let combined_ledger = combined_speaker_ledger(ledgers, &speakers)?;
    let receipt = BuildReceipt {
        build_id: build.to_hex(),
        snapshot_sha256: render.snapshot_sha256.to_hex(),
        analysis_id: analysis.to_hex(),
        timeline_sha256: render.ir_sha256.to_hex(),
        decisions_sha256: decisions.to_hex(),
        build_settings_sha256: Some(analysis.to_hex()),
        executable: Some(super::ExecutableIdentity::current()?),
        gain: super::work_gain::GainReceipt {
            median_lufs,
            common_gain_db,
            gain_reference,
            tracks: BTreeMap::new(),
        },
        status: measured_status,
        reasons: reasons.to_vec(),
        checks: receipt_checks,
        output_wav_sha256: render
            .wavs
            .iter()
            .map(|(k, v)| (k.clone(), v.wav_sha256.clone()))
            .collect(),
        acceptance: None,
        se_projection: None,
        input_diagnostics: vec![],
        omitted_lines: vec![],
        edit_clip_ranges: None,
        drop_proofs: BTreeMap::new(),
        acceptance_inspection: None,
        report_sha256: None,
        speakers: Some(speakers),
    };
    let verdict = super::acceptance::evaluate(&combined_ledger, track_decisions, &receipt)?;
    let final_status = verdict
        .as_ref()
        .map_or(measured_status, |verdict| verdict.status);
    let final_reasons = verdict
        .as_ref()
        .map_or_else(|| reasons.to_vec(), |verdict| verdict.reasons.clone());
    let report_bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
    let seal = ContentHash::of(&report_bytes).to_hex();
    let existing = out.join(build.to_hex());
    let (artifact, active_seal, reused) = if existing.exists() {
        verify(&existing, track, cast)?;
        let existing_seal = super::build_report::restore_report(&existing, &report_bytes)?;
        (existing, existing_seal, true)
    } else {
        let destination = staging.unwrap_or(out);
        let publication = publish_build(
            destination,
            build,
            BuildCheckout::UncommittedOrUnknown,
            |stage| {
                let write = |file: &str, bytes: Vec<u8>| fs::write(stage.join(file), bytes);
                write(REPORT_DIGEST, seal.as_bytes().to_vec())?;
                write(REPORT_FILE, report_bytes.clone())?;
                write(
                    EXECUTABLE_FILE,
                    serde_json::to_vec_pretty(&receipt.executable)?,
                )?;
                write("timeline.json", serde_json::to_vec(timeline)?)?;
                write(
                    "analysis-config.json",
                    serde_json::to_vec(&analysis_config)?,
                )?;
                write(
                    "work-gain-locators.json",
                    serde_json::to_vec_pretty(work_gain)?,
                )?;
                let normalized = normalized_edit(&super::read(edit)?, script)?;
                if ContentHash::of(&normalized) != decisions {
                    return Err(invalid("edit changed during render"));
                }
                write("edit.json", normalized)?;
                let bytes = super::read(&track.script)?;
                if ContentHash::of(&bytes).to_hex() != script.sha256 {
                    return Err(invalid("script changed during render"));
                }
                Script::archive(&track.script, &bytes, stage)?;
                write("projection.txt", projection.as_bytes().to_vec())?;
                if assets.join("se-render.json").is_file() {
                    otohane_io::filesystem::clone_or_copy(
                        &assets.join("se-render.json"),
                        &stage.join("se-render.json"),
                    )?;
                }
                fs::rename(rendered, stage.join("soundcraft"))?;
                fs::rename(stage.join("soundcraft/mix.wav"), stage.join("mix.wav"))?;
                let manifest = stage.join("soundcraft/render-manifest.json");
                let mut doc: Value = serde_json::from_slice(&super::read(&manifest)?)?;
                doc["wavs"]["mix"]["filename"] = json!("../mix.wav");
                fs::write(manifest, serde_json::to_vec_pretty(&doc)?)
            },
        )?;
        match publication {
            otohane_io::build_artifacts::BuildPublication::Published { path } => {
                (path, seal.into_bytes(), false)
            }
            otohane_io::build_artifacts::BuildPublication::Reused(existing) => {
                let existing_seal =
                    super::build_report::restore_report(&existing.path, &report_bytes)?;
                (existing.path, existing_seal, true)
            }
        }
    };
    super::acceptance::publish(&artifact, verdict.as_ref(), &active_seal)?;
    Ok(PublishedSpeaker {
        build_id: build,
        artifact,
        reused,
        status: final_status,
        reasons: final_reasons,
    })
}

pub(crate) struct VerifiedPublication {
    root: PathBuf,
    build: BuildId,
    pub timeline: Timeline,
    pub config: Value,
    pub work_gain_locators: BTreeMap<String, GainTrack>,
    report: BuildReceipt,
    seal: Vec<u8>,
}

impl VerifiedPublication {
    pub(crate) fn sealed_final_asr_provider(&self, speaker: &str) -> Option<Value> {
        let speakers = self.report.speakers.as_ref()?;
        let qa = speakers.measurements.get(speaker)?;
        checks::final_asr_provider(&qa.checks)
    }

    pub(crate) fn verify_and_update_acceptance(
        &self,

        ledgers: &BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
        track_decisions: Option<&otohane_plan::edit::TrackDecisions>,
        update: bool,
    ) -> Result<super::VoicePassOutcome, super::VoicePassError> {
        let speakers = self
            .report
            .speakers
            .as_ref()
            .ok_or_else(|| invalid("missing speaker QA"))?;
        let combined = combined_speaker_ledger(ledgers, speakers)?;
        super::acceptance::verify_saved(&self.report, &combined)
            .map_err(super::VoicePassError::InvalidReport)?;
        let update =
            update && super::acceptance::needs_update(&combined, track_decisions, &self.report);
        let (status, reasons) = super::acceptance::settle(
            &self.root,
            &combined,
            track_decisions,
            &self.report,
            &self.seal,
            update,
        )?;
        Ok(super::VoicePassOutcome {
            status,
            reasons,
            artifact: Some(self.root.clone()),
            build_id: Some(self.build),
            draft_mix_sha256: None,
        })
    }
}

pub(crate) fn verify(
    root: &Path,
    track: &Track,
    cast: &BTreeMap<String, CastMember>,
) -> io::Result<VerifiedPublication> {
    let super::build_report::VerifiedReport {
        build,
        receipt: report,
        seal: measured_seal,
        ..
    } = super::build_report::VerifiedReport::read(&root.join(REPORT_FILE))?;
    let speakers = report
        .speakers
        .as_ref()
        .ok_or_else(|| invalid("missing speaker QA"))?;
    if speakers.project != track.project_id || speakers.measurements.keys().ne(track.voices.keys())
    {
        return Err(invalid("wrong project or speaker set"));
    }
    let bus = root.join("soundcraft/voice.wav");
    let stems = track
        .voices
        .keys()
        .map(|s| root.join(format!("soundcraft/voice_{s}.wav")))
        .collect::<Vec<_>>();
    use otohane_render::soundcraft::render::verify_bus_sum;
    verify_bus_sum(&bus, &stems).map_err(invalid)?;
    verify_bus_sum(
        &root.join("mix.wav"),
        &[bus, root.join("soundcraft/se.wav")],
    )
    .map_err(invalid)?;
    match inspect_build(
        root.parent()
            .ok_or_else(|| invalid("missing build parent"))?,
        build,
        BuildCheckout::UncommittedOrUnknown,
    )? {
        BuildArtifacts::Verified(_) => (),
        other => {
            return Err(invalid(format!(
                "invalid published speaker build: {other:?}"
            )))
        }
    }
    let verified_bytes = |name: &str, expected: &str| -> io::Result<Vec<u8>> {
        let bytes = super::read(&root.join(name))?;
        if ContentHash::of(&bytes).to_hex() != expected {
            return Err(invalid(format!("speaker build digest mismatch: {name}")));
        }
        Ok(bytes)
    };
    verified_bytes("projection.txt", &speakers.projection_sha256)?;
    let timeline = Timeline::decode(&verified_bytes("timeline.json", &report.timeline_sha256)?)?;
    let config: Value = serde_json::from_slice(&verified_bytes(
        "analysis-config.json",
        &report.analysis_id,
    )?)?;
    let archived_script = if Script::is_compiled(&track.script) {
        root.join("script/active/script.yaml")
    } else {
        root.join("script.txt")
    };
    let script = Script::load_with_cast(&archived_script, cast)?;
    if config["script_sha256"].as_str() != Some(script.sha256.as_str()) {
        return Err(invalid("archived speaker script digest mismatch"));
    }
    if decision_hash(&root.join("edit.json"), &script)?.to_hex() != report.decisions_sha256 {
        return Err(invalid("speaker ledger seal mismatch"));
    }
    for (key, sha) in &report.output_wav_sha256 {
        if hash_path(&root.join(super::publication::wav_path(key)))?.to_hex() != *sha {
            return Err(invalid(format!("speaker WAV digest mismatch: {key}")));
        }
    }
    let work_gain_locators = match super::read(&root.join("work-gain-locators.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(invalid)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    Ok(VerifiedPublication {
        root: root.to_owned(),
        build,
        timeline,
        config,
        work_gain_locators,
        report,
        seal: measured_seal.to_hex().into_bytes(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_voice_edit_keys_are_rejected_before_schema_validation() {
        let error = otohane_io::edit_v4::decode(br#"{"voices":{}, "voices":{}}"#, &BTreeMap::new())
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "duplicate JSON object key: voices");
    }

    #[test]
    fn ear_review_and_speaker_build_round_trip_without_changing_bytes() {
        let finding = otohane_render::soundcraft::render::EarFinding {
            check: "se_qc".into(),
            speaker: "a".into(),
            block_id: "b0001".into(),
            ear: "L".into(),
            range: [10, 20],
            target_pcm: "pcm1".into(),
        };
        let ear = EarReview::new(&finding).unwrap();
        assert_eq!(
            serde_json::to_string(&ear).unwrap(),
            r#"{"finding":{"check":"se_qc","speaker":"a","block_id":"b0001","ear":"L","range":[10,20],"target_pcm":"pcm1"},"id":"se_qc.a.b0001.L.10-20","fingerprint":"2925ba6748881275b25d996e9a76127723d3bcff72d6c9cb10eb8494998b4b91","acceptance":null}"#
        );
        let gain = SpeakerGain {
            recording_session: "room".into(),
            normal_lufs: -23.,
            offset_db: 1.5,
        };
        assert_eq!(
            serde_json::to_string(&gain).unwrap(),
            r#"{"recording_session":"room","normal_lufs":-23.0,"offset_db":1.5}"#
        );
        let build = SpeakerBuild {
            project: "p".into(),
            projection_sha256: "a".repeat(64),
            settings: BTreeMap::new(),
            measurements: BTreeMap::new(),
            ears: vec![ear],
            gains: BTreeMap::from([("a".into(), gain)]),
        };
        let bytes = serde_json::to_vec_pretty(&build).unwrap();
        let decoded: SpeakerBuild = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(serde_json::to_vec_pretty(&decoded).unwrap(), bytes);
    }

    #[test]
    fn gain_track_identity_excludes_locator_paths() {
        let lane = |archive: &str, map: &str, heard: Option<&str>| GainLane {
            archive_root: PathBuf::from(archive),
            analysis_id: ContentHash::from([1; 32]),
            settings: ContentHash::from([2; 32]),
            snapshot: ContentHash::from([3; 32]),
            map: PathBuf::from(map),
            map_sha256: ContentHash::from([4; 32]),
            heard: heard.map(PathBuf::from),
            heard_sha256: Some("aa".repeat(32)),
            session: "booth".into(),
            reference_lufs: Some(-24.0),
        };
        let first = GainTrack {
            ledger: PathBuf::from("/dir-a/edit.json"),
            decisions: ContentHash::from([5; 32]),
            lanes: BTreeMap::from([(
                "a".into(),
                lane(
                    "/dir-a/analysis",
                    "/dir-a/map.json",
                    Some("/dir-a/facts.json"),
                ),
            )]),
        };
        let second = GainTrack {
            ledger: PathBuf::from("/dir-b/nested/edit.json"),
            decisions: ContentHash::from([5; 32]),
            lanes: BTreeMap::from([(
                "a".into(),
                lane(
                    "/dir-b/analysis",
                    "/dir-b/map.json",
                    Some("/dir-b/facts.json"),
                ),
            )]),
        };
        assert_eq!(
            serde_json::to_vec(&GainTrackIdentity::from(&first)).unwrap(),
            serde_json::to_vec(&GainTrackIdentity::from(&second)).unwrap()
        );
    }
}
