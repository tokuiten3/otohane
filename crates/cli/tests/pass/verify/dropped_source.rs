use super::fixtures::{
    edit_document, voice_ranges, write_stereo_pcm24, ScriptCheck, VerifyHarness,
};
use crate::support::{write_frames, write_json, JsonFields, LedgerMutator, FRAMES, RATE};
use otohane_io::audio::{read_verified_pcm24, AudioReader};
use otohane_io::snapshot::hash_path;
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};

fn write_dropped_source(path: &Path, _: bool, _: f64, _: i64) {
    write_frames(path, 1, FRAMES, |frame| {
        if frame < 48_000 || (144_000..146_400).contains(&frame) || frame >= 336_001 {
            ((frame % 97 - 48) * 70) as i16
        } else {
            0
        }
    });
}

fn shifted_drop_edit() -> Value {
    let mut edit = edit_document(&VerifyHarness::new(false, ScriptCheck::Clean, true));
    edit["boundaries"][6]["frame"] = json!(336_001);
    edit
}

fn published_drops(edit: &mut Value) -> (VerifyHarness, PathBuf) {
    let build = VerifyHarness::with_ledger(
        voice_ranges(336_001),
        write_dropped_source,
        Some((edit, 0.0)),
        None,
    );
    let path = build.save_ledger(edit);
    (build, path)
}

pub(super) fn verification_publishes_dropped_source_and_reuses_existing_answers() {
    let mut edit = shifted_drop_edit();
    edit["boundaries"].rows_mut().push(json!({
        "id":"quiet-split", "frame":60_000, "origin":"quiet_valley"
    }));
    edit.segment(
        2,
        json!({"end": "quiet-split", "heard": null, "reason": "wait"}),
    );
    edit["segments"].rows_mut().insert(
        3,
        json!({
            "kind":"drop", "id":"reviewed-noise", "start":"quiet-split", "end":"second-start",
            "reason":"noise", "heard":"chapter-001"
        }),
    );
    let (build, edit_path) = published_drops(&mut edit);
    let asr = build.clean_asr();
    let initial = build.run(2, &[("--edit", &edit_path), ("--post-mix-asr", &asr)]);
    let manifest = build.manifest();
    let clips = manifest["dropped_clips"].rows();
    assert_eq!(clips.len(), 2);
    clips[0].assert_fields(json!({
        "segment_id": "reviewed-noise", "source_range": [60_000, 95_000],
        "reason": "noise", "heard": "chapter-001",
    }));
    assert_eq!(
        clips[0]["program_context"],
        json!({
            "before":{"source_frame":48_000,"program_frame":48_000,"seam_clip_id":"seam-001"},
            "after":{"source_frame":95_000,"program_frame":48_000,"seam_clip_id":"seam-001"}
        })
    );
    clips[1].assert_fields(json!({
        "segment_id": "drop-a", "source_range": [143_000, 336_001], "reason": "retake",
        "note": "演技を確認して不採用", "heard": "short-001",
    }));
    assert_eq!(
        clips[1]["program_context"],
        json!({
            "before":{"source_frame":143_000,"program_frame":96_000,"seam_clip_id":"seam-002"},
            "after":{"source_frame":336_001,"program_frame":120_000,"seam_clip_id":"seam-003"}
        })
    );

    let mut source = AudioReader::open(&build.fixture.root.path().join("edit.wav")).unwrap();
    for clip in clips {
        assert_eq!(clip["applied_gain_db"], 0.0);
        assert_eq!(clip["post_gain_peak_l_dbfs"], clip["post_gain_peak_r_dbfs"]);
        assert!(!initial["missing_clip_ids"]
            .rows()
            .contains(&clip["clip_id"]));
        let start = clip["source_range"][0].as_u64().unwrap();
        let end = clip["source_range"][1].as_u64().unwrap();
        let wav = build.out.join(clip["wav"].text());
        let hash = hash_path(&wav).unwrap();
        assert_eq!(clip["wav_sha256"], hash.to_hex());
        let audio = read_verified_pcm24(&wav, hash).unwrap();
        assert_eq!(audio.info.frames, end - start);
        assert_eq!(audio.info.sample_rate, RATE);
        assert_eq!(audio.info.channels, 1);
        let mut expected = vec![0.0; (end - start) as usize];
        source.seek_frame(start).unwrap();
        assert_eq!(source.read_frames(&mut expected).unwrap(), expected.len());
        assert_eq!(audio.samples, expected);
    }

    let manifest_path = build.out.join("manifest.json");
    let mut old_manifest = manifest.clone();
    old_manifest.fields_mut().remove("dropped_clips");
    write_json(&manifest_path, &old_manifest);
    fs::remove_dir_all(build.out.join("dropped")).unwrap();
    let (answers_path, answers) = build.save_answers();
    let files = [
        ("--edit", edit_path.as_path()),
        ("--answers", answers_path.as_path()),
        ("--post-mix-asr", asr.as_path()),
    ];
    build.run(0, &files);
    assert_eq!(build.manifest(), manifest);

    let mut old_metrics = manifest.clone();
    for clip in old_metrics["dropped_clips"].rows_mut() {
        for field in [
            "applied_gain_db",
            "post_gain_peak_l_dbfs",
            "post_gain_peak_r_dbfs",
            "post_gain_peak_dbfs",
            "post_gain_rms_dbfs",
            "post_gain_max_200ms_dbfs",
            "floor_excess_db",
            "non_quiet_wait_drop",
        ] {
            clip.fields_mut().remove(field);
        }
    }
    write_json(&manifest_path, &old_metrics);
    build.run(0, &files);
    assert_eq!(build.manifest(), manifest);

    let mut extra_answer = answers.clone();
    extra_answer["verdicts"].rows_mut().push(json!({
        "clip_id":clips[1]["clip_id"], "verdict":"pass"
    }));
    write_json(&answers_path, &extra_answer);
    assert!(build.run(4, &files)["error"]
        .text()
        .contains("未知のクリップ ID"));
    write_json(&answers_path, &answers);

    let wav = build.out.join(clips[1]["wav"].text());
    fs::write(wav, b"altered playback clip").unwrap();
    assert!(build.run(4, &files)["error"]
        .text()
        .contains("クリップが原音と一致しません"));
    assert_eq!(build.manifest(), manifest);
}

pub(super) fn verification_blocks_gain_audible_silence_claim_next_to_performance_and_oneshot() {
    let baseline = VerifyHarness::new(false, ScriptCheck::Clean, true);
    let (_, performance) = baseline.fixture.track.script.line_ids();
    let mut edit = edit_document(&baseline);
    let line = performance[1].as_str();
    edit.segment(2, json!({"reason": "retake"}))
        .segment(3, json!({"performance_lines": [line]}))
        .segment(
            4,
            json!({"performance_lines": [], "reason": "noise", "content": "silence"}),
        );
    edit["se_anchors"] = json!([{"se_key":"tap","boundary_id":"a","role":"point"}]);
    let with_peak = |edit: &mut Value, impulse, gain| {
        VerifyHarness::with_ledger(
            voice_ranges(336_000),
            |path, _, _, _| {
                write_stereo_pcm24(path, FRAMES, |frame| {
                    let level = match frame {
                        0..24_000 => 180_000,
                        149_000 => impulse,
                        _ => 2_300,
                    };
                    [level, -level]
                })
            },
            Some((edit, gain)),
            None,
        )
    };
    for (impulse, gain, blocking, answered_exit) in
        [(65_536, 6.0, true, 2), (112_000, -1.0, false, 0)]
    {
        let build = with_peak(&mut edit, impulse, gain);
        let asr = build.clean_asr();
        let result = build.run(2, &[("--post-mix-asr", &asr)]);
        let checks = &result["mechanical_checks"];
        let manifest = build.manifest();
        let clip = manifest["dropped_clips"].row("segment_id", &json!("drop-a"));
        assert_eq!(checks["blocking"], blocking, "{result}\n{clip}");
        assert_eq!(clip["non_quiet_wait_drop"], blocking);
        if blocking {
            assert_eq!(
                checks["edit_findings"][0],
                json!({
                    "kind":"non_lexical_line_adjacent_drop", "line_id":line, "segment_id":"drop-a",
                    "se_anchor_ids":["tap"], "source_audible":false, "post_gain_audible":true,
                    "verified_non_performance":true,
                })
            );
            assert_eq!(
                clip["non_lexical_lines"],
                json!([{
                    "line_id":line, "se_anchor_ids":["tap"], "source_audible":false, "verified_non_performance":true,
                }])
            );
        } else {
            let peak = clip["post_gain_peak_dbfs"].number();
            assert!((-39.0..-38.0).contains(&peak), "{peak}");
        }
        let (path, _) = build.save_answers();
        let answered = build.run(
            answered_exit,
            &[("--post-mix-asr", &asr), ("--answers", &path)],
        );
        if blocking {
            assert_eq!(answered["missing_clip_ids"], json!([]));
            assert_eq!(answered["mechanical_checks"]["blocking"], true);
        }
    }
}

pub(super) fn verification_requires_audible_drop_verdict_from_a_supplied_ledger() {
    let initial = VerifyHarness::new(false, ScriptCheck::Clean, true);
    let mut edit = edit_document(&initial);
    let performance = edit["segments"][4]
        .fields_mut()
        .remove("performance_lines")
        .unwrap();
    edit.segment(3, json!({"performance_lines": performance}))
        .segment(
            4,
            json!({"reason": "noise", "content": "noise", "heard": "drop-005"}),
        );
    let build =
        VerifyHarness::with_supplied_ledger(voice_ranges(336_000), write_dropped_source, &mut edit);
    assert!(!build.report.with_file_name("edit.json").exists());
    let path = build.save_ledger(&edit);
    let asr = build.clean_asr();
    let files = [
        ("--edit", path.as_path()),
        ("--post-mix-asr", asr.as_path()),
    ];
    build.run(2, &files);
    let (answers_path, answers) = build.passing_answers();
    let mut incomplete = answers.clone();
    incomplete["verdicts"]
        .rows_mut()
        .retain(|verdict| verdict["clip_id"] != "drop-005");
    write_json(&answers_path, &incomplete);
    let files = [files.as_slice(), &[("--answers", answers_path.as_path())]].concat();
    let result = build.run(2, &files);
    assert_eq!(result["mechanical_checks"]["blocking"], false);
    assert_eq!(result["missing_clip_ids"], json!(["drop-005"]));

    let performance = edit["segments"][3]
        .fields_mut()
        .remove("performance_lines")
        .unwrap();
    edit["segments"][0]["performance_lines"]
        .rows_mut()
        .extend(performance.rows().iter().cloned());
    write_json(&path, &edit);
    let error = build.run(4, &files);
    assert!(error["error"].text().contains("build の編集台帳"));
    let changed =
        VerifyHarness::with_supplied_ledger(voice_ranges(336_000), write_dropped_source, &mut edit);
    let path = changed.save_ledger(&edit);
    changed.run(2, &[("--edit", &path)]);
    let manifest = changed.manifest();
    let clip = manifest["dropped_clips"].row("clip_id", &json!("drop-005"));
    assert!(clip.get("non_lexical_lines").is_none());
    let (answers_path, _) = changed.save_answers();
    changed.run(
        0,
        &[
            ("--answers", &answers_path),
            ("--post-mix-asr", &changed.clean_asr()),
            ("--edit", &path),
        ],
    );
}

pub(super) fn verification_requires_explicit_verdicts_for_non_quiet_wait_and_noise_drops() {
    let mut edit = shifted_drop_edit();
    edit["segments"][2].fields_mut().remove("heard");
    let placed = edit["segments"][4]["performance_lines"][0].clone();
    edit["segments"][0]["performance_lines"]
        .rows_mut()
        .push(placed);
    edit.segment(
        4,
        json!({"performance_lines": [], "reason": "wait", "content": "breath"}),
    );
    let gain = 6.0;
    let build = VerifyHarness::with_ledger(
        voice_ranges(336_001),
        |path, _, _, _| {
            write_stereo_pcm24(path, FRAMES, |frame| {
                if frame == 48_048 {
                    [65_536, -65_536]
                } else if (149_000..158_600).contains(&frame) {
                    [-8_192, 16_384]
                } else {
                    [1_150, -2_300]
                }
            })
        },
        Some((&mut edit, gain)),
        None,
    );
    let edit_path = build.save_ledger(&edit);
    let asr = build.clean_asr();
    let verification = build.run(2, &[("--edit", &edit_path), ("--post-mix-asr", &asr)]);
    assert_eq!(verification["mechanical_checks"]["blocking"], false);
    let manifest = build.manifest();
    let drops = manifest["dropped_clips"].rows();
    assert_eq!(drops.len(), 2);
    let level = |amplitude: f64| 20.0 * (amplitude / 8_388_608.0).log10() + gain;
    let close = |value: &Value, expected: f64| {
        assert!(
            (value.number() - expected).abs() < 1e-5,
            "{value} != {expected}"
        );
    };
    assert_eq!(drops[0]["reason"], "noise");
    assert_eq!(drops[0]["heard"], Value::Null);
    close(&drops[0]["post_gain_peak_l_dbfs"], level(65_536.0));
    close(&drops[0]["post_gain_peak_r_dbfs"], level(65_536.0));
    close(&drops[0]["post_gain_peak_dbfs"], level(65_536.0));
    let rms =
        |frames: f64| ((65_536_f64.powi(2) + (frames - 1.0) * 2_300_f64.powi(2)) / frames).sqrt();
    close(&drops[0]["post_gain_rms_dbfs"], level(rms(47_000.0)));
    close(&drops[0]["post_gain_max_200ms_dbfs"], level(rms(9_600.0)));
    assert!(drops[0]["floor_excess_db"].number() < 12.0);
    assert_eq!(drops[1]["reason"], "wait");
    close(&drops[1]["post_gain_peak_l_dbfs"], level(8_192.0));
    close(&drops[1]["post_gain_peak_r_dbfs"], level(16_384.0));
    close(&drops[1]["post_gain_peak_dbfs"], level(16_384.0));
    close(&drops[1]["post_gain_max_200ms_dbfs"], level(16_384.0));
    close(
        &drops[1]["floor_excess_db"],
        level(16_384.0) - level(2_300.0),
    );
    for clip in drops {
        assert_eq!(clip["applied_gain_db"], gain);
        assert_eq!(clip["non_quiet_wait_drop"], true);
        let id = &clip["clip_id"];
        assert!(verification["missing_clip_ids"].rows().contains(id));
        assert!(verification["mechanical_checks"]["warnings"]
            .rows()
            .iter()
            .any(|warning| {
                warning["kind"] == "non_quiet_wait_drop" && warning["clip_id"] == *id
            }));
        let required = manifest["required_clips"].row("clip_id", &json!(*id));
        assert_eq!(required["kind"], "dropped");
        for field in ["wav", "wav_sha256", "source_range"] {
            assert_eq!(required[field], clip[field]);
        }
        assert_eq!(required["recommended_gain_db"], gain);
    }
    let (path, answers) = build.passing_answers();
    let mut missing = answers.clone();
    missing["verdicts"]
        .rows_mut()
        .retain(|verdict| verdict["clip_id"] != drops[0]["clip_id"]);
    write_json(&path, &missing);
    let files = [
        ("--edit", edit_path.as_path()),
        ("--post-mix-asr", asr.as_path()),
        ("--answers", path.as_path()),
    ];
    assert_eq!(
        build.run(2, &files)["missing_clip_ids"],
        json!([drops[0]["clip_id"]])
    );
    write_json(&path, &answers);
    build.run(0, &files);
    assert_eq!(build.manifest(), manifest);
    let mut tampered = manifest;
    let required = tampered["required_clips"]
        .rows_mut()
        .iter_mut()
        .find(|clip| clip["kind"] == "dropped")
        .unwrap();
    required["recommended_gain_db"] = json!(gain + 1.0);
    write_json(build.out.join("manifest.json"), &tampered);
    assert!(build.run(4, &files)["error"].text().contains("聴取索引"));
}

pub(super) fn verification_keeps_the_floor_check_when_the_track_contains_digital_silence() {
    let mut edit = shifted_drop_edit();
    edit.segment(4, json!({"reason": "wait", "content": "breath"}));
    let build = VerifyHarness::with_ledger(
        voice_ranges(336_001),
        |path, _, _, _| {
            write_frames(path, 1, FRAMES, |frame| {
                if (149_000..158_600).contains(&frame) {
                    104
                } else if !(48_000..336_001).contains(&frame) {
                    ((frame % 97 - 48) * 70) as i16
                } else {
                    0
                }
            });
        },
        Some((&mut edit, 0.0)),
        None,
    );
    let edit_path = build.save_ledger(&edit);
    let result = build.run(2, &[("--edit", &edit_path)]);
    let manifest = build.manifest();
    let drops = manifest["dropped_clips"].rows();
    assert_eq!(drops[0]["floor_excess_db"], 0.0);
    assert_eq!(drops[0]["non_quiet_wait_drop"], false);
    assert_eq!(drops[1]["segment_id"], "drop-a");
    assert!(drops[1]["post_gain_peak_dbfs"].number() < -38.0);
    assert!(drops[1]["floor_excess_db"].number() > 12.0);
    assert_eq!(drops[1]["non_quiet_wait_drop"], true);
    assert!(result["missing_clip_ids"]
        .rows()
        .contains(&drops[1]["clip_id"]));
}

pub(super) fn verification_exposes_audible_and_performance_drops_missing_heard() {
    let mut edit = shifted_drop_edit();
    let performance = edit["segments"][4]
        .fields_mut()
        .remove("performance_lines")
        .unwrap();
    edit.segment(
        2,
        json!({"performance_lines": performance, "note": "編集台帳で指定された演技"}),
    )
    .segment(4, json!({"reason": "retake"}));
    for index in [2, 4] {
        edit["segments"][index].fields_mut().remove("heard");
    }
    let (build, edit_path) = published_drops(&mut edit);
    let result = build.run(2, &[("--edit", &edit_path)]);
    let manifest = build.manifest();
    let clips = manifest["dropped_clips"].rows();
    assert_eq!(clips.len(), 2);
    for (clip, (segment, range)) in clips.iter().zip([
        ("discard", [48_000, 95_000]),
        ("drop-a", [143_000, 336_001]),
    ]) {
        assert_eq!(clip["segment_id"], segment);
        assert_eq!(clip["source_range"], json!(range));
        assert!(clip["heard"].is_null());
        assert!(result["mechanical_checks"]["edit_findings"]
            .rows()
            .iter()
            .any(|finding| {
                finding["kind"] == "MissingHeard" && finding["segment_id"] == segment
            }));
    }
    assert_eq!(clips[1]["reason"], "retake");
}

pub(super) fn verification_accepts_only_the_kind_of_proof_the_build_recorded() {
    let kinds = |content: Value, proofs: Value| {
        let mut edit = shifted_drop_edit();
        let performance = edit["segments"][4]
            .fields_mut()
            .remove("performance_lines")
            .unwrap();
        edit.segment(4, content)
            .segment(5, json!({"performance_lines": performance}));
        let build = VerifyHarness::with_drop_proofs(
            voice_ranges(336_001),
            write_dropped_source,
            &mut edit,
            proofs,
        );
        let edit_path = build.save_ledger(&edit);
        let result = build.run(2, &[("--edit", &edit_path)]);
        result["mechanical_checks"]["edit_findings"]
            .rows()
            .iter()
            .filter(|finding| finding["severity"] != "warning")
            .map(|finding| (finding["kind"].clone(), finding["segment_id"].clone()))
            .collect::<Vec<_>>()
    };
    let noise = json!({"content": "noise"});
    let unverified = [
        (json!("UnverifiedHeard"), json!("discard")),
        (json!("UnverifiedHeard"), json!("drop-a")),
    ];
    for proofs in [
        json!({}),
        json!({"discard": "unresolved", "drop-a": "unresolved"}),
        json!({"use-a": "owner_confirmed", "another": "owner_confirmed"}),
    ] {
        assert_eq!(kinds(noise.clone(), proofs), unverified);
    }
    let proven = |kind: &str| json!({"discard": "log_verified", "drop-a": kind});
    assert_eq!(kinds(noise, proven("log_verified")), []);

    let untagged = json!({"content": "performance", "replaced_by": "use-b"});
    assert_eq!(
        kinds(untagged.clone(), proven("log_verified")),
        [(json!("UniquePerformance"), json!("drop-a"))]
    );
    assert_eq!(kinds(untagged, proven("owner_confirmed")), []);
}

pub(super) fn verification_rejects_replaced_source_even_with_heard_for_every_drop() {
    let mut edit = shifted_drop_edit();
    let (build, edit_path) = published_drops(&mut edit);
    let source = build.fixture.root.path().join("edit.wav");
    write_frames(&source, 1, FRAMES, |_| 123);
    let result = build.run(4, &[("--edit", &edit_path)]);
    assert!(result["error"]
        .text()
        .contains("audio differs from the recorded SHA-256"));
    assert!(!build.out.exists());
}
