use super::support::*;
use otohane_cli::workflow::OutcomeReason;
use otohane_plan::{
    discovery::DiscoveryGroupKindInput,
    interval::SourceRange,
    observation::{
        AsrPositionEvidence, Observation, ObservationInput, ObservationOrigin, ObservationState,
        ObservationValue,
    },
};
use serde_json::json;
use std::{collections::BTreeMap, ffi::OsStr, fs, path::Path};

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
    let out = root.join("analysis");
    let report = recording_report(root, &work, "analyze", &os_args!["--out", out], 0);
    let file = artifact_path(&report);
    let document = read_json(&file);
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
fn analyze_reports_per_line_reading_coverage() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = coverage_work(root, "トラック１：夜明け\n", "おはよ。");
    let script = work.join("script.txt");
    let text = fs::read_to_string(&script).unwrap();
    fs::write(&script, text.replace("[SE: ghost停止]\n", "")).unwrap();
    let out = root.join("analysis");
    let report = recording_report(root, &work, "analyze", &os_args!["--out", out], 0);
    let document = read_json(reported_file(&report, "line-coverage.json"));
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
    let row = |text: &str| document["rows"].row("expected_text", &json!(text));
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
    let exact = covered["takes"].row("observed_text", &json!("こんばんは。"));
    assert_fields(
        exact,
        json!({"status": "covered", "expected_kana": "こんばんは", "observed_kana": "こんばんは"}),
    );
    assert!(exact["source_frames"].is_array());
    let wrong = covered["takes"].row("observed_text", &json!("こんぱんは。"));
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
    let performance = document["rows"].row("kind", &json!("performance"));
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
        let gap_inputs = read_json(dir.join("dialogue-gap-inputs.json"));
        assert_eq!(gap_inputs["coverage"], json!([[0, FRAMES]]));
        let archive = fixture.archived(id);
        assert!(archive.input.candidate_groups.iter().all(|question| {
            matches!(question.kind, DiscoveryGroupKindInput::SpanGroup { .. })
        }));
        let build = fixture
            .pass(&binary)
            .analysis(id)
            .build(&voice_edit(&archive, &[], &[]))
            .unwrap();
        let artifact = build
            .artifact
            .unwrap_or_else(|| panic!("{:?}", build.reasons));
        let report = read_json(artifact.join("build-report.json"));
        let (check_id, gap) = checks_with_id(&report, "voice.dialogue-gap")
            .next()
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
    }
}

#[test]
fn analysis_reuses_identical_output_and_commits_changed_evidence_under_a_new_id() {
    let mut fixture = Fixture::new();
    assert_eq!(
        fixture.analyze_asr(&fixture.asr, None).unwrap(),
        fixture.analysis_id
    );
    assert_eq!(fs::read_dir(&fixture.analysis).unwrap().count(), 1);
    fixture.protected = spans(
        fixture.track.snapshot.bundle().clock(),
        &[(47_040, 48_960), (335_040, 336_480)],
    );
    assert_ne!(
        fixture.analyze_asr(&fixture.asr, None).unwrap(),
        fixture.analysis_id
    );
    assert_eq!(fs::read_dir(&fixture.analysis).unwrap().count(), 2);
}

#[test]
fn ordinary_dialogue_bindings_are_archived_from_the_same_observations() {
    use otohane_plan::observation::{ObservationProvenance, ObservationProvenanceInput};

    let fixture = Fixture::with(FixtureSpec {
        prepare: &|root| {
            fs::write(
                root.join("script.txt"),
                "はじめのことばです\nここでよるがあけます\n",
            )
            .unwrap();
            prepared(root)
        },
        ..Default::default()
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
                acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                    method: fixture.asr.method().cloned().unwrap(),
                    origin,
                    provenance: Some(ObservationProvenance::new(provenance).unwrap()),
                }),
                id: fixture.asr.id().as_str().into(),
                snapshot_id: snapshot.identity(),
                subject: fixture.asr.subject().clone(),
                state: ObservationState::Observed(ObservationValue::Asr(transcript.clone())),
            },
            snapshot,
        )
        .unwrap();
        let id = if acquisition == "local" {
            fixture.measure(&asr, &fixture.protected, &fixture.analysis)
        } else {
            fixture.analyze_asr(&asr, None)
        }
        .unwrap();
        evidence_ids.push(id);
        assert_eq!(fixture.archived(id).dialogue_positions, positions);
    }
    assert!(evidence_ids.windows(2).all(|pair| pair[0] != pair[1]));
}

#[test]
fn a_gap_with_one_protected_edge_reaches_the_analysis_report() {
    let fixture = Fixture::new();
    let left_only = spans(fixture.track.snapshot.bundle().clock(), &[(47_520, 48_960)]);
    let id = fixture
        .measure(&fixture.asr, &left_only, &fixture.analysis)
        .unwrap();
    let document = read_json(fixture.analysis.join(id.to_hex()).join("analysis.json"));
    assert!(document.get("unprotected_gaps").is_none());
    assert_eq!(array(&document["candidate_groups"]).len(), 1);
}

#[test]
fn verified_wav_analysis_derives_envelope_and_stereo_marker_pulses() {
    let mut fixture = Fixture::new();
    let work = fixture.root.path();
    let config = work.join("otohane.yaml");
    let text = fs::read_to_string(&config).unwrap();
    write_json(
        work.join("recording.json"),
        &recording_inputs("unused", json!({})),
    );
    let check = |expected| recording_report(work, work, "check", &[], expected);
    let complete = json!({"stage":"check","status":"complete"});
    assert_fields(&check(0), complete.clone());
    let changed = text.replace(
        "audio: {edit: edit.wav}",
        "audio: {edit: edit.wav, marker: marker.wav}\nrecording: {marker_detection: {threshold: 0.25, min_gap_frames: 1}}",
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
        let bytes = io_fixture::wave::pcm(
            io_fixture::wave::Container::Riff,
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
    let analyze = || fixture.measure(&asr, &fixture.protected, &output);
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
            "window_samples":"960",
            "quiet_margin_db":"6",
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
    let acoustics = read_json(archive.join("acoustic-evidence.json"));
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
            "recording: {marker_detection: {threshold: 0.25, min_gap_frames: 1}}\n",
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
    let analysis = read_json(a.join("analysis.json"));
    assert!(
        array(&analysis["observations"])
            .iter()
            .all(|observation| observation["origin"] == json!("replay")),
        "replay must not acquire live observations"
    );
}

fn speaker_inputs(root: &Path, renderer: &Path, starts: [i64; 2]) -> serde_json::Value {
    fs::write(root.join("otohane.yaml"), "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {name: A}\n  b: {name: B}\nscript: script.yaml\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: a.wav}\n      b: {edit: b.wav}\n").unwrap();

    for ((speaker, text), start) in [("a", "おはよう"), ("b", "こんにちは")]
        .into_iter()
        .zip(starts)
    {
        let sha = file_sha(&root.join(format!("{speaker}.wav")));
        write_json(
            root.join(format!("{speaker}.json")),
            &recorded_verified(sha, FRAMES, &[(text, start, 96000)]),
        );
    }
    recording_inputs(
        renderer,
        json!({"Tr1:a":{"asr":"a.json"},"Tr1:b":{"asr":"b.json"}}),
    )
}

fn probe_and_map_speakers(
    root: &Path,
    mut allocate: impl FnMut(
        &str,
        &str,
        &mut serde_json::Value,
        &serde_json::Value,
    ) -> serde_json::Value,
) {
    let config = root.join("recording.json");
    let call = |verb: &str, args: &[&OsStr], code| recording_report(root, root, verb, args, code);
    call("check", &[], 0);
    let out = root.join("analysis");
    call("analyze", &["--out".as_ref(), out.as_os_str()], 0);
    for extra in [
        vec![],
        vec!["--speaker", "a"],
        vec!["--speaker", "a", "--boundary-edge", "side"],
    ] {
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
        let rejected = public_cli(recording_env_command(&config), root, root, "probe", &args);
        assert!(!rejected.status.success());
    }

    let mut voices = serde_json::Map::new();
    for (speaker, id) in [("a", "b0001"), ("b", "b0002")] {
        let (mut edit, map) = map_speaker(root, &out, speaker, id);
        let allocations = allocate(speaker, id, &mut edit, &map);
        voices.insert(
            speaker.into(),
            json!({"edit":edit,"allocations":allocations}),
        );
    }
    write_json(
        root.join("edit.json"),
        &json!({"schema":"otohane.edit.v4","work_id":"synthetic","track":"Tr1","voices":voices}),
    );
}

fn map_speaker(
    root: &Path,
    out: &Path,
    speaker: &str,
    id: &str,
) -> (serde_json::Value, serde_json::Value) {
    let call = |verb: &str, args: &[&OsStr], code| recording_report(root, root, verb, args, code);
    let project = out.join(format!("synthetic_Tr1:voice:{speaker}"));
    let latest = read_json(project.join("latest.json"));
    let doc = read_json(project.join(latest.text()).join("analysis.json"));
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
    let map = read_json(mapdir.join("map.json"));
    let edit = keep_edit(&mapdir, &map);
    (edit, map)
}

fn whole_speaker_line(id: &str) -> serde_json::Value {
    json!([{"segment":"whole","utterance_id":id,"src_start":0,"src_end":FRAMES}])
}

#[test]
fn speaker_analysis_probe_and_map() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("script.yaml"), "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: おはよう}\n  - {id: b0002, kind: utterance, speaker: b, text: こんにちは}\n").unwrap();

    write_wav(&root.join("a.wav"), 2000., 48000);
    write_wav(&root.join("b.wav"), 2400., 48000);
    let settings = speaker_inputs(root, Path::new("unused"), [0, 0]);
    write_json(root.join("recording.json"), &settings);
    probe_and_map_speakers(root, |_, id, _, _| whole_speaker_line(id));
    recording_report(
        root,
        root,
        "check",
        &os_args![
            "--edit",
            root.join("edit.json"),
            "--map",
            root.join("map-{speaker}/map.json"),
            "--analysis",
            root.join("analysis")
        ],
        0,
    );
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn two_speaker_product_build_verify_review_probe_and_excerpt() {
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for (i, speaker) in ["a", "b"].into_iter().enumerate() {
        let wav = root.join(format!("{speaker}.wav"));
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
        if speaker == "a" {
            let mut bytes = fs::read(&wav).unwrap();
            let data = bytes.windows(4).position(|s| s == b"data").unwrap() + 8;
            for frame in bytes[data..].as_chunks_mut::<4>().0.iter_mut().take(960) {
                frame[2..].fill(0);
            }
            fs::write(&wav, bytes).unwrap();
        }
    }
    let mut settings = speaker_inputs(root, &binary(), [9600, 0]);
    let config = root.join("recording.json");
    let work = root.join("otohane.yaml");
    fs::write(
        &work,
        format!(
            "{}se: {{labels: labels.yaml}}\n",
            fs::read_to_string(&work).unwrap()
        ),
    )
    .unwrap();
    fs::write(root.join("labels.yaml"),"pulse: {spatial_role: follow_actor, asset: effect, source_start_s: 0, source_end_s: 0.3}\n").unwrap();
    let script = root.join("script.yaml");
    fs::write(&script, "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - id: b0003\n    kind: unison\n    sync: per_line_speech_onset\n    lines:\n      - id: b0004\n        voices:\n          a: {id: b0001, text: おはよう, binaural: {angle: 90, distance_m: 0.1, voice: normal}, se_events: [{id: se0001, label: pulse, at: start, owner: a}]}\n          b: {id: b0002, text: こんにちは}\n").unwrap();
    write_wav(&root.join("effect.wav"), 100., 48000);
    fs::write(root.join("catalog.json"), "synthetic").unwrap();

    settings["catalog"] = json!("catalog.json");
    settings["assets"] = json!([recorded_asset(
        root,
        "effect",
        Path::new("effect.wav"),
        FRAMES
    )]);
    let catalog = [asset(root, "effect", FRAMES)];
    for name in ["Tr1:a", "Tr1:b"] {
        let lane = prepare_catalog(root, name, Some(&catalog));
        record_source_ctc(root, &mut settings, name, &lane);
    }
    write_json(&config, &settings);
    probe_and_map_speakers(root, |speaker, id, edit, map| {
        if speaker != "a" {
            return whole_speaker_line(id);
        }
        let first = edit["segments"][0]["start"].clone();
        let last = edit["segments"][0]["end"].clone();
        let [left, right] = [96000, 120000].map(|frame| edit.mint(frame));
        edit["segments"] = json!([
            {"id":"head","kind":"use","start":first,"end":left,"lines":[id]},
            {"id":"pause","kind":"drop","start":left,"end":right,"reason":"wait","content":"silence","heard":covering_clip(map, 96000, 120000)},
            {"id":"tail","kind":"use","start":right,"end":last}
        ]);
        edit["seam_crossfades"] =
            json!([{"left_segment":"head","right_segment":"tail","before_ms":5,"after_ms":5}]);
        json!([{"segment":"head","utterance_id":id,"src_start":0,"src_end":96000},{"segment":"tail","utterance_id":id,"src_start":120000,"src_end":FRAMES}])
    });
    let call = |verb: &str, args: &[&OsStr], code| recording_report(root, root, verb, args, code);
    let edit = root.join("edit.json");
    let maps = root.join("map-{speaker}/map.json");
    let out = root.join("analysis");
    let facts = root.join("drop-facts.json");
    owner_confirm_drops(root, "Tr1", Some("a"), &edit, &facts);
    let mut args = vec![
        OsStr::new("--edit"),
        edit.as_os_str(),
        "--map".as_ref(),
        maps.as_os_str(),
        "--analysis".as_ref(),
        out.as_os_str(),
        "--drop-heard".as_ref(),
        facts.as_os_str(),
    ];
    call("check", &args, 0);

    args.push("--draft".as_ref());
    let report = call("build", &args, 0);
    let mix = artifact_path(&report);
    assert_eq!(
        report["tracks"][0]["draft_mix_sha256"],
        otohane_io::snapshot::hash_path(&mix).unwrap().to_hex()
    );
    let mut reader = otohane_io::audio::open_audio(&mix).unwrap();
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
    args.pop();
    let production = call("build", &args, 0);
    let published = artifact_path(&production);
    let timeline = read_json(published.join("timeline.json"));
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
    let sealed = published.join("build-report.json");
    let production_doc = read_json(&sealed);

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
    let mut settings = read_json(&config);
    for (speaker, text) in [("a", "おはよう"), ("b", "こんにちは")] {
        let qa = &production_doc["speakers"]["measurements"][speaker];
        let lane = prepare_catalog(root, &format!("Tr1:{speaker}"), Some(&catalog));
        let (line, _) = lane.script.dialogue().next().unwrap();
        let transcript = json!({"text":text,"times":(0..text.chars().count()).map(|i|0.2+i as f64*0.05).collect::<Vec<_>>()});
        let (evidence, _) = script_match_evidence(
            &lane.snapshot,
            production_doc["timeline_sha256"].text(),
            qa["checks"]["voice.geometry"]["pcm_sha256"].text(),
            &[(line.line_number, text)],
            transcript.clone(),
            transcript,
        );
        let name = format!("match-{speaker}.json");
        fs::write(root.join(&name), evidence).unwrap();
        settings["tracks"][format!("Tr1:{speaker}")]["script_match"] = json!(name);
    }
    fs::write(&config, settings.to_string()).unwrap();
    let complete = call("build", &args, 0);
    let published = artifact_path(&complete);
    let sealed = published.join("build-report.json");
    call("status", &[], 0);
    call("check", &["--build-report".as_ref(), sealed.as_os_str()], 0);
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
}
