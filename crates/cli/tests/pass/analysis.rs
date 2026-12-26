use super::support::*;
use otohane_cli::workflow::OutcomeReason;
use otohane_plan::{
    decisions::{DiscoveryGroupKindInput, Id},
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrPositionEvidence, Observation, ObservationInput, ObservationOrigin, ObservationState,
        ObservationValue,
    },
};
use serde_json::json;
use std::{collections::BTreeMap, fs, path::Path};

#[test]
fn unverified_asr_keeps_its_script_line_without_placing_it() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = recorded_work(
        root,
        "あしたはいいてんきですね\nやっほぉーーーー——ッ\n",
        json!([
            {"text":"あしたはいいてんきですね","range":[0,96000],"position_verified":true},
            {"text":"やほぉ…","range":[144000,240000],"position_verified":false},
        ]),
    );
    fs::write(work.join("profile.json"), b"{}").unwrap();
    let out = root.join("analysis");
    let report = recording_report(root, &work, "analyze", &cli_args!["--out", out], 0);
    let file = artifact_path(&report, 0);
    let document = load_json(file);
    let shout = &document["dialogue"][1]["dialogue_id"];
    let segment = &document["observations"][0]["segments"][1];
    assert_fields(
        segment,
        json!({"dialogue_id":shout,"position_verified":false}),
    );
    let track = prepared(&work);
    let archive = read_archive(file.parent().unwrap(), &track.snapshot);
    let decoded = archive.source_asr.as_deref().unwrap();
    assert_eq!(
        decoded[0].dialogue_id.as_deref(),
        document["dialogue"][0]["dialogue_id"].as_str()
    );
    assert!(
        decoded[1].dialogue_id.is_none(),
        "an unverified segment must not place its line"
    );
}

#[test]
fn intake_analyze_reports_per_line_reading_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = coverage_work(root, "トラック１：夜明け\n", "おはよ。");
    let out = root.join("analysis");
    let command = recording_env_command(root.join("recording.json"));
    let rejected = public_cli(command, root, &work, "analyze", &cli_args!["--out", out]);
    assert!(
        !rejected.status.success(),
        "unbound SE stop unexpectedly accepted"
    );
    add_intake_marker(&work);
    let report = recording_report(
        root,
        &work,
        "analyze",
        &cli_args!["--intake", "--out", out],
        0,
    );
    let document = load_json(reported_file(&report, "line-coverage.json"));
    assert_eq!(document["schema"], "otohane.line-coverage.v1");
    for key in ["snapshot_sha256", "script_sha256", "source_sha256"] {
        assert_eq!(document[key].as_str().unwrap().len(), 64, "{key}");
    }
    assert_eq!(document["sample_rate"], json!(48_000));
    let rows = array(&document["rows"]);
    assert_eq!(rows.len(), 9, "{document}");
    assert!(!rows
        .iter()
        .any(|row| row["expected_text"].as_str().unwrap().contains("SE")));
    let row = |text| row_by(rows, "expected_text", text);
    let unrecorded = row("長い一度だけの未収録行");
    assert_eq!(unrecorded["line_number"], json!(2));
    assert!(rows
        .iter()
        .all(|row| row["expected_text"].as_str().unwrap() != "トラック１：夜明け"));
    assert_fields(
        unrecorded,
        json!({"status": "uncertain", "reason": "no_unique_asr_binding", "takes": []}),
    );
    let kanji = row("お疲れさまでした。");
    assert_fields(
        kanji,
        json!({"status": "uncertain", "reason": "reading_unavailable"}),
    );
    assert_eq!(array(&kanji["takes"]).len(), 1);
    let covered = row("こんばんは。");
    assert_fields(
        covered,
        json!({"status": "covered", "reason": "matching_take"}),
    );
    let takes = array(&covered["takes"]);
    assert_eq!(takes.len(), 2, "{takes:?}");
    let exact = row_by(takes, "observed_text", "こんばんは。");
    assert_fields(
        exact,
        json!({"status": "covered", "expected_kana": "こんばんは", "observed_kana": "こんばんは"}),
    );
    assert!(exact["source_frames"].is_array());
    let wrong = row_by(takes, "observed_text", "こんぱんは。");
    assert_fields(
        wrong,
        json!({"status": "mismatch", "observed_kana": "こんぱんは"}),
    );
    assert!(wrong["difference"].is_object());
    for (text, status, observed) in [
        ("あしたははれです。", "partial", "あしたはれです"),
        ("おんど。", "mismatch", "おんと"),
        ("うん、えへへ。", "covered", "うん"),
    ] {
        let item = row(text);
        assert_eq!(item["status"], status);
        assert_eq!(item["takes"][0]["observed_kana"], observed);
    }
    assert_eq!(row("うん、えへへ。")["takes"][0]["expected_kana"], "うん");
    let performance = row_by(rows, "kind", "performance");
    assert_fields(
        performance,
        json!({"expected_text": "叫び", "status": "uncertain", "reason": "performance_unmeasured"}),
    );
    let repeats: Vec<_> = rows
        .iter()
        .filter(|row| row["expected_text"] == "おはよう。")
        .collect();
    assert_eq!(repeats.len(), 2, "{document}");
    let mut occurrences: Vec<_> = repeats
        .iter()
        .map(|row| row["text_occurrence"].as_u64().unwrap())
        .collect();
    occurrences.sort_unstable();
    assert_eq!(occurrences, vec![1, 2]);
    for row in repeats {
        assert_fields(row, json!({"status": "covered", "reason": "matching_take"}));
        let takes = array(&row["takes"]);
        assert_eq!(takes.len(), 1, "{takes:?}");
        assert_fields(
            &takes[0],
            json!({"status": "covered", "observed_kana": "おはよ"}),
        );
        assert!(takes[0]["source_frames"].is_array());
    }
    for row in rows {
        assert_fields(
            row,
            json!({"adopted_source_frames": null, "final_voice": "unmeasured"}),
        );
        for observation in array(&row["observations"]) {
            assert_eq!(observation["ctc"], "not_measured");
        }
    }
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn retained_dialogue_gap_uses_nonlexical_observations() {
    let binary = binary();
    let fixture = Fixture::new();
    let make_asr = |position| {
        let mut transcript = verified_transcript(
            &fixture.track,
            &[
                ("台詞です", 0, 48_000),
                ("吐息", 144_000, 146_400),
                ("別の台詞です", 336_000, FRAMES),
            ],
        );
        transcript.segments[1].position = position;
        transcript
            .unaligned
            .push(otohane_plan::observation::UnalignedText {
                text: "台詞です。別の台詞です。".into(),
                window: fixture.track.snapshot.bundle().extent(),
            });
        transcript_observation(&fixture.track, transcript)
    };
    for position in [
        AsrPositionEvidence::ProviderVerified,
        AsrPositionEvidence::Unverified,
    ] {
        let id = fixture.analyze_asr(&make_asr(position), None).unwrap();
        let dir = fixture.analysis.join(id.to_hex());
        let gap_inputs = load_json(dir.join("dialogue-gap-inputs.json"));
        assert_eq!(gap_inputs["coverage"], json!([[0, FRAMES]]));
        let archive = fixture.archived(id);
        assert!(archive.input.candidate_groups.iter().all(|question| {
            matches!(question.kind, DiscoveryGroupKindInput::SpanGroup { .. })
        }));
        let build = fixture
            .build_edit(
                id,
                &voice_edit(&archive, &[], &[]),
                fixture.options(&binary),
            )
            .unwrap();
        let artifact = build
            .artifact
            .unwrap_or_else(|| panic!("{:?}", build.reasons));
        let report = load_json(artifact.join("build-report.json"));
        let (check_id, gap) = report["checks"]
            .as_object()
            .unwrap()
            .iter()
            .find(|(_, item)| item["check_id"] == "voice.dialogue-gap")
            .expect("the two retained lines yield a required gap measurement");
        assert_eq!(gap["required"], true);
        assert_eq!(
            gap["pcm_sha256"],
            report["checks"]["voice.geometry"]["pcm_sha256"]
        );
        assert_eq!(gap["timeline_sha256"], report["timeline_sha256"]);
        assert_eq!(gap["state"], "measured");
        assert!(!build
            .reasons
            .contains(&OutcomeReason::RequiredUnmeasured(check_id.clone())));
        assert_fields(
            &gap["value"],
            json!({"source_gap": [48_000, 336_000], "longest_without_vocal": [146_400, 336_000]}),
        );
        assert!(array(&gap["findings"]).is_empty());
        println!("retained dialogue gap with {position:?} breath: {gap}");
    }
}

#[test]
fn analysis_rejects_audible_signal_omitted_by_the_caller() {
    let mut fixture = Fixture::new();
    fixture.audible = DisjointSpans::empty(fixture.audible.clock());
    fixture.analysis = fixture.root.path().join("unpublished-analysis");
    let error = fixture.analyze_asr(&fixture.asr, None).unwrap_err();
    assert!(error.to_string().contains("omit signal measured"));
    assert!(!fixture.analysis.exists());
}

#[test]
fn analysis_reuses_identical_output_and_commits_changed_evidence_under_a_new_id() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.analyze_asr(&fixture.asr, None).unwrap(),
        fixture.analysis_id
    );
    assert_eq!(fs::read_dir(&fixture.analysis).unwrap().count(), 1);
    fixture.protected = fixture.spans(&[(47_040, 48_960), (335_040, 336_480)]);
    assert_ne!(
        fixture.analyze_asr(&fixture.asr, None).unwrap(),
        fixture.analysis_id
    );
    assert_eq!(fs::read_dir(&fixture.analysis).unwrap().count(), 2);
}

#[test]
fn ordinary_dialogue_bindings_are_archived_from_the_same_observations() {
    use otohane_plan::observation::{ObservationProvenance, ObservationProvenanceInput};

    let fixture = Fixture::with_prepared(false, false, 48_960, write_wav, |root| {
        fs::write(
            root.join("script.txt"),
            "はじめのことばです\nここでよるがあけます\n",
        )
        .unwrap();
        prepared(root)
    });
    let snapshot = &fixture.track.snapshot;
    let clock = snapshot.bundle().clock();
    let mut transcript = fixture.transcript();
    transcript.segments[0].text = "はじめのことばです".into();
    transcript.segments[1].text = "ここでよるがあけます".into();
    let positions = [(0, 48_000), (336_000, FRAMES)]
        .into_iter()
        .enumerate()
        .map(|(i, (start, end))| {
            (
                fixture.track.script.lines[i].id.clone(),
                vec![SourceRange::from_values(clock, start, end).unwrap()],
            )
        })
        .collect();
    let mut evidence_ids = Vec::new();
    for (acquisition, origin) in [
        ("server", ObservationOrigin::Live),
        ("local", ObservationOrigin::Live),
        ("replay", fixture.asr.origin().unwrap()),
    ] {
        let provenance = ObservationProvenanceInput {
            environment: BTreeMap::from([("acquisition".into(), acquisition.into())]),
            output_hashes: BTreeMap::new(),
            raw_identity: None,
        };
        let asr = Observation::new(
            ObservationInput {
                id: fixture.asr.id().as_str().into(),
                snapshot_id: snapshot.identity(),
                subject: fixture.asr.subject().clone(),
                method: fixture.asr.method().cloned(),
                origin: Some(origin),
                state: ObservationState::Observed(ObservationValue::Asr(transcript.clone())),
                provenance: Some(ObservationProvenance::new(provenance).unwrap()),
            },
            snapshot,
        )
        .unwrap();
        let id = if acquisition == "local" {
            fixture.measure(&asr, &fixture.protected, &[], &fixture.analysis)
        } else {
            fixture.analyze_asr(&asr, None)
        }
        .unwrap();
        evidence_ids.push(id);
        assert_eq!(fixture.archived(id).dialogue_positions, positions);
    }
    assert!(evidence_ids.windows(2).all(|pair| pair[0] != pair[1]));
    println!("server/local/replay source ranges 0..48000 and 336000..384000 agree, with separate provenance and no automatic edit");
}

#[test]
fn gap_evidence_reaches_the_analysis_report_with_one_protected_edge() {
    use otohane_plan::gap_discovery::{AdditionalEvidenceKind, IndependentGapEvidence};

    let fixture = Fixture::new();
    let snapshot = &fixture.track.snapshot;
    let clock = snapshot.bundle().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let left_only = DisjointSpans::new(clock, vec![range(47_520, 48_960)]).unwrap();
    let analyze = |asr: &Observation, evidence: &[IndependentGapEvidence]| {
        let id = fixture
            .measure(asr, &left_only, evidence, &fixture.analysis)
            .unwrap();
        load_json(fixture.analysis.join(id.to_hex()).join("analysis.json"))
    };
    let document = analyze(&fixture.asr, &[]);
    assert!(document.get("unprotected_gaps").is_none());
    assert_eq!(array(&document["candidate_groups"]).len(), 1);
    let mut short = fixture.transcript();
    short.segments[1].range = range(200_000, FRAMES);
    let asr = recorded(
        &fixture.track,
        "short-asr",
        ObservationValue::Asr(short),
        BTreeMap::new(),
    );
    let evidence = IndependentGapEvidence {
        snapshot_id: snapshot.identity(),
        observation_id: Id::parse("detector".into()).unwrap(),
        range: range(144_000, 145_920),
        kind: AdditionalEvidenceKind::IndependentNonPerformance,
        method: snapshot.profile().clone(),
        origin: ObservationOrigin::Live,
        reason: "別の観測で収録外の音を検出".into(),
    };
    let document = analyze(&asr, &[evidence]);
    assert_eq!(array(&document["candidate_groups"]).len(), 1);
    assert_eq!(
        document["independent_gap_evidence"][0]["observation_id"],
        "detector"
    );
    assert_eq!(
        document["independent_gap_evidence"][0]["candidate_ids"],
        document["candidate_groups"][0]["candidate_ids"],
    );
    println!("independent evidence binds short source 144000..145920; missing right protection at 48000..336000 is reported and exits 2 before rendering");
}

#[test]
fn verified_wav_analysis_derives_envelope_and_stereo_marker_pulses() {
    let mut fixture = Fixture::new();
    let work = fixture.root.path();
    let config = work.join("otohane.yaml");
    let text = fs::read_to_string(&config).unwrap();
    save_json(
        work.join("recording.json"),
        &recording_inputs("synthetic", "unused", json!({})),
    );
    let check = |expected| recording_report(work, work, "check", &[], expected);
    let complete = json!({"stage":"check","status":"complete"});
    assert_fields(&check(0), complete.clone());
    let changed = text.replace(
        "audio: {edit: edit.wav}",
        "audio: {edit: edit.wav, marker: marker.wav}\nmarker_detection: {threshold: 0.25, min_gap_frames: 1}",
    );
    fs::write(&config, changed).unwrap();
    let edit_path = work.join("edit.wav");
    let mut edit = fs::read(&edit_path).unwrap();
    for frame in (48_960..144_000).chain(146_400..335_040) {
        let value: i16 = if frame % 2 == 0 { 32 } else { -32 };
        edit[44 + 4 * frame..48 + 4 * frame].copy_from_slice(&value.to_le_bytes().repeat(2));
    }
    fs::write(edit_path, edit).unwrap();
    let write_marker = |head| {
        let bytes = io_fixture::pcm(
            io_fixture::Container::Riff,
            super::support::RATE,
            2,
            16,
            FRAMES as usize,
            |frame, channel| match (frame, channel) {
                (0, 0) => head,
                (16_382 | 16_383 | 16_385 | 16_386, 0) => 20_000,
                (16_382, 1) => -20_000,
                _ => 0,
            },
        );
        fs::write(work.join("marker.wav"), bytes).unwrap();
    };
    write_marker(0);
    assert_fields(&check(0), complete);
    fixture.track = prepared(work);
    let asr = transcript_observation(&fixture.track, fixture.transcript());
    let output = work.join("measured");
    let analyze = || fixture.measure(&asr, &fixture.protected, &[], &output);
    let id = analyze().unwrap();
    let archive = output.join(id.to_hex());
    let archived = read_archive(&archive, &fixture.track.snapshot);
    let document: serde_json::Value = serde_json::from_slice(&archived.bytes).unwrap();
    let envelope = &document["observations"][1];
    assert_eq!(envelope["kind"], "envelope");
    let envelope_method = &envelope["method"]["parameters"];
    assert_fields(
        envelope_method,
        json!({
            "window_samples":"960", "calibration_status":"legacy-unvalidated","quiet_margin_db":"6",
            "editing_profile_sha256":fixture.track.snapshot.profile().hash().to_hex()
        }),
    );
    let cutoff: f64 = envelope_method["threshold_dbfs"]
        .as_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((cutoff - (-54.205_997)).abs() < 0.000_02);
    assert_eq!(document["observations"][2]["state"], "observed");
    let marker_method = &document["observations"][2]["method"]["parameters"];
    assert_fields(
        marker_method,
        json!({"settings_source": "otohane.yaml:marker_detection", "threshold": "0.25", "min_gap_frames": "1"}),
    );
    assert_eq!(
        document["observations"][2]["pulses"],
        json!([
            {"at": 16382, "start": 16382, "end": 16387, "channel": 0},
            {"at": 16382, "start": 16382, "end": 16383, "channel": 1},
        ])
    );
    assert!(array(&document["candidate_groups"])
        .iter()
        .all(|question| question["evidence"]["marker"] == "unavailable"));
    let acoustics = load_json(archive.join("acoustic-evidence.json"));
    assert_eq!(acoustics["quiet"][0], json!([48960, 144000]));
    write_marker(10_000);
    assert!(analyze()
        .unwrap_err()
        .to_string()
        .contains("differs from the recorded SHA-256"));
    let changed = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        changed.replace(
            "marker_detection: {threshold: 0.25, min_gap_frames: 1}\n",
            "",
        ),
    )
    .unwrap();
    let rejected = check(4);
    assert_eq!(rejected["status"], "not_run");
    let error = rejected["error"].as_str().unwrap();
    for detail in ["Tr1", "audio.marker", "marker_detection", "otohane.yaml"] {
        assert!(error.contains(detail), "missing {detail} in {error}");
    }
    println!("960-frame RMS envelope; nonzero gap silent below {cutoff:.3} dBFS; two per-channel Marker pulses at frame 16382; changed WAV and missing settings rejected");
}

#[test]
fn replay_analysis_writes_identical_artifacts_twice_without_live_inference() {
    let mut fixture = Fixture::new();
    assert!(
        matches!(fixture.asr.origin(), Some(ObservationOrigin::Replay { .. })),
        "the fixture must supply a replayed ASR observation"
    );
    let mut analyze = |directory: &Path| {
        fixture.analysis = directory.to_owned();
        fixture.analyze_asr(&fixture.asr, None).unwrap()
    };
    let first_dir = tempfile::tempdir().unwrap();
    let second_dir = tempfile::tempdir().unwrap();
    let first = analyze(first_dir.path());
    let second = analyze(second_dir.path());
    assert_eq!(first, second);
    let a = first_dir.path().join(first.to_hex());
    let b = second_dir.path().join(second.to_hex());
    for entry in fs::read_dir(&a).unwrap() {
        let entry = entry.unwrap();
        assert_eq!(
            fs::read(entry.path()).unwrap(),
            fs::read(b.join(entry.file_name())).unwrap()
        );
    }
    assert!(a.join("line-coverage.json").is_file());
    let analysis = load_json(a.join("analysis.json"));
    assert!(
        array(&analysis["observations"])
            .iter()
            .all(|observation| observation["origin"] == json!("replay")),
        "replay must not acquire live observations"
    );
}

#[test]
fn separate_recordings_bind_only_their_speakers_and_probe_archive() {
    speaker_workflow(None);
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn two_speaker_product_build_verify_review_probe_and_excerpt() {
    speaker_workflow(Some(binary().to_path_buf()));
}

fn speaker_workflow(soundcraft: Option<std::path::PathBuf>) {
    use std::{ffi::OsStr, process::Command};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("otohane.yaml"), "work_id: synthetic\noutput: build\ntracks: [Tr1]\nspeakers: [a,b]\nscript: script.yaml\naudio: {edit: '{speaker}.wav'}\n").unwrap();
    fs::write(root.join("script.yaml"), "schema: voice.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: おはよう}\n  - {id: b0002, kind: utterance, speaker: b, text: こんにちは}\n").unwrap();
    for (i, (speaker, text)) in [("a", "おはよう"), ("b", "こんにちは")]
        .into_iter()
        .enumerate()
    {
        let wav = root.join(format!("{speaker}.wav"));
        write_wav(&wav, false, 2000. + i as f64 * 400., 48000);
        if soundcraft.is_some() {
            super::support::write_wav_samples(&wav, |frame| {
                let seconds = frame as f64 / 48000.;
                let phase = std::f64::consts::TAU
                    * ((340. + 120. * i as f64) * seconds + 135. * seconds * seconds);
                let level = if speaker == "a" {
                    ((96000 - frame).max(frame - 120000) as f64 / 960.).clamp(0., 1.)
                } else {
                    1.
                };
                (2200. * level * (0.2 + 0.8 * ((seconds - 1.5) / 0.05).clamp(0., 1.)) * phase.sin())
                    as i16
            });
        }
        if soundcraft.is_some() && speaker == "a" {
            let mut bytes = fs::read(&wav).unwrap();
            let data = bytes.windows(4).position(|s| s == b"data").unwrap() + 8;
            for frame in bytes[data..].as_chunks_mut::<4>().0.iter_mut().take(960) {
                frame[2..].fill(0);
            }
            fs::write(&wav, bytes).unwrap();
        }
        let sha = otohane_io::snapshot::hash_path(&wav).unwrap().to_hex();
        let asr_range = if soundcraft.is_some() && speaker == "a" {
            [9600, 96000]
        } else {
            [0, 96000]
        };
        fs::write(root.join(format!("{speaker}.json")),json!({"schema":"otohane.v2-recorded-asr.v1","edit_sha256":sha,"coverage":[[0,FRAMES]],"segments":[{"text":text,"range":asr_range,"position_verified":true}]}).to_string()).unwrap();
    }
    fs::write(root.join("profile.json"), "{}").unwrap();
    let config = root.join("recording.json");
    fs::write(&config,json!({"schema":"otohane.v2-recorded-inputs.v1","profile_id":"synthetic","profile_version":"v1","default_profile":"profile.json","soundcraft":soundcraft.as_deref().unwrap_or(Path::new("unused")),"tracks":{"Tr1:a":{"asr":"a.json"},"Tr1:b":{"asr":"b.json"}}}).to_string()).unwrap();
    if soundcraft.is_some() {
        let work = root.join("otohane.yaml");
        fs::write(
            &work,
            format!(
                "{}se_labels: labels.yaml\n",
                fs::read_to_string(&work).unwrap()
            ),
        )
        .unwrap();
        fs::write(root.join("labels.yaml"),"pulse: {spatial_role: follow_actor, asset: effect, source_start_s: 0, source_end_s: 0.3}\n").unwrap();
        let script = root.join("script.yaml");
        fs::write(&script, "schema: voice.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - id: b0003\n    kind: unison\n    sync: per_line_speech_onset\n    lines:\n      - id: b0004\n        voices:\n          a: {id: b0001, text: おはよう, binaural: {angle: 90, distance_m: 0.1, voice: normal}, se_events: [{id: se0001, label: pulse, at: start, owner: a}]}\n          b: {id: b0002, text: こんにちは}\n").unwrap();
        write_wav(&root.join("effect.wav"), false, 100., 48000);
        fs::write(root.join("catalog.json"), "synthetic").unwrap();
        let mut settings: serde_json::Value =
            serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        settings["catalog"] = json!("catalog.json");
        settings["assets"] = json!([{"id":"effect","rate":48000,"channels":2,"frames":FRAMES,"path":"effect.wav","sha256":otohane_io::snapshot::hash_path(&root.join("effect.wav")).unwrap().to_hex()}]);
        let catalog = [super::support::asset(root, "effect", FRAMES)];
        for name in ["Tr1:a", "Tr1:b"] {
            let lane = super::support::prepare_catalog(root, name, "synthetic", Some(&catalog));
            super::support::record_source_ctc(root, &mut settings, name, &lane);
        }
        fs::write(&config, settings.to_string()).unwrap();
    }
    let call = |verb: &str, args: &[&OsStr], code| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_otohane"));
        command.env("OTOHANE_RECORDING", &config);
        public_report(public_cli(command, root, root, verb, args), verb, code)
    };
    call("check", &[], 0);
    let out = root.join("analysis");
    call("analyze", &["--out".as_ref(), out.as_os_str()], 0);
    for extra in [
        vec![],
        vec!["--speaker", "a"],
        vec!["--speaker", "a", "--boundary-edge", "side"],
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_otohane"));
        command.env("OTOHANE_RECORDING", &config);
        let mut args: Vec<&OsStr> = vec![
            "--track".as_ref(),
            "Tr1".as_ref(),
            "--from".as_ref(),
            "source".as_ref(),
            "--analysis".as_ref(),
            out.as_os_str(),
            "--range".as_ref(),
            "0:96".as_ref(),
        ];
        args.extend(extra.into_iter().map(OsStr::new));
        let rejected = public_cli(command, root, root, "probe", &args);
        assert!(!rejected.status.success());
    }
    let mut voices = serde_json::Map::new();
    for (speaker, id) in [("a", "b0001"), ("b", "b0002")] {
        let project = out.join(format!("synthetic_Tr1:voice:{speaker}"));
        let latest: String =
            serde_json::from_slice(&fs::read(project.join("latest.json")).unwrap()).unwrap();
        let doc: serde_json::Value =
            serde_json::from_slice(&fs::read(project.join(latest).join("analysis.json")).unwrap())
                .unwrap();
        assert_eq!(doc["dialogue"].as_array().unwrap().len(), 1);
        assert_eq!(doc["dialogue"][0]["dialogue_id"], id);
        let report = call(
            "probe",
            &[
                "--track".as_ref(),
                "Tr1".as_ref(),
                "--from".as_ref(),
                "source".as_ref(),
                "--speaker".as_ref(),
                speaker.as_ref(),
                "--boundary-edge".as_ref(),
                "start".as_ref(),
                "--analysis".as_ref(),
                out.as_os_str(),
                "--range".as_ref(),
                "0:96".as_ref(),
            ],
            0,
        );
        assert_eq!(report["speaker"], speaker);
        let mapdir = root.join(format!("map-{speaker}"));
        call(
            "map",
            &[
                "--track".as_ref(),
                "Tr1".as_ref(),
                "--speaker".as_ref(),
                speaker.as_ref(),
                "--analysis".as_ref(),
                out.as_os_str(),
                "--out".as_ref(),
                mapdir.as_os_str(),
            ],
            0,
        );
        let map: serde_json::Value =
            serde_json::from_slice(&fs::read(mapdir.join("map.json")).unwrap()).unwrap();
        let mut edit = super::support::keep_edit(&mapdir, &map);
        let allocations = if soundcraft.is_some() && speaker == "a" {
            let first = edit["segments"][0]["start"].clone();
            let last = edit["segments"][0]["end"].clone();
            let [left, right] = [96000, 120000].map(|frame| {
                let point = format!("mint:{}:{frame}", map["source"]["sha256"].as_str().unwrap());
                edit["boundaries"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"id":point,"frame":frame,"origin":"minted"}));
                point
            });
            edit["segments"] = json!([
                {"id":"head","kind":"use","start":first,"end":left,"lines":[id]},
                {"id":"pause","kind":"drop","start":left,"end":right,"reason":"wait","content":"silence","heard":covering_clip(&map, 96000, 120000)},
                {"id":"tail","kind":"use","start":right,"end":last}
            ]);
            edit["seam_crossfades"] =
                json!([{"left_segment":"head","right_segment":"tail","before_ms":5,"after_ms":5}]);
            json!([{"segment":"head","utterance_id":id,"src_start":0,"src_end":96000},{"segment":"tail","utterance_id":id,"src_start":120000,"src_end":FRAMES}])
        } else {
            json!([{"segment":"whole","utterance_id":id,"src_start":0,"src_end":FRAMES}])
        };
        voices.insert(
            speaker.into(),
            json!({"edit":edit,"allocations":allocations}),
        );
    }
    let edit = root.join("edit.json");
    fs::write(
        &edit,
        json!({"schema":"otohane.edit.v4","work_id":"synthetic","track":"Tr1","voices":voices})
            .to_string(),
    )
    .unwrap();
    let maps = root.join("map-{speaker}/map.json");
    let facts = root.join("drop-facts.json");
    let mut args = vec![
        OsStr::new("--edit"),
        edit.as_os_str(),
        "--map".as_ref(),
        maps.as_os_str(),
        "--analysis".as_ref(),
        out.as_os_str(),
    ];
    if soundcraft.is_some() {
        owner_confirm_drops(root, "Tr1", Some("a"), &edit, &facts);
        args.extend(os_args!["--drop-heard", facts]);
    }
    call("check", &args, 0);
    if soundcraft.is_some() {
        args.push("--draft".as_ref());
        let report = call("build", &args, 0);
        let mix = Path::new(report["tracks"][0]["artifacts"][0].as_str().unwrap());
        assert_eq!(
            report["tracks"][0]["draft_mix_sha256"],
            otohane_io::snapshot::hash_path(mix).unwrap().to_hex()
        );
        let mut reader = otohane_io::audio::AudioReader::open(mix).unwrap();
        let mut samples = vec![0.; 16384];
        let mut peak = 0_f64;
        loop {
            let n = reader.read_frames(&mut samples).unwrap();
            if n == 0 {
                break;
            }
            for s in &samples[..2 * n] {
                peak = peak.max(s.abs());
            }
        }
        assert!((-1.11..=-0.995).contains(&(20. * peak.log10())), "{peak}");
        let draft = Path::new(report["tracks"][0]["artifacts"][1].as_str().unwrap());
        let receipt: serde_json::Value = serde_json::from_slice(&fs::read(draft).unwrap()).unwrap();
        assert!(receipt["common_gain_db"].is_number());
        assert!(
            report["tracks"][0]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(
                    |r| r["detail"]["finding"]["kind"] == "se_pan_voice_mismatch"
                        && r["detail"]["finding"]["speaker"] == "a"
                ),
            "{report}"
        );
        assert!(
            report["tracks"][0]["reasons"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["detail"]["finding"]["kind"] == "se_word_gain_default"),
            "{report}"
        );
        let timeline: serde_json::Value =
            serde_json::from_slice(&fs::read(draft.with_file_name("timeline.json")).unwrap())
                .unwrap();
        let onset = |s: &str| {
            let c = &timeline["lanes"][s]["clips"][0];
            c["program"][0].as_i64().unwrap() + c["speech"][0][0].as_i64().unwrap()
                - c["source"][0].as_i64().unwrap()
        };
        assert_eq!(timeline["lanes"]["a"]["clips"][0]["program"][0], 0);
        assert_eq!(timeline["lanes"]["b"]["clips"][0]["program"][0], 9600);
        assert_eq!(onset("a"), 9600);
        assert_eq!(onset("b"), 9600);
        assert_eq!(timeline["se"][0]["pan"], 0.75);
        assert_eq!(receipt["gains"].as_object().unwrap().len(), 2);
        args.pop();
        let production = call("build", &args, 0);
        let published = Path::new(
            production["tracks"][0]["artifacts"][0]
                .as_str()
                .expect("published speaker QA"),
        );
        let sealed = published.join("build-report.json");
        let production_doc: serde_json::Value =
            serde_json::from_slice(&fs::read(&sealed).unwrap()).unwrap();

        assert_eq!(
            production_doc["speakers"]["measurements"]
                .as_object()
                .unwrap()
                .len(),
            2
        );
        let boundary = &production_doc["speakers"]["measurements"]["a"]["checks"]
            ["voice.cutcheck.source-ctc-boundary"];
        assert_eq!(boundary["state"], "measured");
        assert_eq!(
            boundary["value"]["edges"],
            json!([{"source_frame":96000,"crossing":null},{"source_frame":120000,"crossing":null}])
        );
        call("status", &[], 0);
        call("check", &["--build-report".as_ref(), sealed.as_os_str()], 0);
        let mut settings: serde_json::Value =
            serde_json::from_slice(&fs::read(&config).unwrap()).unwrap();
        for (speaker, text) in [("a", "おはよう"), ("b", "こんにちは")] {
            let qa = &production_doc["speakers"]["measurements"][speaker];
            let mut script = otohane_io::script::Script::load(&root.join("script.yaml")).unwrap();
            script.retain_voice(speaker).unwrap();
            let line = script
                .lines
                .iter()
                .find(|l| matches!(l.kind, otohane_io::script::LineKind::Dialogue(_)))
                .unwrap();
            let transcript = json!({"text":text,"times":(0..text.chars().count()).map(|i|0.2+i as f64*0.05).collect::<Vec<_>>()});
            use otohane_render::cutcheck::script::{
                PARAKEET_MODEL_SHA256, PARAKEET_VOCABULARY_SHA256,
            };
            use otohane_render::cutcheck::script::{
                PARAKEET_NORMALIZATION_VERSION, PARAKEET_PROVIDER_NAME, PREPROCESSING_VERSION,
            };
            let evidence = json!({"schema":"otohane.cutcheck-transcript-evidence.v1","snapshot_sha256":timeline["lanes"][speaker]["snapshot_sha256"],"timeline_sha256":production_doc["timeline_sha256"],"script_sha256":script.sha256,"edit_sha256":timeline["lanes"][speaker]["sha256"],"voice_pcm_sha256":qa["checks"]["voice.geometry"]["pcm_sha256"],"provider":PARAKEET_PROVIDER_NAME,"provider_model_sha256":PARAKEET_MODEL_SHA256,"provider_vocabulary_sha256":PARAKEET_VOCABULARY_SHA256,"provider_conditions_sha256":"c".repeat(64),"normalization":PARAKEET_NORMALIZATION_VERSION,"preprocessing":PREPROCESSING_VERSION,"output_tail_padding_frames":0,"script_kana":{line.line_number.to_string():text},"raw":transcript,"output":transcript});
            let name = format!("match-{speaker}.json");
            fs::write(root.join(&name), evidence.to_string()).unwrap();
            settings["tracks"][format!("Tr1:{speaker}")]["script_match"] = json!(name);
        }
        fs::write(&config, settings.to_string()).unwrap();
        let complete = call("build", &args, 0);
        let published = Path::new(complete["tracks"][0]["artifacts"][0].as_str().unwrap());
        let sealed = published.join("build-report.json");
        call("status", &[], 0);
        call("check", &["--build-report".as_ref(), sealed.as_os_str()], 0);
        let doc: serde_json::Value = serde_json::from_slice(&fs::read(&sealed).unwrap()).unwrap();
        let pack = root.join("verify");
        let mix_asr = root.join("mix-asr.json");
        fs::write(&mix_asr,json!({"schema":"otohane.verify.post-mix-asr.v1","mix_sha256":doc["output_wav_sha256"]["mix"],"build_id":doc["build_id"],"timeline_sha256":doc["timeline_sha256"],"coverage":[[0,timeline["program_frames"]]],"segments":[{"range":[0,96000],"text":"おはよう"}]}).to_string()).unwrap();
        let mut verify_args = vec![
            "--track".as_ref(),
            "Tr1".as_ref(),
            "--build-report".as_ref(),
            sealed.as_os_str(),
            "--out".as_ref(),
            pack.as_os_str(),
            "--post-mix-asr".as_ref(),
            mix_asr.as_os_str(),
        ];
        let verify = call("verify", &verify_args, 2);
        let answers = root.join("answers.json");
        fs::write(&answers,json!({"schema":"otohane.verify.answers.v1","build_id":doc["build_id"],"manifest_sha256":verify["manifest_sha256"],"verdicts":verify["missing_clip_ids"].as_array().unwrap().iter().map(|id|json!({"clip_id":id,"verdict":"pass"})).collect::<Vec<_>>()}).to_string()).unwrap();
        verify_args.extend(["--answers".as_ref(), answers.as_os_str()]);
        let reviewed = call("verify", &verify_args, 2);
        assert_eq!(reviewed["missing_clip_ids"], json!([]));
        assert_eq!(reviewed["non_passing_verdicts"], json!([]));
        assert_eq!(reviewed["mechanical_checks"]["blocking"], true);
        assert_eq!(
            reviewed["mechanical_checks"]["warnings"],
            json!([{"kind":"dropped_clips","state":"unmeasured","reason":"multi_speaker_dropped_clips_unmeasured","speakers":{"a":1}}])
        );
        let mix_pack = root.join("mix-pack");
        let packed = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .env("OTOHANE_HOME", root.join(".otohane"))
            .args(["pack", "mix", "--json", "--build-report"])
            .arg(&sealed)
            .arg("--out")
            .arg(&mix_pack)
            .output()
            .unwrap();
        assert!(packed.status.success(), "{packed:?}");
        let packed_doc: serde_json::Value = serde_json::from_slice(&packed.stdout).unwrap();
        assert_eq!(packed_doc["schema"], "otohane.pack.mix.v1");
        assert!(packed_doc["sections"].as_u64().unwrap() >= 1);
        let draft = &sealed;
        let mapping = call(
            "probe",
            &[
                "--from".as_ref(),
                "build".as_ref(),
                "--track".as_ref(),
                "Tr1".as_ref(),
                "--build-report".as_ref(),
                draft.as_os_str(),
                "--range".as_ref(),
                "96000:96001".as_ref(),
            ],
            0,
        );
        let segments = mapping["mapping"]["segments"].as_array().unwrap();
        assert_eq!(segments.len(), 3);
        assert_eq!(segments[0]["source"], json!([96000, 96001]));
        assert_eq!(segments[1]["source"], json!([120000, 120001]));
        assert_eq!(segments[2]["speaker"], "b");
        let probe_source = |edge: &str| {
            call(
                "probe",
                &[
                    "--track".as_ref(),
                    "Tr1".as_ref(),
                    "--from".as_ref(),
                    "source".as_ref(),
                    "--speaker".as_ref(),
                    "a".as_ref(),
                    "--boundary-edge".as_ref(),
                    edge.as_ref(),
                    "--build-report".as_ref(),
                    sealed.as_os_str(),
                    "--analysis".as_ref(),
                    out.as_os_str(),
                    "--range".as_ref(),
                    "120000:140000".as_ref(),
                ],
                0,
            )
        };
        let start_probe = probe_source("start");
        let end_probe = probe_source("end");
        assert_eq!(start_probe["boundary_edge"], "start");
        assert_eq!(start_probe["boundary_range"], json!([120000, 120001]));
        assert_eq!(end_probe["boundary_edge"], "end");
        assert_eq!(end_probe["boundary_range"], json!([139999, 140000]));
        assert_ne!(start_probe["boundary_window"], end_probe["boundary_window"]);
        assert_ne!(
            start_probe["boundary_segments"],
            end_probe["boundary_segments"]
        );
        assert!(start_probe["mapping"]["segments"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| s["speaker"] == "a" && s["program"] == json!([96000, 116000])));
        let excerpts = root.join("excerpt");
        call(
            "excerpt",
            &[
                "--from".as_ref(),
                "build".as_ref(),
                "--track".as_ref(),
                "Tr1".as_ref(),
                "--build-report".as_ref(),
                draft.as_os_str(),
                "--lines".as_ref(),
                "b0001-b0002".as_ref(),
                "--out".as_ref(),
                excerpts.as_os_str(),
            ],
            0,
        );
        assert!(excerpts.join("Lb0001-b0002.wav").is_file());
        let rejected = call(
            "excerpt",
            &[
                "--from".as_ref(),
                "build".as_ref(),
                "--track".as_ref(),
                "Tr1".as_ref(),
                "--build-report".as_ref(),
                draft.as_os_str(),
                "--lines".as_ref(),
                "b0001-b0001".as_ref(),
                "--out".as_ref(),
                root.join("unsafe").as_os_str(),
            ],
            4,
        );
        assert!(rejected
            .to_string()
            .contains("excerpt cuts an active voice"));
        let stem = published.join("soundcraft/voice_b.wav");
        let mut wave = fs::read(&stem).unwrap();
        let data = wave.windows(4).position(|bytes| bytes == b"data").unwrap() + 8;
        wave[data..].fill(0);
        fs::write(stem, wave).unwrap();
        let failure = call("verify", &verify_args, 4);
        assert!(
            failure.to_string().contains("bus_sum_mismatch"),
            "{failure}"
        );
    }
}

#[test]
fn standalone_resources_take_precedence_over_the_build_tree() {
    use otohane_foundation::config::Resource;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = recorded_work(&root, "おはよう。\n", json!([]));
    let config = root.join(".otohane/config");
    let resources = [Resource::Vocabulary, Resource::EditingProfile];
    use otohane_perception::setup::{digest, CTC_MODEL_REVISION};
    let model = root.join("model.onnx");
    fs::write(&model, b"model").unwrap();
    fs::write(
        root.join("model-manifest.json"),
        json!({
            "revision": CTC_MODEL_REVISION, "sha256": digest(&model).unwrap(),
            "precision": "fp32", "output": "logits", "stride": 320
        })
        .to_string(),
    )
    .unwrap();
    let ort = root.join("ort");
    fs::write(&ort, b"library").unwrap();
    let install = cli_command()
        .current_dir(&root)
        .env("OTOHANE_HOME", root.join(".otohane"))
        .env("OTOHANE_TEMP_ROOT", root.join("temp"))
        .env("OTOHANE_CTC_ONNX_DIR", &root)
        .env("ORT_DYLIB_PATH", ort)
        .args(["install", "--offline"])
        .output()
        .unwrap();
    assert!(install.status.success(), "{install:?}");
    let call = |verb: &str, args: &[&std::ffi::OsStr], expected| {
        let mut command = recording_env_command(root.join("recording.json"));
        command.current_dir(&root);
        cli_report(command, &root, &work, verb, args, expected)
    };
    let run = |expected| call("check", &[], expected);
    run(0);
    let analysis = |name: &str| {
        let report = call("analyze", &cli_args!["--out", root.join(name)], 0);
        load_json(reported_file(&report, "line-coverage.json"))["snapshot_sha256"].clone()
    };
    let shipped = analysis("shipped");
    let mut customized = Resource::Vocabulary.embedded().to_vec();
    customized.extend_from_slice("\n'市場' = {'しじょう'='いちば'}\n".as_bytes());
    fs::write(config.join(Resource::Vocabulary.name()), customized).unwrap();
    assert_ne!(analysis("customized"), shipped);
    fs::write(
        config.join(Resource::Vocabulary.name()),
        Resource::Vocabulary.embedded(),
    )
    .unwrap();
    assert_eq!(analysis("restored"), shipped);
    for resource in resources {
        let path = config.join(resource.name());
        fs::write(&path, "{}").unwrap();
        assert!(run(4).to_string().contains(resource.name()));
        fs::write(&path, resource.embedded()).unwrap();
    }
}

#[test]
fn invalid_vocabulary_stops_before_observation() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = recorded_work(
        &root,
        "おはよう。\n",
        json!([{"text":"もう一度。","range":[0,96000],"position_verified":true}]),
    );
    let config = root.join(".otohane/config");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir(config.join("vocabulary.toml")).unwrap();
    let audio = work.join("raw.wav");
    let out = root.join("out");
    for (verb, args) in [
        ("analyze", cli_args!["--out", out].to_vec()),
        (
            "transcript",
            cli_args!["--track", "Tr1", "--audio", audio, "--out", out].to_vec(),
        ),
        (
            "excerpt",
            cli_args![
                "--track", "Tr1", "--from", "final", "--audio", audio, "--lines", "1-1", "--out",
                out
            ]
            .to_vec(),
        ),
        (
            "build",
            cli_args!["--edit", "edit.json", "--map", "map.json"].to_vec(),
        ),
        ("check", vec![]),
        ("status", vec![]),
    ] {
        let command = recording_env_command(root.join("recording.json"));
        let report = cli_report(command, &root, &work, verb, &args, 4);
        let error = report["error"].as_str().unwrap_or_default();
        assert!(
            error.contains("vocabulary.toml") && error.contains("OTOHANE_HOME"),
            "{verb}: {report}"
        );
        assert!(!out.exists() && !work.join("build").exists(), "{verb}");
    }
}

#[test]
fn invalid_distributed_profile_names_its_location() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let work = recorded_work(&root, "おはよう。\n", json!([]));
    let config = root.join(".otohane/config");
    fs::create_dir_all(&config).unwrap();
    fs::create_dir(config.join("editing-profile.v1.json")).unwrap();
    let command = cli_command();
    let report = cli_report(command, &root, &work, "check", &[], 4);
    let error = report["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("editing-profile.v1.json") && error.contains("OTOHANE_HOME"),
        "{report}"
    );
}
