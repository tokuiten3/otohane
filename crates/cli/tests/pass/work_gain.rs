use super::support::*;
use otohane_cli::{
    pass::{self, VoicePassOptions},
    workflow::OutcomeReason,
};
use otohane_plan::{
    interval::SourceRange,
    observation::{Observation, ObservationState},
    snapshot::AudioRole,
};
use serde_json::json;
use std::fs;

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn selected_track_build_uses_all_tracks_and_binds_their_edits() {
    use otohane_cli::pass::WorkGainTrack;
    use otohane_plan::edit_v3::DropReasonV3;
    let binary = binary();
    let fixture = Fixture::with_prepared(false, true, 48_960, write_wav, prepared);
    let companion = prepared_track(fixture.root.path(), "Tr2");
    let rebind = |observation: &Observation| {
        let ObservationState::Observed(value) = observation.state() else {
            panic!("missing fixture observation")
        };
        recorded(
            &companion,
            observation.id().as_str(),
            value.clone(),
            observation.method().unwrap().parameters.clone(),
        )
    };
    let analyzed = pass::analyze_recorded(
        &companion,
        &rebind(&fixture.asr),
        &rebind(&fixture.envelope),
        &fixture.audible,
        &fixture.protected,
        None,
        &fixture.analysis,
    )
    .unwrap();
    let archive = read_archive(
        fixture.analysis.join(analyzed.to_hex()),
        &companion.snapshot,
    );
    let companion_edit = |reason| voice_edit(&archive, &gap_drops(&archive, reason), &[]);
    let wait = companion_edit(DropReasonV3::Wait);
    let selected_edit = fixture.edit(false);
    let finish = |options| fixture.build_edit(fixture.analysis_id, &selected_edit, options);
    let omitted = finish(fixture.options(&binary)).unwrap_err();
    assert_eq!(omitted.status().exit_code(), 4);
    assert!(omitted.to_string().contains("MissingTrack"));
    assert!(!fixture.output.exists());
    let additional = [WorkGainTrack {
        track: &companion,
        analysis_root: &fixture.analysis,
        analysis_id: analyzed,
        edit: &wait,
        plan: fixture.options(&binary).plan,
    }];
    let options = || VoicePassOptions {
        work_gain_tracks: &additional,
        ..fixture.options(&binary)
    };
    let built = finish(options()).unwrap();
    assert_eq!(built.status.exit_code(), 2, "{:?}", built.reasons);
    let build_id = built.build_id.unwrap();
    let path = built.artifact.unwrap();
    let cache = fixture.output.join(".otohane").join("retained-gain");
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 2);
    let report = load_json(path.join("build-report.json"));
    let expected = report["gain"]["tracks"]["Tr1"]["applied_gain_db"]
        .as_f64()
        .unwrap();
    assert_eq!(report["gain"]["tracks"].as_object().unwrap().len(), 2);
    assert_eq!(report["gain"]["common_gain_db"], 20.3);
    assert_eq!(expected, 23.3);
    let timeline = load_json(path.join("timeline.json"));
    assert!(array(&timeline["items"])
        .iter()
        .all(|item| item["gain_db"] == expected));
    let wave = path.join("soundcraft/voice.wav");
    let sha = otohane_io::snapshot::hash_path(&wave).unwrap();
    let pcm = otohane_io::audio::read_verified_pcm24(&wave, sha).unwrap();
    let peak = pcm
        .samples
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0_f64, f64::max);
    assert!(
        (20.0 * peak.log10() - -1.0).abs() < 0.1,
        "unexpected output peak {peak}"
    );
    let decision_path = path.join("edit.json");
    let primary = [WorkGainTrack {
        track: &fixture.track,
        analysis_root: &fixture.analysis,
        analysis_id: fixture.analysis_id,
        edit: &selected_edit,
        plan: fixture.options(&binary).plan,
    }];
    let both_tracks = pass::finish_edit(
        &companion,
        &fixture.analysis,
        analyzed,
        &wait,
        VoicePassOptions {
            work_gain_tracks: &primary,
            ..fixture.options(&binary)
        },
        vec![],
    )
    .unwrap();
    let companion_report = load_json(both_tracks.artifact.unwrap().join("build-report.json"));
    for id in ["Tr1", "Tr2"] {
        for field in [
            "applied_gain_db",
            "integrated_lufs",
            "sample_peak_dbfs",
            "retained_pcm_sha256",
        ] {
            assert_eq!(
                companion_report["gain"]["tracks"][id][field],
                report["gain"]["tracks"][id][field]
            );
        }
    }
    assert_eq!(
        companion_report["gain"]["common_gain_db"],
        report["gain"]["common_gain_db"]
    );
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 2);

    let selected_output = fixture.root.path().join("selected-output");
    let selected = || VoicePassOptions {
        output: &selected_output,
        ..options()
    };
    let selected_build = finish(selected()).unwrap();
    assert_eq!(selected_build.build_id, Some(build_id));
    let selected_path = selected_build.artifact.unwrap();
    assert_eq!(
        otohane_io::snapshot::hash_path(&selected_path.join("soundcraft/voice.wav")).unwrap(),
        sha
    );
    assert_eq!(
        fs::read(selected_path.join("mix.wav")).unwrap(),
        fs::read(path.join("mix.wav")).unwrap()
    );
    let selected_report = load_json(selected_path.join("build-report.json"));
    assert_eq!(selected_report["gain"], report["gain"]);
    println!("both tracks rendered, then Tr1 alone in a fresh output: shared +20.3 dB, Tr1 +23.3 dB, identical gain receipt, build ID, voice and mix");

    let cache = selected_output.join(".otohane").join("retained-gain");
    let cache_file = fs::read_dir(&cache)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            let stored = load_json(path);
            stored["summary"]["pcm_sha256"]
                == report["gain"]["tracks"]["Tr2"]["retained_pcm_sha256"]
        })
        .unwrap();
    let cache_bytes = fs::read(&cache_file).unwrap();
    let cache_mtime = fs::metadata(&cache_file).unwrap().modified().unwrap();
    let companion_archive = fixture
        .analysis
        .join(analyzed.to_hex())
        .join("analysis.json");
    let analysis_mtime = fs::metadata(&companion_archive)
        .unwrap()
        .modified()
        .unwrap();
    let current = |tracks: &[WorkGainTrack<'_>]| {
        fixture.check_edit(
            fixture.analysis_id,
            checked_edit(&decision_path),
            VoicePassOptions {
                work_gain_tracks: tracks,
                ..selected()
            },
            build_id,
            false,
        )
    };
    let checked = current(&additional).unwrap();
    assert_eq!(checked.status, built.status);
    assert_eq!(checked.build_id, Some(build_id));
    let repeated = finish(selected()).unwrap();
    assert_eq!(repeated.build_id, Some(build_id));
    assert_eq!(repeated.artifact.as_deref(), Some(selected_path.as_path()));
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 2);
    assert_eq!(fs::read(&cache_file).unwrap(), cache_bytes);
    assert_eq!(
        fs::metadata(&cache_file).unwrap().modified().unwrap(),
        cache_mtime
    );
    assert_eq!(
        fs::metadata(&companion_archive)
            .unwrap()
            .modified()
            .unwrap(),
        analysis_mtime
    );
    println!("unchanged Tr2 reused its archived rough input and one sealed summary through status and repeat build");

    let mut altered: serde_json::Value = serde_json::from_slice(&cache_bytes).unwrap();
    altered["summary"]["integrated_lufs_bits"] = json!(0);
    save_json(&cache_file, &altered);
    assert_eq!(current(&additional).unwrap().build_id, Some(build_id));
    fs::remove_file(&cache_file).unwrap();
    assert_eq!(current(&additional).unwrap().build_id, Some(build_id));
    assert!(!cache_file.exists());
    assert_eq!(finish(selected()).unwrap().build_id, Some(build_id));
    assert_eq!(fs::read(&cache_file).unwrap(), cache_bytes);
    println!(
        "status remeasured corrupt and absent summaries; repeat build regenerated the same sealed entry"
    );

    let noise = companion_edit(DropReasonV3::Noise);
    assert_eq!(
        current(&[WorkGainTrack {
            edit: &noise,
            plan: additional[0].plan.clone(),
            ..additional[0]
        }])
        .unwrap()
        .reasons,
        vec![OutcomeReason::StaleInputs]
    );
    let keep = voice_edit(&archive, &[], &[]);
    let changed = [WorkGainTrack {
        edit: &keep,
        plan: additional[0].plan.clone(),
        ..additional[0]
    }];
    assert_eq!(
        current(&changed).unwrap().reasons,
        vec![OutcomeReason::StaleInputs]
    );
    let updated = finish(VoicePassOptions {
        work_gain_tracks: &changed,
        ..selected()
    })
    .unwrap();
    assert_ne!(updated.build_id, Some(build_id));
    let adopted = load_json(updated.artifact.unwrap().join("build-report.json"));
    assert_ne!(
        adopted["gain"]["tracks"]["Tr2"]["retained_ir_sha256"],
        report["gain"]["tracks"]["Tr2"]["retained_ir_sha256"]
    );
    assert_ne!(
        adopted["gain"]["tracks"]["Tr2"]["retained_pcm_sha256"],
        report["gain"]["tracks"]["Tr2"]["retained_pcm_sha256"]
    );
    assert_eq!(fs::read_dir(&cache).unwrap().count(), 3);
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn public_build_binds_companion_edits_and_measures_all_tracks() {
    let fixture = Fixture::with_prepared(false, true, 48_960, write_wav, prepared);
    let work = fixture.root.path();
    let second = prepared_track(work, "Tr2");
    let analysis = work.join("public-analysis");
    let maps = work.join("maps");
    let ledgers = work.join("edits");
    fs::create_dir(&maps).unwrap();
    fs::create_dir(&ledgers).unwrap();
    let home = work.join("temporary-home");
    fs::create_dir(&home).unwrap();
    let settings_file = work.join("recording.json");
    let mut settings = recording_inputs("synthetic", binary(), json!({}));
    let transcript = fixture.transcript();
    let lines: Vec<_> = transcript
        .segments
        .iter()
        .map(|s| {
            (
                s.text.as_str(),
                s.range.start().value(),
                s.range.end().value(),
            )
        })
        .collect();
    let bounds = |range: SourceRange| [range.start().value(), range.end().value()];
    for (name, track) in [("Tr1", &fixture.track), ("Tr2", &second)] {
        let path = format!("{name}-asr.json");
        let sha = track
            .snapshot
            .audio(AudioRole::Edit)
            .unwrap()
            .sha256()
            .to_hex();
        save_json(work.join(&path), &recorded_verified(sha, FRAMES, &lines));
        settings["tracks"][name] = json!({
            "asr": path,
            "protected": fixture.protected.spans().iter().copied().map(bounds).collect::<Vec<_>>(),
        });
    }
    save_json(&settings_file, &settings);
    let run = |verb, args: &[&std::ffi::OsStr], expected| {
        let command = recording_env_command(&settings_file);
        cli_report(command, &home, work, verb, args, expected)
    };

    run("analyze", &cli_args!["--out", analysis], 0);
    let mut edits = Vec::new();
    for name in ["Tr1", "Tr2"] {
        let project = format!("synthetic_{name}");
        let map_dir = maps.join(&project);
        let map = run(
            "map",
            &cli_args!["--track", name, "--analysis", analysis, "--out", map_dir],
            0,
        );
        let dir = ledgers.join(project);
        fs::create_dir(&dir).unwrap();
        let path = dir.join("edit.json");
        let ready = keep_edit(&map_dir, &map);
        save_json(&path, &ready);
        let draft = load_json(map_dir.join("edit.draft.json"));
        edits.push((path, ready, draft));
    }

    let args = cli_args!["--track", "Tr1", "--edit", ledgers, "--map", maps];
    run("check", &args, 0);
    save_json(&edits[1].0, &edits[1].2);
    let blocked = run("build", &args, 2);
    let assert_unresolved = |report: &serde_json::Value| {
        assert_eq!(report["tracks"][0]["artifacts"], json!([]));
        assert!(
            array(&report["reasons"]).iter().any(|reason| {
                reason["kind"] == "edit_finding"
                    && reason["detail"]["track"] == "Tr2"
                    && reason["detail"]["blocking"] == true
            }),
            "{report}"
        );
    };
    assert_unresolved(&blocked);
    save_json(&edits[1].0, &edits[1].1);
    let built = run("build", &args, 0);
    let artifact = artifact_path(&built, 0);
    assert!(artifact.join("mix.wav").is_file());
    assert!(!fixture.output.join("synthetic_Tr2").exists());
    let report = artifact.join("build-report.json");
    let receipt = load_json(&report);
    for track in ["Tr1", "Tr2"] {
        let gain = &receipt["gain"]["tracks"][track];
        assert!(gain["integrated_lufs"].is_number());
        assert_eq!(
            gain["applied_gain_db"].as_f64().unwrap(),
            receipt["gain"]["common_gain_db"].as_f64().unwrap()
                + gain["offset_db"].as_f64().unwrap()
        );
    }
    let status_args = cli_args!["--track", "Tr1"];
    let status = run("status", &status_args, 0);
    assert_eq!(
        status["tracks"][0]["artifacts"],
        built["tracks"][0]["artifacts"]
    );
    save_json(&edits[1].0, &edits[1].2);
    assert_unresolved(&run("status", &status_args, 2));
    let check_args = cli_args![
        "--track",
        "Tr1",
        "--build-report",
        report,
        "--edit",
        edits[0].0
    ];
    assert_unresolved(&run("check", &check_args, 2));
}
