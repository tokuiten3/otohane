use super::fixtures::{ScriptCheck, VerifyHarness};
use crate::support::{write_json, JsonFields, RATE};
use otohane_io::audio::read_verified_pcm24;
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};
use std::fs;

pub(super) fn verification_pack_extracts_every_event_and_overlapping_sections_from_mix() {
    let build = VerifyHarness::new(true, ScriptCheck::Clean, false);
    fs::create_dir(&build.out).unwrap();
    let initial = build.run(2, &[]);
    let manifest = build.manifest();
    assert_eq!(manifest["schema"], "otohane.verify.manifest.v1");
    let clips = manifest["required_clips"].rows();
    let span = |clip: &Value| {
        ["program_start_frames", "program_end_frames"].map(|field| clip[field].as_i64().unwrap())
    };
    let ids: Vec<_> = clips.iter().map(|clip| clip["clip_id"].text()).collect();
    assert_eq!(
        ids,
        [
            "seam-001",
            "seam-002",
            "seam-003",
            "se-001-oneshot",
            "se-002-start",
            "se-003-stop",
            "se-004-switch",
            "se-005-stop",
            "section-001",
            "section-002",
        ]
    );
    assert_eq!(initial["missing_clip_ids"], json!(ids));
    for clip in clips {
        let path = build.out.join(clip["wav"].text());
        let sha = ContentHash::parse_hex(clip["wav_sha256"].text()).unwrap();
        let audio = read_verified_pcm24(&path, sha).unwrap();
        let [start, end] = span(clip);
        assert_eq!(audio.info.channels, 2);
        assert_eq!(audio.info.sample_rate, RATE);
        assert_eq!(audio.info.frames, (end - start) as u64);
        for (frame, sample) in [
            (start, &audio.samples[..2]),
            (end - 1, &audio.samples[audio.samples.len() - 2..]),
        ] {
            let expected = (frame % 100_000 + 1) as f64 / 8_388_608.0;
            assert_eq!(sample, [expected, -expected]);
        }
    }
    assert_eq!(span(&clips[0]), [0, 120_000]);
    assert_eq!(clips[6]["event"]["previous_stop_frame"], 68_000);
    let sections = manifest["sections"].rows();
    assert_eq!(span(&sections[0])[0], 0);
    assert!(span(&sections[1])[0] < span(&sections[0])[1]);
    assert_eq!(span(&sections[1])[1], build.frames);
    assert_eq!(span(&clips[3])[1], 91 * i64::from(RATE) + 84_000);
    assert_eq!(
        sections[1]["clip_ids"],
        json!(["seam-003", "se-001-oneshot"])
    );
    assert!(sections[0]["clip_ids"]
        .rows()
        .contains(&json!("se-001-oneshot")));
    for section in sections {
        let [start, end] = span(section);
        assert!((60 * i64::from(RATE)..=90 * i64::from(RATE)).contains(&(end - start)));
    }
}

pub(super) fn verification_requires_one_current_structured_verdict_for_every_clip() {
    let build = VerifyHarness::new(false, ScriptCheck::Clean, false);
    let (path, answers) = build.start_with_answers();
    let result = build.run(2, &[("--answers", &path)]);
    assert_eq!(result["missing_clip_ids"], json!([]));
    assert_eq!(
        result["mechanical_checks"]["post_mix_asr"]["state"],
        "missing"
    );
    assert_eq!(result["mechanical_checks"]["blocking"], true);
    let asr = build.clean_asr();
    let run = |value: &Value, code| {
        write_json(&path, value);
        build.verify_answers(code, &path, &asr)
    };
    run(&answers, 0);
    let mut missing = answers.clone();
    let removed = missing["verdicts"].rows_mut().pop().unwrap();
    assert_eq!(
        run(&missing, 2)["missing_clip_ids"],
        json!([removed["clip_id"]])
    );
    for verdict in ["fail", "review"] {
        let mut answer = answers.clone();
        answer["verdicts"][0]["verdict"] = json!(verdict);
        answer["verdicts"][0]["note"] = json!("接合を再確認");
        assert_eq!(
            run(&answer, 2)["non_passing_verdicts"][0]["verdict"],
            verdict
        );
        answer["verdicts"][0]["note"] = json!("  ");
        run(&answer, 4);
    }
    for (parent, field, value) in [
        ("/verdicts/0", "clip_id", json!("missing-from-manifest")),
        ("", "build_id", json!("changed")),
        ("", "manifest_sha256", json!("changed")),
        ("", "unknown_field", json!("changed")),
        ("/verdicts/0", "unknown_field", json!(true)),
    ] {
        let mut invalid = answers.clone();
        invalid.pointer_mut(parent).unwrap()[field] = value;
        run(&invalid, 4);
    }
    let fresh = VerifyHarness::new(false, ScriptCheck::Clean, false);
    let wrong = fresh.fixture.root.path().join("wrong-answers.json");
    write_json(
        &wrong,
        &json!({
            "schema":"otohane.verify.answers.v1", "build_id":"wrong", "manifest_sha256":"wrong", "verdicts":[]
        }),
    );
    fresh.run(4, &[("--answers", &wrong)]);
    assert!(!fresh.out.join("manifest.json").exists());
    assert!(!fresh.out.join("sections").exists());

    let mut duplicate = answers.clone();
    duplicate["verdicts"]
        .rows_mut()
        .push(answers["verdicts"][0].clone());
    run(&duplicate, 4);
    let wav = build.manifest()["required_clips"][0]["wav"]
        .text()
        .to_owned();
    fs::write(build.out.join(wav), b"changed").unwrap();
    run(&answers, 4);
}

pub(super) fn verification_requires_complete_build_even_with_passing_answers_and_asr() {
    let build = VerifyHarness::with_status(false, ScriptCheck::Clean, false, "incomplete");
    let result = build.verify_passing(2);
    assert_eq!(result["missing_clip_ids"], json!([]));
    let checks = &result["mechanical_checks"];
    checks.assert_fields(json!({
        "build_status": "incomplete", "blocking": true,
    }));
    assert_eq!(checks["post_mix_asr"]["state"], "measured");
}
