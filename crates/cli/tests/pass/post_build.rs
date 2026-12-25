use super::support::*;
use otohane_cli::pass;
use otohane_plan::snapshot::AudioRole;
use serde_json::json;
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
};

fn intake_fixture(root: &Path) -> std::path::PathBuf {
    let work = coverage_work(root, "", "おはよう。");
    add_intake_marker(&work);
    work
}

fn intake_analyze(root: &Path, work: &Path) -> (PathBuf, PathBuf) {
    let out = root.join("analysis");
    let report = recording_report(
        root,
        work,
        "analyze",
        &cli_args!["--intake", "--out", out],
        0,
    );
    (out, reported_file(&report, "line-coverage.json").to_owned())
}

fn edit_map(root: &Path, work: &Path) -> (PathBuf, serde_json::Value) {
    let analysis = root.join("edit-analysis");
    let map = root.join("map");
    let run = |verb, args: &[&OsStr]| {
        let command = recording_env_command(root.join("recording.json"));
        cli_report(command, root, work, verb, args, 0)
    };
    run("analyze", &cli_args!["--out", analysis]);
    let result = run(
        "map",
        &cli_args!["--track", "Tr1", "--analysis", analysis, "--out", map],
    );
    (map, result)
}

#[test]
fn build_with_intake_reports_unmeasured_fallback_rows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = intake_fixture(root);
    let (intake, _) = intake_analyze(root, &work);

    let config = work.join("otohane.yaml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        format!(
            "{}\nse_labels: does-not-exist.yml\n",
            text.replace("{edit: raw.wav, marker: marker.wav}", "{edit: raw.wav}")
        ),
    )
    .unwrap();

    let report = recording_report(
        root,
        &work,
        "build",
        &cli_args![
            "--edit",
            "edit.json",
            "--map",
            "map.json",
            "--intake-analysis",
            intake
        ],
        4,
    );
    let track = &report["tracks"][0];
    let error = track["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("does-not-exist.yml") || error.contains("se_labels"),
        "input failure must name the missing settings asset: {error}"
    );
    assert!(
        !work.join("build").exists(),
        "no build output on input failure"
    );
    let inspection = &track["acceptance_inspection"];
    assert_fields(
        inspection,
        json!({"schema": "otohane.acceptance-inspection.v1", "final_voice": "unmeasured"}),
    );
    assert!(inspection["reason"].is_string());
    let binding = &inspection["binding"];
    assert_eq!(binding["coverage_origin"], "explicit_intake");
    for key in [
        "coverage_sha256",
        "explicit_intake_sha256",
        "coverage_snapshot_sha256",
        "coverage_script_sha256",
        "source_sha256",
    ] {
        assert_eq!(
            binding[key].as_str().map(str::len),
            Some(64),
            "{key}: {binding}"
        );
    }
    let rows = array(&inspection["rows"]);
    assert_eq!(rows.len(), 9, "{inspection}");
    assert!(rows.iter().all(|row| row["final_voice"] == "unmeasured"));
    assert!(rows.iter().any(|row| row["recording_line_number"] == 4));
    let findings = array(&inspection["findings"]);
    assert!(
        findings
            .iter()
            .any(|finding| finding["recommendation"] == "production_dependency"),
        "{findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding["recommendation"] == "rerecord"),
        "an unmeasured build must never recommend rerecord: {findings:?}"
    );

    fs::write(
        &config,
        "work_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: raw.wav}\n",
    )
    .unwrap();
    let script = work.join("script.txt");
    let text = fs::read_to_string(&script).unwrap();
    fs::write(&script, text.replace("[SE: ghost停止]\n", "")).unwrap();
    let hash = file_sha(&work.join("raw.wav"));
    save_json(
        root.join("asr.json"),
        &recorded_verified(hash, FRAMES, &[("お疲れさまでした。", 24000, 48000)]),
    );

    let (map, _) = edit_map(root, &work);
    let draft = map.join("edit.draft.json");
    let catalog = map.join("map.json");
    let report = recording_report(
        root,
        &work,
        "build",
        &cli_args![
            "--edit",
            draft,
            "--map",
            catalog,
            "--intake-analysis",
            intake
        ],
        2,
    );
    let track = &report["tracks"][0];
    assert!(
        array(&track["reasons"]).iter().any(|reason| {
            reason["kind"] == "edit_finding" && reason["detail"]["blocking"] == true
        }),
        "{track}"
    );
    let inspection = &track["acceptance_inspection"];
    assert_eq!(inspection["final_voice"], "unmeasured");
    assert_eq!(inspection["binding"]["coverage_origin"], "explicit_intake");
    assert_eq!(array(&inspection["rows"]).len(), 9);
    let findings = array(&inspection["findings"]);
    assert!(
        findings
            .iter()
            .any(|finding| finding["recommendation"] == "editor_fix"),
        "{findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding["recommendation"] == "rerecord"),
        "{findings:?}"
    );
}

#[test]
fn build_rejects_stale_intake_analysis() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = intake_fixture(root);
    let (intake, coverage_path) = intake_analyze(root, &work);
    let config = work.join("otohane.yaml");
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace("{edit: raw.wav, marker: marker.wav}", "{edit: raw.wav}"),
    )
    .unwrap();

    assert!(coverage_path.is_file(), "intake coverage missing");
    let mut bytes = fs::read(&coverage_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] = if bytes[last] == b'0' { b'1' } else { b'0' };
    fs::write(&coverage_path, bytes).unwrap();

    fs::write(work.join("script.txt"), "お疲れさまでした。\n").unwrap();
    let (map, mapped) = edit_map(root, &work);
    let ledger = root.join("edit.json");
    let catalog = map.join("map.json");
    save_json(&ledger, &keep_edit(&map, &mapped));
    let report = recording_report(
        root,
        &work,
        "build",
        &cli_args![
            "--edit",
            ledger,
            "--map",
            catalog,
            "--intake-analysis",
            intake
        ],
        4,
    );
    assert_ne!(report["status"], "complete");
    let inspection = &report["tracks"][0]["acceptance_inspection"];
    assert_fields(
        inspection,
        json!({"final_voice": "unmeasured", "reason": "intake_analysis_unavailable"}),
    );
    assert!(
        inspection["rows"].as_array().is_none_or(Vec::is_empty),
        "stale intake rows must not be substituted: {inspection}"
    );
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn intake_covered_take_dropped_by_edit_is_editor_fix() {
    use std::collections::BTreeMap;

    use otohane_plan::{
        interval::SourceRange,
        observation::{AsrPositionEvidence, AsrSegment, ObservationState, ObservationValue},
    };

    let binary = binary();
    let make = || {
        Fixture::with_prepared(false, false, 48_960, write_wav, |work| {
            fs::write(
                work.join("script.txt"),
                "台詞です\n[ト書き: 間]\nおんど。\n別の台詞です\n",
            )
            .unwrap();
            prepared(work)
        })
    };
    let plain = make();
    let first = plain.finish(&binary);
    assert_eq!(first.status.exit_code(), 2, "{:?}", first.reasons);

    let intake = make();

    let work = intake.root.path();
    let script_path = work.join("script.txt");
    let edited_script = fs::read_to_string(&script_path).unwrap();
    fs::write(&script_path, "台詞です\nおんど。\n別の台詞です\n").unwrap();
    let recording = prepared(work);
    fs::write(&script_path, edited_script).unwrap();

    let clock = recording.snapshot.bundle().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let mut transcript = intake.transcript();
    transcript.segments.insert(
        1,
        AsrSegment {
            text: "おんど。".into(),
            range: range(190_000, 205_000),
            position: AsrPositionEvidence::ProviderVerified,
        },
    );
    let asr = recorded(
        &recording,
        "asr",
        ObservationValue::Asr(transcript),
        BTreeMap::new(),
    );
    let envelope_payload = match intake.envelope.state() {
        ObservationState::Observed(ObservationValue::Envelope(envelope)) => envelope.clone(),
        _ => panic!("fixture envelope observation"),
    };
    let envelope = recorded(
        &recording,
        "envelope",
        ObservationValue::Envelope(envelope_payload),
        [
            ("window_samples".into(), "480".into()),
            ("hop_samples".into(), "480".into()),
        ]
        .into(),
    );
    let intake_dir = work.join("intake-analysis");
    let intake_id = pass::analyze_recorded(
        &recording,
        &asr,
        &envelope,
        &intake.audible,
        &intake.protected,
        None,
        &intake_dir,
    )
    .unwrap();
    let source = intake
        .track
        .snapshot
        .audio(AudioRole::Edit)
        .unwrap()
        .sha256();
    let coverage =
        pass::load_intake_coverage(&intake_dir, intake_id, "synthetic", "Tr1", source).unwrap();

    let mut options = intake.options(&binary);
    options.intake_coverage = Some(&coverage);
    let second = pass::finish_edit(
        &prepared(intake.root.path()),
        &intake.analysis,
        intake.analysis_id,
        &intake.edit(false),
        options,
        vec![],
    )
    .unwrap();
    assert_eq!(second.status.exit_code(), 2, "{:?}", second.reasons);
    assert_ne!(first.build_id, second.build_id);
    let build_id = second.build_id.unwrap();
    let second_dir = second.artifact.unwrap();

    let report = |dir: &Path| load_json(dir.join("build-report.json"));
    let first_dir = first.artifact.unwrap();
    let (first_report, second_report) = (report(&first_dir), report(&second_dir));
    assert_eq!(
        fs::read(first_dir.join("timeline.json")).unwrap(),
        fs::read(second_dir.join("timeline.json")).unwrap(),
        "timeline must not depend on the advisory intake artifact"
    );
    assert_eq!(
        first_report["output_wav_sha256"],
        second_report["output_wav_sha256"]
    );
    assert_eq!(first_report["checks"], second_report["checks"]);

    let inspection = &second_report["acceptance_inspection"];
    assert_eq!(inspection["final_voice"], "measured");
    assert_eq!(
        first_report["acceptance_inspection"]["binding"]["coverage_origin"],
        "editing_archive"
    );
    assert_eq!(inspection["binding"]["coverage_origin"], "explicit_intake");
    assert_eq!(
        inspection["binding"]["explicit_intake_sha256"],
        inspection["binding"]["coverage_sha256"]
    );
    let rows = array(&inspection["rows"]);
    let row = row_by(rows, "expected_text", "おんど。");
    assert_fields(
        row,
        json!({"recording_line_number": 2, "editing_line_number": 3}),
    );
    assert_ne!(row["recording_line_number"], row["editing_line_number"]);
    assert_fields(row, json!({"status": "covered", "final_voice": "missing"}));
    assert_eq!(array(&row["takes"]).len(), 1, "{row}");
    let take = &row["takes"][0];
    assert_eq!(take["source_frames"], json!([190_000, 205_000]), "{take}");
    assert!(
        take.get("projections")
            .is_none_or(|projections| { projections.as_array().is_some_and(Vec::is_empty) }),
        "dropped take must have no kept projection: {take}"
    );
    let findings = array(&inspection["findings"]);
    assert!(
        findings.iter().any(|finding| {
            finding["recommendation"] == "editor_fix"
                && finding["reason"] == "matching_take_not_adopted"
                && finding["alternatives"]
                    .as_array()
                    .is_some_and(|alts| alts.iter().any(|alt| alt == "move_before"))
        }),
        "dropped covered take must be editor_fix with move_before: {findings:?}"
    );
    assert!(
        findings.iter().any(|finding| {
            finding["check"] == "voice.cutcheck.source-ctc-boundary"
                && finding["recommendation"] == "production_dependency"
        }),
        "an unmeasured source boundary stays a production dependency: {findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding["check"] == "voice.cutcheck.script-match"),
        "rendered ASR outside the scope is not a dependency: {findings:?}"
    );
    assert!(
        !findings
            .iter()
            .any(|finding| finding["recommendation"] == "rerecord"),
        "{findings:?}"
    );

    let active = second_dir.join("edit.json");
    let status = pass::check_published_edit(
        &prepared(intake.root.path()),
        &intake.analysis,
        intake.analysis_id,
        checked_edit(&active),
        intake.options(&binary),
        build_id,
        false,
    )
    .unwrap();
    assert_eq!(status.build_id, Some(build_id));
    let third = intake.finish(&binary);
    assert!(third.artifact.is_some(), "{:?}", third.reasons);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn build_renders_processed_repair_without_rerecord() {
    use otohane_dsp::synchronization::SyncProfile;
    use otohane_io::{
        snapshot::ProfileInput,
        work::{PrepareOptions, Work},
    };

    fn noise_sample(frame: i64) -> i16 {
        let mut seed = (frame as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(0x243F_6A88_85A3_08D3);
        seed ^= seed >> 30;
        seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        seed ^= seed >> 27;
        seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB);
        seed ^= seed >> 31;
        ((((seed >> 16) as u16) as i32 - 32_768) / 16) as i16
    }
    fn write_raw(path: &Path, _: bool, _: f64, _: i64) {
        write_wav_samples(path, |frame| {
            if (12_000..15_000).contains(&frame) {
                0
            } else {
                noise_sample(frame)
            }
        });
    }

    let binary = binary();
    let raw = Fixture::with_prepared(false, false, 48_960, write_raw, prepared);
    let processed = Fixture::with_prepared(false, false, 48_960, write_raw, |work| {
        write_wav_samples(&work.join("repaired.wav"), noise_sample);
        let yaml = work.join("otohane.yaml");
        let text = fs::read_to_string(&yaml).unwrap();
        fs::write(
            &yaml,
            text.replace(
                "audio: {edit: edit.wav}",
                "audio: {edit: edit.wav, processed: repaired.wav}",
            ),
        )
        .unwrap();
        Work::load(work)
            .unwrap()
            .prepare_track_with_context(
                "Tr1",
                PrepareOptions {
                    clock_id: 7,
                    profile: ProfileInput {
                        id: "synthetic".into(),
                        version: "v1".into(),
                        path: work.join("profile.json"),
                    },
                    catalog_path: None,
                    catalog: &[],
                    sync_profile: Some(SyncProfile {
                        window_frames: 512,
                        search_lag_frames: 12,
                        min_ac_rms: 0.01,
                        min_correlation: 0.8,
                        min_phat_peak_margin: 0.04,
                        min_correlation_margin: 0.04,
                    }),
                },
                &otohane_io::work::PreparationContext::new(None),
            )
            .unwrap()
    });

    let build = |fixture: &Fixture| {
        fixture
            .build_edit(
                fixture.analysis_id,
                &fixture.edit(false),
                fixture.options(&binary),
            )
            .unwrap()
    };
    let raw_out = build(&raw);
    let processed_out = build(&processed);
    let raw_dir = raw_out.artifact.expect("raw build must publish");
    let processed_dir = processed_out
        .artifact
        .expect("processed build must publish");
    let report = |dir: &Path| load_json(dir.join("build-report.json"));
    let (raw_report, processed_report) = (report(&raw_dir), report(&processed_dir));

    let raw_inspection = &raw_report["acceptance_inspection"];
    let processed_inspection = &processed_report["acceptance_inspection"];
    let processed_sha =
        otohane_io::snapshot::hash_path(&processed.root.path().join("repaired.wav")).unwrap();
    assert_eq!(
        processed_inspection["binding"]["render_source_sha256"],
        processed_sha.to_hex()
    );
    assert_ne!(
        raw_inspection["binding"]["render_source_sha256"],
        processed_inspection["binding"]["render_source_sha256"],
        "processed render source must differ from the raw edit"
    );
    assert_ne!(
        raw_inspection["binding"]["voice_pcm_sha256"],
        processed_inspection["binding"]["voice_pcm_sha256"],
        "repaired PCM must change the voice binding"
    );
    assert_eq!(
        raw_inspection["binding"]["coverage_origin"],
        "editing_archive"
    );
    assert_eq!(
        processed_inspection["binding"]["coverage_origin"],
        "editing_archive"
    );
}
