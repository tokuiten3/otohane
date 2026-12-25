use super::support::*;
use otohane_cli::{
    pass::VoicePassError,
    workflow::{OutcomeReason, WorkflowError},
};
use otohane_io::edit_v3::{decode_edit_v3, encode_edit_v3};
use otohane_plan::{
    edit_v3::ReadyEditLedgerV3,
    interval::{DisjointSpans, SourceRange},
    observation::{ObservationValue, UnalignedText},
};
use serde_json::json;
use std::{collections::BTreeMap, fs};

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn declared_post_edge_crossfade_replaces_protected_audio_fallback_and_renders() {
    let binary = binary();
    let fixture = Fixture::with_prepared(
        false,
        false,
        48_960,
        |path, stepped, amplitude, head| {
            write_wav_with_carrier(path, stepped, amplitude, head, |frame| {
                let time = frame as f64 / f64::from(RATE);
                let edge = [(0, head), (144_000, 146_400), (335_040, FRAMES)]
                    .into_iter()
                    .find(|&(start, end)| (start..end).contains(&frame))
                    .map_or(0.0, |(start, end)| {
                        ((frame - start).min(end - frame) as f64 / 240.0).min(1.0)
                    });
                let level = 0.25 + 0.75 * ((time - 0.5) / 0.05).clamp(0.0, 1.0);
                (std::f64::consts::TAU * (350.0 * time + 108.0 * time * time)).sin() * edge * level
            });
        },
        prepared,
    );
    let archive = fixture
        .analyze_asr(
            &fixture.asr,
            Some(&DisjointSpans::empty(fixture.audible.clock())),
        )
        .unwrap();
    let build = |edit: &ReadyEditLedgerV3| {
        fixture
            .build_edit(archive, edit, fixture.options(&binary))
            .unwrap()
    };
    let ready = fixture.edit(false);
    let result = build(&ready);
    assert_eq!(result.status.exit_code(), 2, "{:?}", result.reasons);
    assert!(!result
        .reasons
        .contains(&OutcomeReason::Review("voice.seam.fade-choice.0".into())));
    assert!(result.reasons.contains(&OutcomeReason::Review(
        "voice.seam.0.protected_short_fade".into()
    )));
    let artifact = result.artifact.unwrap();
    let timeline = load_json(artifact.join("timeline.json"));
    let transition = &timeline["seams"][0]["transition"];
    assert_eq!(transition["kind"], "ramps");
    let left = array(&transition["fade_out"]["program"]);
    assert_eq!(left[1].as_i64().unwrap() - left[0].as_i64().unwrap(), 144);
    let right = array(&transition["fade_in"]["program"]);
    assert_eq!(
        right[1].as_i64().unwrap() - right[0].as_i64().unwrap(),
        2304
    );
    assert_eq!(
        timeline["seams"][0]["fade_choice"]["requested"]["frames"],
        336
    );
    assert_fields(
        &timeline["seams"][0]["fade_choice"],
        json!({"fallback": "protected_audio", "review_required": true}),
    );
    let report = load_json(artifact.join("build-report.json"));
    let check = &report["checks"]["voice.seam.0.fade-choice"];
    assert_eq!(check["findings"][0]["severity"], "report");
    assert!(check["findings"][0]["reason"]
        .as_str()
        .unwrap()
        .contains("protected audio"));
    assert_eq!(
        check["pcm_sha256"],
        report["checks"]["voice.geometry"]["pcm_sha256"]
    );
    let short = &report["checks"]["voice.seam.0.protected_short_fade"];
    assert_eq!(
        check["conditions"]["review_covered_by"],
        short["findings"][0]["id"]
    );
    assert_eq!(
        check["conditions"]["review_covered_by_fingerprint"],
        short["findings"][0]["fingerprint"]
    );
    assert_eq!(check["findings"][0]["id"], "voice.seam.fade-choice.0");
    assert_eq!(check["target"], short["target"]);
    assert_eq!(short["check_id"], "voice.seam.protected_short_fade");
    assert_eq!(short["findings"][0]["severity"], "review");
    assert_eq!(short["value"]["fallback_fade_ms"], 3.0);
    assert!(short["value"]["adjacent_voice_db"].as_f64().unwrap() > -42.0);
    assert!(short["value"]["gap_ms"].is_number());
    let context = load_json(artifact.join("context.json"));
    assert_fields(
        &context,
        json!({"status": "draft", "workflow_status": "incomplete"}),
    );
    assert_eq!(context["reasons"], report["reasons"]);
    let reasons = array(&context["reasons"]);
    assert!(!reasons.contains(&json!({
        "kind": "review", "detail": "voice.seam.fade-choice.0"
    })));
    assert!(reasons.contains(&json!({
        "kind": "review", "detail": "voice.seam.0.protected_short_fade"
    })));
    let program = load_json(artifact.join("program-list.json"));
    assert!(program.get("unresolved_edit_questions").is_none());
    assert!(program.get("applied_answers").is_none());
    assert_fields(
        &context,
        json!({"analysis": "analysis.json", "edit": "edit.json"}),
    );
    assert!(context.get("questions").is_none());
    assert!(context.get("decisions").is_none());

    let mut edit: serde_json::Value =
        serde_json::from_str(&encode_edit_v3(ready.ledger()).unwrap()).unwrap();
    let decode = |doc: &serde_json::Value| {
        ReadyEditLedgerV3::try_from(decode_edit_v3(&doc.to_string()).unwrap()).unwrap()
    };
    let read = |root: &std::path::Path, name| fs::read(root.join(name)).unwrap();
    let read_json = |root: &std::path::Path, name| load_json(root.join(name));
    edit["seam_crossfades"] = json!([]);
    let empty = build(&decode(&edit));
    let empty_root = empty.artifact.unwrap();
    assert_eq!(
        read_json(&empty_root, "build-report.json")["decisions_sha256"],
        report["decisions_sha256"]
    );
    assert_eq!(
        read_json(&empty_root, "build-report.json")["output_wav_sha256"],
        report["output_wav_sha256"]
    );
    for name in ["timeline.json", "mix.wav"] {
        assert_eq!(read(&empty_root, name), read(&artifact, name));
    }

    let kept: Vec<_> = ready
        .ledger()
        .resolved_segments()
        .filter(|(segment, _)| {
            matches!(
                segment.kind,
                otohane_plan::edit_v3::SegmentKindV3::Use { .. }
            )
        })
        .collect();
    let [(left, left_range), (right, _), ..] = kept.as_slice() else {
        panic!("expected a voice seam")
    };
    let left_end = left_range.end().value();
    assert_eq!(fixture.protected.spans()[0].end().value(), left_end);
    edit["seam_crossfades"] = json!([{
        "left_segment": left.id.as_str(), "right_segment": right.id.as_str(),
        "before_ms": 0.0, "after_ms": 50.0,
    }]);
    let explicit = build(&decode(&edit));
    let explicit_root = explicit.artifact.unwrap();
    let timeline = read_json(&explicit_root, "timeline.json");
    let seam = &timeline["seams"][0];
    let fade = &seam["transition"];
    assert_fields(
        fade,
        json!({"kind": "crossfade", "law": "equal_power", "before": 0, "after": 2400, "left_handle": [left_end, left_end + 2400]}),
    );
    assert!(fade["right_handle"].is_null());
    assert!(seam.get("fade_choice").is_none());
    let explicit_report = read_json(&explicit_root, "build-report.json");
    assert_ne!(
        explicit_report["decisions_sha256"],
        report["decisions_sha256"]
    );
    assert_ne!(
        explicit_report["output_wav_sha256"]["voice"],
        report["output_wav_sha256"]["voice"]
    );
    let checks = &explicit_report["checks"];
    assert!(checks.get("voice.seam.0.fade-choice").is_none());
    assert!(checks.get("voice.seam.0.protected_short_fade").is_none());
    assert_eq!(
        checks["voice.seam.0.floor-step"]["pcm_sha256"],
        checks["voice.geometry"]["pcm_sha256"]
    );
    let cutcheck = read_json(&explicit_root, "cutcheck-result.json");
    let m5 = &cutcheck["metrics"]["m5"];
    assert_fields(m5, json!({"state": "measured", "findings": []}));

    edit["seam_crossfades"][0]["after_ms"] = json!(49.98);
    let shorter_root = build(&decode(&edit)).artifact.unwrap();
    let shorter_report = read_json(&shorter_root, "build-report.json");
    assert_ne!(
        shorter_report["decisions_sha256"],
        explicit_report["decisions_sha256"]
    );
    assert_eq!(
        read_json(&shorter_root, "timeline.json")["seams"][0]["transition"]["after"],
        2399
    );

    let repaired = fixture
        .build_edit(archive, &fixture.edit(true), fixture.options(&binary))
        .unwrap();
    assert_ne!(repaired.build_id, result.build_id);
    let repaired_root = repaired.artifact.unwrap();
    assert_ne!(repaired_root, artifact);
    assert!(artifact.join("mix.wav").is_file());
    assert!(repaired_root.join("mix.wav").is_file());
    assert!(!repaired.reasons.iter().any(
        |reason| matches!(reason, OutcomeReason::Review(id) if id.starts_with("voice.seam.fade-choice."))
    ));
    assert!(repaired.reasons.is_empty(), "{:?}", repaired.reasons);
    assert_eq!(repaired.status.exit_code(), 0);
    let uncut = &read_json(&repaired_root, "build-report.json")["checks"]
        ["voice.cutcheck.source-ctc-boundary"];
    assert_fields(
        uncut,
        json!({"state": "measured", "required": true, "value": {"edges": []}}),
    );

    let report_file = artifact.join("build-report.json");
    let sealed = fs::read(&report_file).unwrap();
    let report: serde_json::Value = serde_json::from_slice(&sealed).unwrap();
    let receipts = |check_id: &str| {
        report["checks"]
            .as_object()
            .unwrap()
            .values()
            .filter(|check| check["check_id"] == check_id)
            .cloned()
            .collect::<Vec<_>>()
    };
    let covered = receipts("voice.seam.fade-choice");
    let protected = receipts("voice.seam.protected_short_fade");
    assert!(!protected.is_empty());
    assert_eq!(covered.len(), protected.len());
    let active = fixture.root.path().join("accept-protected.json");
    let check = |accepted: &[serde_json::Value], update| {
        let mut edit = read_json(&artifact, "edit.json");
        edit["accepted_findings"] = accepted
            .iter()
            .map(|check| {
                json!({
                    "finding_id": check["findings"][0]["id"],
                    "fingerprint": check["findings"][0]["fingerprint"],
                    "reason": "合成音の短いフェードを受領",
                })
            })
            .collect();
        save_json(&active, &edit);
        fixture.check_edit(
            archive,
            checked_edit(&active),
            fixture.options(&binary),
            result.build_id.unwrap(),
            update,
        )
    };
    let rejected = check(&covered, true).unwrap_err();
    assert_eq!(rejected.status().exit_code(), 4, "{rejected:?}");
    assert_eq!(fs::read(&report_file).unwrap(), sealed);
    let remaining = vec![OutcomeReason::RequiredUnmeasured(
        "voice.cutcheck.source-ctc-boundary".into(),
    )];
    let accepted = check(&protected, true).unwrap();
    assert_eq!(accepted.build_id, result.build_id);
    assert_eq!(accepted.reasons, remaining);
    let receipt = read_json(&artifact, "build-report.json");
    assert_eq!(receipt["checks"], report["checks"]);
    assert_eq!(receipt["acceptance"]["measured_reasons"], report["reasons"]);
    assert_eq!(receipt["reasons"], json!(remaining));
    let stored = check(&protected, false).unwrap();
    assert_eq!(stored.status, accepted.status);
    assert_eq!(stored.reasons, remaining);
}

fn assert_quiet_handles(timeline: &serde_json::Value) {
    let fade = &timeline["seams"][0];
    assert_eq!(fade["fade_choice"]["branch"], "quiet_handles");
    assert_eq!(fade["fade_choice"]["requested"]["frames"], 4608);
    assert_fields(
        &fade["transition"],
        json!({"left_handle": [52_800, 55_104], "right_handle": [141_696, 144_000], "law": "equal_power"}),
    );
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn sealed_clean_observations_select_the_real_cal10_crossfade() {
    let binary = binary();
    let fixture = Fixture::with_prepared(false, false, 52_800, write_wav, prepared);
    let confirmed = fixture.spans(&[(52_800, 55_104), (141_696, 144_000)]);
    let archive = fixture.analyze_asr(&fixture.asr, Some(&confirmed)).unwrap();
    assert_ne!(archive, fixture.analysis_id);
    let build = || fixture.build_edit(archive, &fixture.edit(false), fixture.options(&binary));
    let result = build().unwrap();
    let root = result.artifact.unwrap();
    let timeline = load_json(root.join("timeline.json"));
    assert_quiet_handles(&timeline);
    let current = fixture
        .check_edit(
            archive,
            checked_edit(&root.join("edit.json")),
            fixture.options(&binary),
            result.build_id.unwrap(),
            false,
        )
        .unwrap();
    assert_eq!(current.status, result.status);
    assert_eq!(current.reasons, result.reasons);
    let evidence = fixture
        .analysis
        .join(archive.to_hex())
        .join("acoustic-evidence.json");
    let mut changed = fs::read(&evidence).unwrap();
    changed.push(b' ');
    fs::write(evidence, changed).unwrap();
    assert!(matches!(
        build(),
        Err(VoicePassError::Workflow(WorkflowError::StaleSnapshot))
    ));
    println!(
        "both verified 2304-frame handles produced the 4608-frame CAL-10 fade; modified evidence rejected"
    );
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn generated_clean_handles_reach_cal10_and_render() {
    let binary = binary();
    let fixture = Fixture::with_prepared(false, false, 52_800, write_wav, prepared);
    let clock = fixture.audible.clock();
    let mut transcript = fixture.transcript();
    transcript.unplaced_ranges = Some(DisjointSpans::empty(clock));
    transcript.unaligned = vec![UnalignedText {
        text: transcript.segments[0].text.clone(),
        window: SourceRange::from_values(clock, 0, 144_000).unwrap(),
    }];
    let asr = recorded(
        &fixture.track,
        "asr",
        ObservationValue::Asr(transcript),
        BTreeMap::new(),
    );
    let empty = DisjointSpans::empty(clock);
    let analysis_id = fixture.analyze_asr(&asr, Some(&empty)).unwrap();
    let archive = fixture.archived(analysis_id);
    let build = |reason| {
        let ready = voice_edit(&archive, &gap_drops(&archive, reason), &[]);
        let result = fixture
            .build_edit(analysis_id, &ready, fixture.options(&binary))
            .unwrap();
        let root = result.artifact.unwrap();
        let json_at = |name| load_json(root.join(name));
        (json_at("timeline.json"), json_at("build-report.json"))
    };
    let (timeline, report) = build(otohane_plan::edit_v3::DropReasonV3::Wait);
    assert_quiet_handles(&timeline);
    let program_frames = timeline["program_frames"].as_i64().unwrap();
    assert_eq!(
        report["checks"]["mix.geometry"]["value"]["frames"],
        program_frames
    );
    let borrowed_ir = report["gain"]["tracks"]["Tr1"]["retained_ir_sha256"].clone();
    assert!(borrowed_ir.is_string());
    let (timeline, report) = build(otohane_plan::edit_v3::DropReasonV3::Noise);
    let fade = &timeline["seams"][0];
    assert_ne!(fade["transition"]["kind"], "crossfade");
    assert_eq!(fade["fade_choice"]["fallback"], "unconfirmed_handle");
    assert_eq!(timeline["program_frames"], program_frames);
    let retained_ir = report["gain"]["tracks"]["Tr1"]["retained_ir_sha256"].clone();
    assert!(retained_ir.is_string());
    assert_ne!(retained_ir, borrowed_ir);
    println!("borrowable deletion produced the same 4608-frame CAL-10 fade without handwritten clean; a noise drop kept the cut unborrowed");
}
