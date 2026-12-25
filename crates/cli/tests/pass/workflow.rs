use super::support::{
    analyze_and_map, binary, build_report, keep_edit, mutate_json, os_args, prepared, public_cli,
    public_report, read_json, recorded_asr, recorded_script_match, recording, recording_command,
    standard_script_match, voice_edit, write_continuous_wav, write_json, write_wav, Fixture,
    JsonFields,
};
use std::{fs, path::Path};

use otohane_cli::{
    pass::{VoicePassError, VoicePassOptions},
    workflow::{OutcomeReason, Referral, ReferralCandidate, Status, WorkflowError},
};
use otohane_io::work::PreparedTrack;
use otohane_plan::{
    decisions::Id,
    interval::{DisjointSpans, SourceRange},
    observation::{AsrPositionEvidence, ObservationState, ObservationValue},
    snapshot::{AudioRole, ContentHash},
};
use serde_json::json;

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn recorded_voice_pass_runs_analyze_build_and_checks_publication() {
    let binary = binary();
    let fixture = Fixture::new();
    let built = fixture.finish(&binary);
    assert_eq!(built.status, Status::Incomplete, "{:?}", built.reasons);
    assert!(!built.reasons.contains(&OutcomeReason::RequiredUnmeasured(
        "voice.cutcheck.script-match".into()
    )));
    let build_id = built.build_id.unwrap();
    let path = built.artifact.unwrap();
    assert_eq!(
        path,
        fixture.output.join("synthetic_Tr1").join(build_id.to_hex())
    );
    let wav = path.join("mix.wav");
    assert!(wav.is_file());
    assert!(!path.join("soundcraft/mix.wav").exists());
    for name in [
        "timeline.json",
        "program-list.json",
        "se-placements.json",
        "render-manifest.json",
        "output-check.json",
        "cutcheck-result.json",
        "build-report.json",
        "context.json",
        "script.txt",
        "analysis.json",
    ] {
        assert!(path.join(name).is_file(), "{name}");
    }
    let json_at = |name| read_json(path.join(name));
    let report = json_at("build-report.json");
    let checks = json_at("output-check.json");
    report.assert_fields(json!({
        "checks": checks["checks"], "timeline_sha256": checks["timeline_sha256"],
    }));
    let geometry = &checks["checks"]["mix.geometry"];
    geometry.assert_fields(json!({
        "snapshot_sha256": report["snapshot_sha256"],
        "timeline_sha256": report["timeline_sha256"], "target": "mix",
        "required": true,
    }));
    assert_eq!(geometry["conditions"]["contract"], "CAL-01");
    geometry["method"]["implementation"].assert_fields(json!({
        "id": "physical-qc", "version": "v1",
    }));
    let implementation = geometry["method"]["implementation"]["sha256"].text();
    ContentHash::parse_hex(implementation).unwrap();
    geometry["value"].assert_fields(json!({
        "sample_rate": 48_000, "channels": 2, "encoding": "pcm24",
    }));
    let meter = &checks["checks"]["mix.true_peak"];
    assert_eq!(meter["pcm_sha256"], geometry["pcm_sha256"]);
    assert_eq!(meter["conditions"]["meter"], "otohane-dsp 8x FIR v1");
    assert_eq!(meter["value"]["linear_by_channel"].rows().len(), 2);
    let voice = &checks["checks"]["voice.geometry"];
    voice.assert_fields(json!({
        "target": "voice", "pcm_sha256": geometry["pcm_sha256"],
    }));
    assert_eq!(
        checks["checks"]["voice.cutcheck.alignment"]["pcm_sha256"],
        voice["pcm_sha256"]
    );
    assert_eq!(
        report["output_wav_sha256"]["mix"],
        otohane_io::snapshot::hash_path(&wav).unwrap().to_hex()
    );
    let cutcheck = json_at("cutcheck-result.json");
    assert!(cutcheck["metrics"].get("m3").is_none());
    assert!(cutcheck["metrics"].get("m4").is_none());
    assert_eq!(cutcheck["metrics"]["m1"]["state"], "out_of_scope");
    assert!(cutcheck["metrics"]["m1"]["reason"].is_string());
    assert_eq!(cutcheck["metrics"]["m2"]["state"], "unmeasured");
    assert_eq!(cutcheck["metrics"]["m5"]["state"], "unmeasured");
    assert!(cutcheck["metrics"]["m5"]["items"].is_null());
    assert_eq!(json_at("context.json")["status"], "draft");
    let list = json_at("program-list.json");
    assert!(list["program_items"].rows().len() > 1);
    assert_eq!(list["timeline_sha256"], report["timeline_sha256"]);
    assert_eq!(json_at("se-placements.json")["placements"], json!([]));
    assert_eq!(
        fs::read(path.join("script.txt")).unwrap(),
        fs::read(fixture.root.path().join("script.txt")).unwrap()
    );
    assert_eq!(
        fs::read(path.join("analysis.json")).unwrap(),
        fs::read(fixture.analysis_path()).unwrap()
    );
    let decisions = path.join("edit.json");
    let status = || {
        fixture
            .pass(&binary)
            .track(&prepared(fixture.root.path()))
            .check(&decisions, build_id, false)
            .unwrap()
    };
    let published = status();
    assert_eq!(published.status.exit_code(), 2);
    assert!(!published
        .reasons
        .contains(&OutcomeReason::RequiredUnmeasured(
            "voice.cutcheck.script-match".into()
        )));

    let report = path.join("build-report.json");
    fs::remove_file(&report).unwrap();
    let missing = status();
    assert_eq!(missing.status.exit_code(), 2);
    assert_eq!(missing.reasons, vec![OutcomeReason::MissingReport]);
    assert_eq!(
        fixture.finish(&binary).artifact.as_deref(),
        Some(path.as_path())
    );
    assert_eq!(status().reasons, published.reasons);
    assert_eq!(fixture.published_build_count(), 1);
}

#[test]
fn finish_uses_the_archived_snapshot_and_rejects_changed_analysis_and_inputs() {
    let fixture = Fixture::new();
    let ready = fixture.edit(false);
    let work = fixture.root.path();
    let path = fixture.analysis_path();
    let original = fs::read(&path).unwrap();
    let mut changed = original.clone();
    changed.push(b' ');
    fs::write(&path, changed).unwrap();
    let run = |track: &PreparedTrack| fixture.pass(Path::new("unused")).track(track).build(&ready);
    assert!(matches!(
        run(&fixture.track),
        Err(VoicePassError::Workflow(WorkflowError::StaleSnapshot))
    ));
    fs::write(&path, original).unwrap();
    fs::write(
        work.join("script.txt"),
        "変更された台詞です
",
    )
    .unwrap();
    let error = run(&prepared(work)).unwrap_err();
    assert!(matches!(
        error,
        VoicePassError::Workflow(WorkflowError::StaleSnapshot)
    ));
    assert_eq!(error.status().exit_code(), 4);
    assert!(!fixture.output.exists());
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn same_edit_with_different_json_format_keeps_the_same_build() {
    let binary = binary();
    let fixture = Fixture::new();
    let first = fixture.finish(&binary);
    let path = first.artifact.unwrap().join("edit.json");
    let document: serde_json::Value = read_json(&path);
    let input = fixture.root.path().join("reformatted-edit.json");
    write_json(&input, &document);
    let second = fixture
        .pass(&binary)
        .build(&super::support::load_edit(&input))
        .unwrap();
    assert_eq!(first.build_id, second.build_id);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn status_rejects_a_previous_build_when_the_current_choices_change() {
    let binary = binary();
    let fixture = Fixture::new();
    let first = fixture.finish(&binary);
    assert_eq!(first.status.exit_code(), 2);
    assert!(first.reasons.contains(&OutcomeReason::RequiredUnmeasured(
        "voice.cutcheck.source-ctc-boundary".into()
    )));
    let second = fixture.pass(&binary).build(&fixture.edit(true)).unwrap();
    assert_ne!(first.build_id, second.build_id);
    let active = second.artifact.unwrap().join("edit.json");
    let stale = fixture
        .pass(&binary)
        .check(&active, first.build_id.unwrap(), false)
        .unwrap();
    assert_eq!(stale.status.exit_code(), 2);
    assert_eq!(stale.reasons, vec![OutcomeReason::StaleInputs]);
    let report: serde_json::Value = read_json(active.with_file_name("build-report.json"));
    assert_eq!(report["status"], "complete");
    assert_eq!(report["reasons"], json!([]));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn build_referral_is_bound_to_a_real_review_and_survives_in_the_report() {
    let binary = binary();
    let fixture = Fixture::with_prepared(true, false, 48_960, write_wav, prepared);
    let mut options = fixture.options(&binary);
    let id = |value: &str| Id::parse(value.into()).unwrap();
    options.referrals.push(Referral {
        subject_id: id("voice.seam.level-step.0"),
        reason: "継ぎ目の音量差が大きく、判断を依頼した".into(),
        candidates: vec![
            ReferralCandidate {
                id: id("listen"),
                description: "継ぎ目を聴いて採否を確認する".into(),
            },
            ReferralCandidate {
                id: id("redo"),
                description: "区間の選択をやり直す".into(),
            },
        ],
        recommended: id("listen"),
    });
    let result = fixture
        .pass(&binary)
        .options(options)
        .build(&fixture.edit(false))
        .unwrap();
    assert_eq!(result.status.exit_code(), 3, "{:?}", result.reasons);
    let root = result.artifact.unwrap();
    let build_id = result.build_id.unwrap();
    let status = fixture
        .pass(&binary)
        .check(&root.join("edit.json"), build_id, false)
        .unwrap();
    assert_eq!(status.status.exit_code(), 3);
    assert_eq!(status.reasons, result.reasons);
    assert!(status
        .reasons
        .iter()
        .any(|reason| matches!(reason, OutcomeReason::Referred(_))));
    println!("real CAL-19 review and its explicit referral both survive in the build report");
}

#[test]
fn missing_renderer_is_not_run_while_a_renderer_failure_stops_the_build() {
    use otohane_cli::workflow::ErrorReason;
    use otohane_render::voice_build::{BuildStage, VoiceBuildError};

    let fixture = Fixture::new();
    let finish = |renderer| fixture.pass(renderer).build(&fixture.edit(false));
    let fake_missing = fixture.root.path().join("missing-soundcraft");
    let missing = finish(&fake_missing).unwrap_err();
    assert_eq!(missing.status().exit_code(), 4);
    assert!(
        matches!(missing, VoicePassError::Workflow(WorkflowError::Build(VoiceBuildError::NotRun(ref error)))
        if error.kind() == std::io::ErrorKind::NotFound)
    );
    let stopped = finish(Path::new("/usr/bin/false")).unwrap_err();
    assert_eq!(stopped.status().exit_code(), 2, "{stopped}");
    let VoicePassError::Workflow(error) = stopped else {
        panic!("a started renderer must return a workflow error")
    };
    assert_eq!(error.reason(), ErrorReason::BuildStopped);
    assert!(matches!(
        error,
        WorkflowError::BuildStopped(VoiceBuildError::Stopped {
            stage: BuildStage::SoundCraft,
            ..
        })
    ));
    assert_eq!(fs::read_dir(&fixture.output).unwrap().count(), 0);
    println!("missing renderer dependency → 4; SoundCraft failure → 2; no partial publication");
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn synthetic_recorded_work_completes_one_workflow_pass() {
    use otohane_io::observations::observe_edit_envelope;
    use std::os::unix::{fs::PermissionsExt, process::ExitStatusExt};

    let binary = binary();
    let attested = std::env::var_os("OTOHANE_ATTESTED_TEST_BINARY");
    let executable = attested
        .as_deref()
        .unwrap_or_else(|| env!("CARGO_BIN_EXE_otohane").as_ref());
    let probes = tempfile::tempdir().unwrap();
    let renderer = probes.path().join("soundcraft-probe");
    let calls = probes.path().join("soundcraft-calls");
    let install_probe = |path: &Path, body: &[u8]| {
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
    };
    install_probe(
        &renderer,
        b"#!/bin/sh\nset -eu\nprintf 'render\\n' >> \"$SOUNDCRAFT_CALLS\"\nexec \"$SOUNDCRAFT_REAL\" \"$@\"\n",
    );
    let interrupted = probes.path().join("interrupt-renderer");
    install_probe(
        &interrupted,
        b"#!/bin/sh\nset -eu\ncase \"$(/bin/ps -p \"$PPID\" -o comm=)\" in\n  *otohane|*otohane-rust-*) kill -KILL \"$PPID\" ;;\n  *) exit 77 ;;\nesac\n",
    );
    let identity = std::process::Command::new(executable)
        .arg("--build-provenance")
        .env("OTOHANE_VERIFIED_COMMIT", "forged-runtime-value")
        .env("OTOHANE_VERIFIED_CHECKOUT_COMMIT", "forged-runtime-value")
        .env("OTOHANE_ATTEST_COMMIT", "forged-runtime-value")
        .env("OTOHANE_ATTEST_RELEASE_ROOT", "/forged/release")
        .env("OTOHANE_INSTALLED_COMMIT", "forged-runtime-value")
        .output()
        .unwrap();
    assert!(identity.status.success());
    let identity: serde_json::Value = serde_json::from_slice(&identity.stdout).unwrap();
    assert_eq!(
        identity["binary_sha256"],
        otohane_io::snapshot::hash_path(Path::new(executable))
            .unwrap()
            .to_hex()
    );
    assert_eq!(identity["source_commit"].is_string(), attested.is_some());
    let fixture = Fixture::with_prepared(false, false, 48_960, write_continuous_wav, prepared);
    let root = fixture.root.path();
    let snapshot = &fixture.track.snapshot;
    assert!(snapshot.audio(AudioRole::Marker).is_none());
    let clock = snapshot.source_binding().clock();
    let (envelope, _) = observe_edit_envelope(snapshot, &root.join("edit.wav")).unwrap();
    let audible = DisjointSpans::new(clock, vec![snapshot.bundle().extent()]).unwrap();
    let (analysis_id, archive) =
        fixture.analyze(&fixture.asr, &envelope, &audible, &fixture.protected, None);
    assert!(!fixture.output.exists());
    let ready = voice_edit(&archive, &[], &[]);
    let reference = fixture.reference_render(&binary, &ready);
    let (recorded_bytes, recorded) = recorded_script_match(
        snapshot,
        &reference,
        "はじめのことばです",
        "つぎのことばです",
    );
    let voice_pcm = reference.qc.cutcheck.context().target().pcm_hash().unwrap();

    let pass = || {
        fixture
            .pass(&binary)
            .analysis(analysis_id)
            .options(VoicePassOptions {
                recorded_script_match: Some(&recorded),
                ..fixture.options(&binary)
            })
    };
    let built = pass().build(&ready).unwrap();
    assert_eq!(
        built.status,
        Status::Complete,
        "{:?}; alignment {:?}",
        built.reasons,
        reference.qc.cutcheck.state()
    );
    let id = built.build_id.unwrap();
    let path = built.artifact.unwrap();
    assert_eq!(fixture.published_build_count(), 1);
    let report: serde_json::Value = build_report(&path);
    for (key, check) in report["checks"].as_object().unwrap() {
        if check["required"] == true {
            assert_eq!(check["state"], "measured", "{key}");
        }
    }
    assert_eq!(
        report["timeline_sha256"],
        reference.timeline_sha256.to_hex()
    );
    assert_eq!(
        report["checks"]["voice.cutcheck.script-match"]["pcm_sha256"],
        voice_pcm.to_hex()
    );
    assert_eq!(
        pass()
            .check(&path.join("edit.json"), id, false)
            .unwrap()
            .status,
        Status::Complete
    );
    println!(
        "one recorded pass without Marker: all required checks measured, published mix, status 0"
    );
    fs::rename(&fixture.output, root.join("library-proof")).unwrap();
    let home = root.join("temporary-home");
    fs::create_dir(&home).unwrap();
    let input = root.join("recording.json");
    fs::write(root.join("cutcheck-input.json"), recorded_bytes).unwrap();
    let ObservationState::Observed(ObservationValue::Asr(source_asr)) = fixture.asr.state() else {
        panic!("fixture needs raw ASR");
    };
    let bounds = |range: SourceRange| [range.start().value(), range.end().value()];
    let coverage = source_asr
        .coverage
        .spans()
        .iter()
        .copied()
        .map(bounds)
        .collect::<Vec<_>>();
    let segments = source_asr.segments.iter().zip(["台詞です", "別の台詞です"]).map(|(segment,text)| json!({
        "text": text, "range":bounds(segment.range), "position_verified":segment.position == AsrPositionEvidence::ProviderVerified,
    })).collect::<Vec<_>>();
    write_json(
        root.join("recorded-asr.json"),
        &recorded_asr(
            &snapshot.audio(AudioRole::Edit).unwrap().sha256().to_hex(),
            json!(coverage),
            json!(segments),
        ),
    );
    let mut setup = recording(
        "synthetic",
        &renderer,
        json!({"Tr1":{"asr":"recorded-asr.json",
        "protected": fixture.protected.spans().iter().copied().map(bounds).collect::<Vec<_>>()}}),
    );
    let save_setup = |setup: &serde_json::Value| write_json(&input, setup);
    save_setup(&setup);
    let public = |work: &Path, verb: &str, args: &[&std::ffi::OsStr]| {
        let mut command = recording_command(Path::new(executable), work);
        command
            .env("SOUNDCRAFT_CALLS", &calls)
            .env("SOUNDCRAFT_REAL", &binary);
        public_cli(command, &work.join("temporary-home"), work, verb, args)
    };
    let run_at = |work: &Path, verb: &str, args: &[&std::ffi::OsStr], expected| {
        let mut report = public_report(public(work, verb, args), verb, expected);
        if verb == "map" {
            return report;
        }
        report.assert_fields(json!({"exit_code":expected, "stage":verb}));
        assert_eq!(report["tracks"][0]["track"], "Tr1");
        report["tracks"][0].take()
    };
    let run = |verb: &str, args: &[&std::ffi::OsStr], expected| run_at(root, verb, args, expected);
    let analysis_root = root.join("public-analysis");
    run("check", &[], 0);
    let map_dir = root.join("public-map");
    let map = analyze_and_map(&run, &analysis_root, &map_dir);
    let catalog = map_dir.join("map.json");
    let ledger = root.join("edit.json");
    let build_args = os_args!["--edit", ledger, "--map", catalog];
    let draft = map_dir.join("edit.draft.json");
    let mut draft_args = build_args;
    draft_args[1] = draft.as_os_str();
    run("check", &draft_args, 2);
    run("build", &draft_args, 2);
    assert!(!fixture.output.join("synthetic_Tr1").exists());

    let authored = keep_edit(&map_dir, &map);
    write_json(&ledger, &authored);
    run("check", &build_args, 0);
    let local = run("build", &build_args, 0);
    let render = build_report(Path::new(local["artifacts"][0].text()));
    assert_eq!(render["status"], "complete");
    let off = &render["checks"]["voice.cutcheck.script-match"];
    assert_eq!(off["state"], "out_of_scope");
    assert_eq!(off["required"], false);
    assert!(off["reason"].text().contains("opt-in OFF"));
    assert!(off["value"].is_null());
    let first = "はじめのことばです";
    let second = "つぎのことばです";
    let (recorded_bytes, _) = standard_script_match(
        snapshot,
        render["timeline_sha256"].text(),
        render["checks"]["voice.geometry"]["pcm_sha256"].text(),
        first,
        second,
    );
    fs::write(root.join("cutcheck-input.json"), recorded_bytes).unwrap();
    setup["tracks"]["Tr1"]["script_match"] = json!("cutcheck-input.json");
    save_setup(&setup);
    let built = run("build", &build_args, 0);
    let artifact = Path::new(built["artifacts"][0].text());
    assert!(artifact.join("mix.wav").is_file());
    assert_eq!(fixture.published_build_count(), 2);
    let report = artifact.join("build-report.json");
    let receipt: serde_json::Value = read_json(&report);
    assert_eq!(receipt["executable"], identity);
    let manifest: serde_json::Value = read_json(artifact.join("render-manifest.json"));
    assert_eq!(manifest["clean_build_checkout"], attested.is_some());
    let calls_before = fs::read_to_string(&calls).unwrap().lines().count();
    assert!(calls_before > 0);
    let repeated = run("build", &build_args, 0);
    assert_eq!(repeated["artifacts"], built["artifacts"]);
    let calls_after = fs::read_to_string(&calls).unwrap().lines().count();
    assert_eq!(calls_after == calls_before, attested.is_some());
    println!("same executable and build: source commit {}; renderer calls {calls_before} -> {calls_after}", identity["source_commit"]);

    setup["soundcraft"] = json!(interrupted);
    save_setup(&setup);
    let aborted = public(root, "build", &build_args);
    assert_eq!(aborted.status.signal(), Some(9));
    setup["soundcraft"] = json!(renderer);
    save_setup(&setup);
    let status = run("status", &[], 0);
    assert_eq!(status["artifacts"], built["artifacts"]);
    assert_eq!(status["last_attempt"]["status"], "incomplete");
    assert_eq!(
        status["last_attempt"]["reasons"],
        json!([{"kind":"build_unfinished"}])
    );
    println!("interrupted render leaves the verified build and last_attempt.build_unfinished");
    run(
        "check",
        &os_args!["--build-report", report, "--edit", ledger],
        0,
    );
    run("status", &[], 0);
    let script_sha = otohane_io::snapshot::hash_path(&root.join("script.txt"))
        .unwrap()
        .to_hex();
    let selection = root.join("excerpt.yaml");
    fs::write(
        &selection,
        format!(
            "schema: otohane.excerpt-selection.v1\nscript_sha256: {script_sha}\nclips:\n  - {{id: first, from: 1, to: 1, note: 前の台詞}}\n  - {{id: second, from: 2, to: 2}}\n  - {{id: whole, from: start, to: end}}\n"
        ),
    )
    .unwrap();
    let pcm = |path: &Path| {
        let mut reader = otohane_io::audio::AudioReader::open(path).unwrap();
        let info = reader.info();
        let mut samples = vec![0.0; info.frames as usize * info.channels as usize];
        assert_eq!(
            reader.read_frames(&mut samples).unwrap(),
            info.frames as usize
        );
        samples
    };
    let excerpt = |from: &'static str, list: &'static str, value: &Path, out: &Path, exit| {
        let mut args =
            os_args!["--track", "Tr1", "--from", from, list, value, "--out", out].to_vec();
        if from == "source" {
            args.extend(os_args!["--analysis", analysis_root]);
        }
        run("excerpt", &args, exit)
    };
    for (from, audio) in [
        ("build", artifact.join("mix.wav")),
        ("source", root.join("edit.wav")),
    ] {
        let out = root.join(format!("excerpt-{from}"));
        let excerpted = excerpt(from, "--selection", &selection, &out, 0);
        assert_eq!(excerpted["artifacts"].rows().len(), 4);
        let report: serde_json::Value = read_json(out.join("excerpt-report.json"));
        assert_eq!(report["from"], from);
        assert_eq!(report["script_sha256"], script_sha);
        let original = pcm(&audio);
        let clips = report["clips"].rows();
        let ids: Vec<_> = clips.iter().map(|clip| clip["id"].text()).collect();
        assert_eq!(ids, ["first", "second", "whole"]);
        for clip in clips {
            assert_eq!(clip["status"], "published", "{clip}");
            let frame = |edge: &str, key: &str| match key {
                "frame" => clip[edge]["frame"].as_i64().unwrap(),
                _ => clip[edge]["fade"]["frames"].as_i64().unwrap(),
            };
            let (start, end) = (frame("start", "frame"), frame("end", "frame"));
            let (fade_in, fade_out) = (frame("start", "fade"), frame("end", "fade"));
            let cut = pcm(&out.join(clip["file"].text()));
            assert_eq!(cut.len() as i64, (end - start) * 2);
            assert_eq!(
                cut[(fade_in * 2) as usize..cut.len() - (fade_out * 2) as usize],
                original[((start + fade_in) * 2) as usize..((end - fade_out) * 2) as usize]
            );
        }
        assert_eq!(clips[0]["start"]["method"], "line_edge");
        assert_eq!(clips[0]["end"]["method"], "margin");
        assert_eq!(clips[1]["start"]["method"], "margin");
        let first_end = clips[0]["end"]["frame"].as_i64().unwrap();
        let second_start = clips[1]["start"]["frame"].as_i64().unwrap();
        assert!(first_end < second_start, "{first_end} {second_start}");
        assert_eq!(clips[2]["start"]["method"], "file_edge");
        assert_eq!(clips[2]["start"]["fade"]["frames"], 0);
        assert_eq!(clips[2]["end"]["frame"], report["audio"]["frames"]);
        println!("excerpt --from {from}: 3 clips, cuts {first_end}/{second_start}, samples outside fades equal the cut audio");
    }
    let crowded = root.join("excerpt-build");
    fs::write(crowded.join("notes.txt"), "x").unwrap();
    excerpt("build", "--lines", Path::new("1-1"), &crowded, 4);
    fs::remove_file(crowded.join("notes.txt")).unwrap();
    let text = fs::read_to_string(&selection).unwrap();
    fs::write(&selection, text.replace(&script_sha, &"0".repeat(64))).unwrap();
    excerpt(
        "build",
        "--selection",
        &selection,
        &root.join("excerpt-stale"),
        4,
    );
    println!(
        "excerpt: a foreign file in --out and a selection bound to another script are rejected (4)"
    );
    let public_state = fixture.output.join(".otohane-v2/synthetic_Tr1.json");
    let state_bytes = fs::read(&public_state).unwrap();
    fs::remove_file(&public_state).unwrap();
    let discovered = run("status", &[], 0);
    assert_eq!(discovered["artifacts"], built["artifacts"]);
    let report_bytes = mutate_json(&report, |v| v["status"] = json!("incomplete"));
    let rejected = run("status", &[], 4);
    assert_eq!(rejected["reasons"][0]["kind"], "invalid_report");
    fs::write(&report, report_bytes).unwrap();
    println!("status with no state pointer and a tampered report: 4 invalid_report");
    fs::write(&public_state, state_bytes).unwrap();
    let missing_ledger = root.join("missing-edit.json");
    let mut missing_args = build_args;
    missing_args[1] = missing_ledger.as_os_str();
    let failed = run("build", &missing_args, 4);
    assert_eq!(failed["reasons"][0]["kind"], "invalid_input");
    let after_failure = run("status", &[], 0);
    assert_eq!(after_failure["last_attempt"]["status"], "not_run");
    assert_eq!(
        after_failure["last_attempt"]["reasons"][0]["kind"],
        "invalid_input"
    );
    assert_eq!(after_failure["artifacts"], built["artifacts"]);
    println!("status 0 after removing the state pointer; status 0 after failed build 4, same artifact and last_attempt.not_run");

    let stray: Vec<_> = fs::read_dir(&home)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert!(
        stray.is_empty(),
        "a public build left files in HOME: {stray:?}"
    );

    let report_relative = report
        .strip_prefix(fs::canonicalize(root).unwrap())
        .unwrap();
    let relocated = tempfile::tempdir().unwrap();
    let moved = relocated.path().join("work");
    fs::rename(root, &moved).unwrap();
    let moved_ledger = moved.join("edit.json");
    let moved_catalog = moved.join("public-map/map.json");
    let moved_args = os_args!["--edit", moved_ledger, "--map", moved_catalog];
    let original = fs::read(&moved_ledger).unwrap();
    run_at(&moved, "status", &[], 0);

    let state_pointer = moved.join("output/.otohane-v2/synthetic_Tr1.json");
    let pointer = mutate_json(&state_pointer, |legacy| {
        legacy["decisions"] = legacy.fields_mut().remove("edit_ledger").unwrap()
    });
    run_at(&moved, "status", &[], 0);
    fs::write(&state_pointer, pointer).unwrap();

    let mut changed = authored;
    changed["segments"][0]["note"] = json!("再確認した原音");
    write_json(&moved_ledger, &changed);
    let stale = run_at(&moved, "status", &[], 2);
    assert_eq!(stale["reasons"][0]["kind"], "stale_inputs");
    fs::write(&moved_ledger, original).unwrap();
    let moved_recording = moved.join("recording.json");
    setup["soundcraft"] = json!("/usr/bin/false");
    write_json(&moved_recording, &setup);
    let moved_script = moved.join("script.txt");
    let script = fs::read(&moved_script).unwrap();
    fs::write(&moved_script, "書き換えられた台詞\n").unwrap();
    let stale_build = run_at(&moved, "build", &moved_args, 4);
    assert_eq!(stale_build["reasons"][0]["kind"], "invalid_input");
    fs::write(&moved_script, script).unwrap();
    let stopped = run_at(&moved, "build", &moved_args, 2);
    assert_eq!(
        stopped["reasons"][0],
        json!({"kind":"stop","detail":"soundcraft"})
    );
    setup["soundcraft"] = json!(renderer);
    write_json(&moved_recording, &setup);
    let retained = run_at(&moved, "status", &[], 0);
    assert_eq!(retained["last_attempt"]["status"], "incomplete");
    assert!(retained["artifacts"][0].as_str().is_some());
    println!("moving the work preserves complete; editing the moved choice is stale; a later renderer stop appears beside the last verified build");

    let other_ledger = moved.join("newer-edit.json");
    write_json(&other_ledger, &changed);
    let mut newer_args = moved_args;
    newer_args[1] = other_ledger.as_os_str();
    let newer = run_at(&moved, "build", &newer_args, 0);
    let older_report = moved.join(report_relative);
    let historical_check = os_args![
        "--build-report",
        older_report,
        "--edit",
        moved_ledger,
        "--track",
        "Tr1"
    ];
    let older = run_at(&moved, "check", &historical_check, 0);
    assert_ne!(newer["artifacts"], older["artifacts"]);
    let newer_report = Path::new(newer["artifacts"][0].text()).join("build-report.json");
    let newer_bytes = mutate_json(&newer_report, |v| v["status"] = json!("incomplete"));
    let pointed = run_at(&moved, "status", &[], 4);
    assert_eq!(pointed["reasons"][0]["kind"], "invalid_report");
    let state_pointer = moved.join("output/.otohane-v2/synthetic_Tr1.json");
    let state_bytes = fs::read(&state_pointer).unwrap();
    fs::remove_file(&state_pointer).unwrap();
    let discovered = run_at(&moved, "status", &[], 4);
    assert_eq!(discovered["reasons"][0]["kind"], "invalid_report");
    assert_eq!(discovered["artifacts"], json!([]));
    println!(
        "two matching builds with newer report tampered: status with/without pointer = 4/4, {}",
        discovered["reasons"][0]
    );
    fs::write(&newer_report, newer_bytes).unwrap();
    let ambiguous = run_at(&moved, "status", &[], 2);
    assert_eq!(ambiguous["reasons"][0]["kind"], "ambiguous_published_build");
    for instruction in ["--build-report", "build を再実行"] {
        assert!(ambiguous["error"].text().contains(instruction));
    }
    fs::write(&state_pointer, state_bytes).unwrap();
    println!("two verified builds without a pointer: {}", ambiguous);
    mutate_json(&older_report, |v| v["status"] = json!("incomplete"));
    let rejected = run_at(&moved, "check", &historical_check, 4);
    assert_eq!(rejected["reasons"][0]["kind"], "invalid_report");
    println!("explicit older build report: 0 for the matching edit even after a newer build; tampered report: 4 invalid_report");
}
