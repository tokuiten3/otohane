use super::support::*;
use otohane_cli::{
    pass::{VoicePassError, VoicePassOptions},
    workflow::{OutcomeReason, Status},
};
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn installed_check_reports_measured_processed_pair() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    fs::write(work.join("otohane.yaml"), "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: original.wav, processed: denoised.wav}\n").unwrap();
    fs::write(work.join("script.txt"), "台詞です\n").unwrap();
    let hash = |name| file_sha(&work.join(name));
    for (name, divisor) in [("original.wav", 1), ("denoised.wav", 2)] {
        let mut state = 17_u32;
        write_stereo_frames(&work.join(name), 18 * i64::from(RATE), |_| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 16) as i16) / divisor
        });
    }
    let mut command = cli_command();
    command
        .env_remove("OTOHANE_RECORDING")
        .env_remove("OTOHANE_MACHINE");
    let checked = cli_report(command, work, work, "check", &[], 0);
    let sync = &checked["tracks"][0]["processed_sync"];
    assert_eq!(sync["edit_sha256"], hash("original.wav"));
    assert_eq!(sync["processed_sha256"], hash("denoised.wav"));
    assert_eq!(sync["report"]["status"], "synchronized");
    let windows = array(&sync["report"]["windows"]);
    assert_eq!(windows.len(), 7);
    for window in windows {
        for channel in ["left", "right"] {
            assert_fields(&window[channel], json!({"status": "measured", "lag": 0}));
            assert!(window[channel]["peaks"]["correlation"].as_f64().unwrap() > 0.99);
        }
    }
    assert!(!work.join("build").exists());
}

#[test]
fn check_separates_edited_tracks_from_reference_audio_with_durations() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    let config = |references: &str| {
        fs::write(
            work.join("otohane.yaml"),
            format!(
                "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1, Tr2]\nscript: script.txt\naudio: {{edit: 'target{{n}}.wav'}}\nreferences: {references}\n"
            ),
        )
        .unwrap();
    };
    fs::write(work.join("script.txt"), "台詞です\n").unwrap();
    for (name, seconds) in [
        ("target1.wav", 5),
        ("target2.wav", 4),
        ("scene.wav", 2),
        ("take.wav", 1),
        ("legacy.wav", 3),
    ] {
        write_stereo_frames(&work.join(name), seconds * i64::from(RATE), |frame| {
            (frame % 64) as i16
        });
    }
    let command = || {
        let mut command = cli_command();
        command
            .env_remove("OTOHANE_RECORDING")
            .env_remove("OTOHANE_MACHINE");
        command
    };
    let typed = r"[
  {id: other-scene, audio: scene.wav, note: 別シーン, kind: other_scene},
  {id: old-take, audio: take.wav, kind: alternate_take, track: Tr2},
  {id: legacy-ref, audio: legacy.wav}
]";
    config(typed);
    let checked = cli_report(command(), work, work, "check", &[], 0);
    assert_eq!(array(&checked["tracks"]).len(), 2);
    let inputs = &checked["inputs"];
    assert_eq!(array(&inputs["edit"]).len(), 2);
    assert_eq!(array(&inputs["references"]).len(), 3);
    assert_fields(
        &inputs["edit"][0],
        json!({"id": "Tr1", "duration_s": 5.0, "channels": 2, "sample_rate": RATE}),
    );
    assert_fields(
        &inputs["edit"][1],
        json!({"id": "Tr2", "duration_s": 4.0, "channels": 2, "sample_rate": RATE}),
    );
    assert_fields(
        &inputs["references"][0],
        json!({"id": "other-scene", "duration_s": 2.0, "note": "別シーン", "kind": "other_scene"}),
    );
    assert!(inputs["references"][0].get("track").is_none());
    assert_fields(
        &inputs["references"][1],
        json!({"id": "old-take", "duration_s": 1.0, "kind": "alternate_take", "track": "Tr2"}),
    );
    assert!(inputs["references"][1].get("note").is_none());
    assert_fields(
        &inputs["references"][2],
        json!({"id": "legacy-ref", "duration_s": 3.0}),
    );
    assert!(inputs["references"][2].get("kind").is_none());
    assert!(inputs["references"][2].get("track").is_none());

    let selected = cli_report(
        command(),
        work,
        work,
        "check",
        &cli_args!["--track", "Tr1"],
        0,
    );
    assert_eq!(array(&selected["inputs"]["edit"]).len(), 1);
    assert_eq!(array(&selected["inputs"]["references"]).len(), 3);
    assert_fields(
        &selected["inputs"]["references"][1],
        json!({"kind": "alternate_take", "track": "Tr2"}),
    );

    for invalid in [
        "[{id: Tr1, audio: scene.wav}]",
        "[{id: same, audio: target1.wav}]",
        "[{id: twice, audio: scene.wav}, {id: twice, audio: take.wav}]",
        "[{id: missing, audio: absent.wav}]",
        "[{id: missing-target, audio: take.wav, kind: alternate_take}]",
        "[{id: unknown-target, audio: take.wav, kind: alternate_take, track: Tr9}]",
        "[{id: scene-target, audio: scene.wav, kind: other_scene, track: Tr1}]",
        "[{id: untyped-target, audio: take.wav, track: Tr1}]",
    ] {
        config(invalid);
        let rejected = cli_report(command(), work, work, "check", &[], 4);
        assert!(rejected.get("inputs").is_none(), "{invalid}: {rejected}");
    }
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn retained_source_script_reviews_are_published_and_acceptance_clears_them() {
    let binary = binary();
    let fixture = Fixture::with_prepared(false, false, 48_960, write_wav, |work| {
        fs::write(
            work.join("script.txt"),
            "あしたはいいてんきですね\nそれではまたあいましょう\n",
        )
        .unwrap();
        prepared(work)
    });
    let asr = transcript_observation(
        &fixture.track,
        verified_transcript(&fixture.track, &SCRIPT_READS),
    );
    let analysis_id = fixture.analyze_asr(&asr, None).unwrap();
    let archive = fixture.archived(analysis_id);
    let build = |ready: &otohane_plan::edit_v3::ReadyEditLedgerV3| {
        fixture
            .build_edit(analysis_id, ready, fixture.options(&binary))
            .unwrap()
    };
    let outcome = build(&voice_edit(&archive, &[], &[]));
    let build_id = outcome.build_id.unwrap();
    let artifact = outcome.artifact.unwrap();
    let read_json = |name| -> serde_json::Value { load_json(artifact.join(name)) };
    let report = read_json("build-report.json");
    let check = &report["checks"]["voice.script_check"];
    assert_eq!(
        read_json("output-check.json")["checks"]["voice.script_check"],
        *check
    );
    assert_fields(check, json!({"state": "measured", "required": true}));
    assert_eq!(
        check["pcm_sha256"],
        report["checks"]["voice.geometry"]["pcm_sha256"]
    );
    let items = array(&check["value"]);
    assert_eq!(
        items
            .iter()
            .map(|item| (item["kind"].as_str().unwrap(), item["source"].clone()))
            .collect::<Vec<_>>(),
        [
            ("script_unbound", json!([10_000, 13_000])),
            ("script_duplicate", json!([13_000, 21_000])),
            ("script_unbound", json!([21_000, 30_000])),
        ]
    );
    assert!(items[0]["note"]
        .as_str()
        .unwrap()
        .contains("リテイクの申告"));
    assert_eq!(array(&items[1]["utterances"]).len(), 2);
    assert_eq!(items[1]["utterances"][0]["retained_fraction"], 1.0);
    let mut decisions = read_json("edit.json");
    decisions["accepted_findings"] = json!([]);
    let mut accepted = Vec::new();
    for finding in array(&check["findings"]) {
        assert_eq!(finding["severity"], "review");
        let reason = OutcomeReason::Review(finding["id"].as_str().unwrap().to_owned());
        assert!(outcome.reasons.contains(&reason));
        accepted.push(reason);
        decisions["accepted_findings"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "reason": "合成音の指摘を受領",
                "finding_id": finding["id"],
                "fingerprint": finding["fingerprint"],
            }));
    }
    let active = fixture.root.path().join("accept-script.json");
    save_json(&active, &decisions);
    let checked = fixture
        .check_edit(
            analysis_id,
            checked_edit(&active),
            fixture.options(&binary),
            build_id,
            true,
        )
        .unwrap();
    assert_eq!(checked.build_id, Some(build_id));
    let remaining: Vec<_> = outcome
        .reasons
        .iter()
        .filter(|reason| !accepted.contains(reason))
        .cloned()
        .collect();
    assert_eq!(checked.reasons, remaining);
    let rebuilt = build(&load_edit(&active));
    assert_eq!(rebuilt.build_id, Some(build_id));
    assert_eq!(rebuilt.reasons, remaining);
    assert!(read_json("build-report.json")["acceptance"].is_object());

    decisions
        .as_object_mut()
        .unwrap()
        .remove("accepted_findings");
    save_json(&active, &decisions);
    let reopened = build(&load_edit(&active));
    assert_eq!(reopened.build_id, Some(build_id));
    assert_eq!(reopened.status.exit_code(), 2);
    assert_eq!(reopened.reasons, outcome.reasons);
    assert_eq!(read_json("build-report.json"), report);
    let status = fixture
        .check_edit(
            analysis_id,
            checked_edit(&active),
            fixture.options(&binary),
            build_id,
            false,
        )
        .unwrap();
    assert_eq!(status.build_id, Some(build_id));
    assert_eq!(status.status.exit_code(), 2);
    assert_eq!(status.reasons, outcome.reasons);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn cutcheck_m1_binds_recorded_transcripts_to_the_rendered_pcm() {
    use otohane_render::cutcheck::script::PARAKEET_VOCABULARY_SHA256;

    use otohane_render::cutcheck::script::RecordedScriptMatch;

    let binary = binary();
    let fixture = Fixture::new();
    let original = fixture.finish(&binary);
    let base = original.artifact.unwrap();
    let report = load_json(base.join("build-report.json"));
    let first = "せりふです";
    let second = "べつのせりふです";
    let first_times: Vec<_> = (1..=first.chars().count())
        .map(|i| i as f64 / 10.0)
        .collect();
    let raw_times: Vec<_> = first_times
        .iter()
        .copied()
        .chain((1..=second.chars().count()).map(|i| 7.0 + i as f64 / 40.0))
        .collect();
    let snapshot = &fixture.track.snapshot;
    let (bytes, recorded) = super::support::script_match_evidence(
        snapshot,
        report["timeline_sha256"].as_str().unwrap(),
        report["checks"]["voice.cutcheck.script-match"]["pcm_sha256"]
            .as_str()
            .unwrap(),
        &[(1, first), (2, second)],
        json!({"text":format!("{first}{second}"),"times":raw_times}),
        json!({"text":first,"times":first_times}),
    );
    let payload: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let decoded = |value: &serde_json::Value| {
        RecordedScriptMatch::decode(&serde_json::to_vec(value).unwrap()).unwrap()
    };
    let run = |recorded: &RecordedScriptMatch| {
        fixture
            .build_edit(
                fixture.analysis_id,
                &load_edit(&base.join("edit.json")),
                VoicePassOptions {
                    recorded_script_match: Some(recorded),
                    ..fixture.options(&binary)
                },
            )
            .unwrap()
    };
    let m1 = |path: &Path| -> serde_json::Value {
        let checks = load_json(path.join("cutcheck-result.json"));
        checks["metrics"]["m1"].clone()
    };
    let measured = run(&recorded);
    let id = measured.build_id.unwrap();
    assert_ne!(Some(id), original.build_id);
    assert_eq!(measured.status.exit_code(), 2);
    let measured_path = measured.artifact.unwrap();
    let result = m1(&measured_path);
    assert_eq!(result["state"], "measured");
    assert_eq!(result["pcm_sha256"], payload["voice_pcm_sha256"]);
    assert_eq!(result["value"]["items"][0]["L"], 2);
    assert_eq!(result["value"]["items"][0]["raw"], 1.0);
    let final_score = result["value"]["items"][0]["final_s"].as_f64().unwrap();
    assert!(final_score <= 0.8);
    assert_eq!(result["findings"][0]["severity"], "review");
    assert_eq!(
        result["value"]["provider_vocabulary_sha256"],
        PARAKEET_VOCABULARY_SHA256
    );
    assert_eq!(result["value"]["output"]["text"], first);
    let check_file = |path: &Path, update| {
        fixture.check_edit(
            fixture.analysis_id,
            checked_edit(path),
            VoicePassOptions {
                recorded_script_match: Some(&recorded),
                ..fixture.options(&binary)
            },
            id,
            update,
        )
    };
    let status = check_file(&measured_path.join("edit.json"), false).unwrap();
    assert_eq!(status.reasons, measured.reasons);

    let finding = &result["findings"][0];
    let finding_id = finding["id"].as_str().unwrap();
    let review = OutcomeReason::Review(finding_id.into());
    assert!(measured.reasons.contains(&review));
    let active = fixture.root.path().join("accept.json");
    let report_file = measured_path.join("build-report.json");
    let initial_report = fs::read(&report_file).unwrap();
    let original_mix = fs::read(measured_path.join("mix.wav")).unwrap();
    let editorial = fs::read(measured_path.join("edit.json")).unwrap();
    let mut accepted: serde_json::Value = serde_json::from_slice(&editorial).unwrap();
    accepted["accepted_findings"] = json!([{
        "reason": "合成台本で意図した読みを受領",
        "finding_id": finding_id,
        "fingerprint": "f".repeat(64),
    }]);
    let check = || check_file(&active, true);
    save_json(&active, &accepted);
    assert_eq!(check().unwrap_err().status().exit_code(), 4);
    assert_eq!(fs::read(&report_file).unwrap(), initial_report);

    accepted["accepted_findings"]
        .as_array_mut()
        .unwrap()
        .last_mut()
        .unwrap()["fingerprint"] = finding["fingerprint"].clone();
    save_json(&active, &accepted);
    let updated = check().unwrap();
    assert_eq!(updated.build_id, Some(id));
    let other_reasons: Vec<_> = measured
        .reasons
        .iter()
        .filter(|reason| **reason != review)
        .cloned()
        .collect();
    assert_eq!(updated.reasons, other_reasons);
    assert_eq!(
        updated.status,
        if other_reasons.is_empty() {
            Status::Complete
        } else {
            Status::Incomplete
        }
    );
    let published = fs::read(&report_file).unwrap();
    let receipt: serde_json::Value = serde_json::from_slice(&published).unwrap();
    assert_eq!(receipt["checks"]["voice.cutcheck.script-match"], result);
    assert_eq!(
        receipt["acceptance"]["verdict"]["answers"][0]["reason"],
        "合成台本で意図した読みを受領"
    );
    assert_eq!(
        fs::read(measured_path.join("mix.wav")).unwrap(),
        original_mix
    );
    let stored = check_file(&active, false).unwrap();
    assert_eq!(stored.status, updated.status);
    assert_eq!(stored.reasons, updated.reasons);
    assert_eq!(check().unwrap().reasons, updated.reasons);
    let mut changed_mix = original_mix.clone();
    *changed_mix.last_mut().unwrap() ^= 1;
    fs::write(measured_path.join("mix.wav"), changed_mix).unwrap();
    assert!(check().is_err());
    assert_eq!(fs::read(&report_file).unwrap(), published);
    fs::write(measured_path.join("mix.wav"), original_mix).unwrap();
    assert_eq!(run(&recorded).build_id, Some(id));
    assert_eq!(fs::read(&report_file).unwrap(), initial_report);
    let mut duplicate = accepted.clone();
    let findings = duplicate["accepted_findings"].as_array_mut().unwrap();
    findings.push(findings[0].clone());
    assert!(otohane_io::edit_v3::decode_edit_v3(&duplicate.to_string()).is_err());
    assert_eq!(fs::read(&report_file).unwrap(), initial_report);

    fs::write(&active, &editorial).unwrap();
    let withdrawn = check().unwrap();
    assert_eq!(withdrawn.reasons, measured.reasons);
    assert_eq!(fs::read(&report_file).unwrap(), initial_report);

    save_json(&active, &accepted);
    assert_eq!(check().unwrap().reasons, updated.reasons);
    for (change_authority, reseal) in [(false, false), (true, false), (false, true)] {
        let mut tampered: serde_json::Value = serde_json::from_slice(&published).unwrap();
        if change_authority {
            tampered["acceptance"]["verdict"]["answers"][0]["authority"] = json!("ai");
        } else {
            tampered["status"] = json!("complete");
            tampered["reasons"] = json!([]);
            tampered["acceptance"]["verdict"]["status"] = json!("complete");
            tampered["acceptance"]["verdict"]["reasons"] = json!([]);
        }
        if reseal {
            use sha2::{Digest, Sha256};
            tampered.as_object_mut().unwrap().remove("report_sha256");
            let checksum = Sha256::digest(serde_json::to_vec_pretty(&tampered).unwrap());
            tampered["report_sha256"] = json!(format!("{checksum:x}"));
        }
        save_pretty_json(&report_file, &tampered);
        for error in [
            check_file(&active, false).unwrap_err(),
            check().unwrap_err(),
        ] {
            assert_eq!(error.status().exit_code(), 4);
            assert!(matches!(error, VoicePassError::InvalidReport(_)));
            assert!(error
                .to_string()
                .contains("run build with the same arguments"));
            if reseal {
                assert!(error.to_string().contains("stored verdict does not follow"));
            }
        }
    }
    fs::rename(
        &report_file,
        fixture.root.path().join("damaged-report.json"),
    )
    .unwrap();
    assert_eq!(run(&recorded).build_id, Some(id));
    assert_eq!(fs::read(&report_file).unwrap(), initial_report);
    assert_eq!(check().unwrap().reasons, updated.reasons);
    assert_eq!(fs::read(&report_file).unwrap(), published);
    println!(
        "accept-only {finding_id}: exit {}, remaining {:?}, modified mix and wrong fingerprint rejected",
        updated.status.exit_code(),
        updated.reasons
    );

    let bound_gate = OutcomeReason::RequiredUnmeasured("voice.cutcheck.script-match".into());
    for field in [
        "provider_model_sha256",
        "provider_vocabulary_sha256",
        "normalization",
        "voice_pcm_sha256",
    ] {
        let mut wrong = payload.clone();
        if field == "voice_pcm_sha256" {
            wrong[field] = json!("f".repeat(64));
        } else {
            wrong.as_object_mut().unwrap().remove(field);
        }
        let draft = run(&decoded(&wrong));
        assert_eq!(draft.status.exit_code(), 2);
        assert!(draft.reasons.contains(&bound_gate));
        let result = m1(&draft.artifact.unwrap());
        assert_eq!(result["state"], "unmeasured");
        assert!(result["reason"]
            .as_str()
            .unwrap()
            .contains(if field == "voice_pcm_sha256" {
                "rendered voice PCM"
            } else {
                "CAL-18"
            }));
    }
    for (field, mismatch) in [
        ("provider", "synthetic-recorded".to_owned()),
        ("provider_model_sha256", "1".repeat(64)),
        ("provider_vocabulary_sha256", "2".repeat(64)),
        ("normalization", "unverified-version".to_owned()),
    ] {
        let mut wrong = payload.clone();
        wrong[field] = json!(mismatch);
        let draft = run(&decoded(&wrong));
        assert_eq!(draft.status.exit_code(), 2);
        assert!(draft.reasons.contains(&bound_gate));
        let result = m1(&draft.artifact.unwrap());
        assert_eq!(result["state"], "unmeasured");
        assert!(result["reason"]
            .as_str()
            .unwrap()
            .contains("differs from the pinned"));
    }
    println!("real voice PCM binds CAL-14: L2 scores 1.000 / {final_score:.3} and is review; missing and wrong CAL-18 identities or foreign PCM yield unmeasured / 2");
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn published_true_peak_stop_rejects_acceptance() {
    let binary = binary();
    let fixture = Fixture::with_prepared(
        false,
        false,
        48_960,
        |path, stepped, gain, head| {
            write_wav_with_carrier(path, stepped, gain, head, |frame| {
                if frame % 4 < 2 {
                    1.0
                } else {
                    -1.0
                }
            });
        },
        prepared,
    );
    let built = fixture.finish(&binary);
    let id = built.build_id.unwrap();
    let path = built.artifact.unwrap();
    let report_file = path.join("build-report.json");
    let report = fs::read(&report_file).unwrap();
    let published: serde_json::Value = serde_json::from_slice(&report).unwrap();
    let stop = array(&published["checks"]["mix.true_peak"]["findings"])
        .iter()
        .find(|finding| finding["severity"] == "stop")
        .expect("12 kHz repeated +,+,-,- creates a true peak stop at the standard target");
    assert!(built
        .reasons
        .contains(&OutcomeReason::Stop(stop["id"].as_str().unwrap().into())));
    let mut decisions = load_json(path.join("edit.json"));
    decisions["accepted_findings"] = json!([{
        "reason": "停止指摘への受領を試す",
        "finding_id": stop["id"],
        "fingerprint": stop["fingerprint"],
    }]);
    let active = fixture.root.path().join("accept-stop.json");
    save_json(&active, &decisions);
    let error = fixture
        .check_edit(
            fixture.analysis_id,
            checked_edit(&active),
            fixture.options(&binary),
            id,
            true,
        )
        .unwrap_err();
    assert_eq!(error.status().exit_code(), 4);
    assert!(error
        .to_string()
        .contains("accept requires exact review finding"));
    assert_eq!(fs::read(&report_file).unwrap(), report);
    let peak = published["checks"]["mix.true_peak"]["value"]["linear_by_channel"][0]
        .as_f64()
        .unwrap();
    println!(
        "measured true peak {:+.2} dBTP; exact stop fingerprint rejected with exit 4",
        20.0 * peak.log10()
    );
}
