use super::fixtures::{
    emitted_frames, read_report, voice_clips, ObservationScenario, ReplayCase, PHRASE,
};
use crate::support::*;
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::interval::SourceRange;
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn unbound_verified_speech_can_be_kept_or_deleted_from_the_ir() {
    let mut case = ReplayCase::new(ObservationScenario::UnboundSpeech);
    let analyze = |case: &ReplayCase| {
        let result = case.analyze();
        otohane_io::analysis::decode(
            fs::read(artifact_path(&result)).unwrap(),
            &case.data.track.snapshot,
        )
        .unwrap()
    };
    assert_unbound_speech_decisions(case.root(), &case.data.track.snapshot, &analyze(&case));
    case.settings["tracks"]["Tr1"] = json!({"asr":"asr.json"});
    case.save();
    assert!(analyze(&case).input.candidates.is_empty());
}

#[test]
fn coverage_checks_unbound_readings_with_replayed_ctc() {
    let case = ReplayCase::new(ObservationScenario::Coverage);
    let report = case.analyze();
    assert!(read_report(&report)
        .0
        .get("independent_gap_evidence")
        .is_none());
    let document = read_json(reported_file(&report, "line-coverage.json"));
    let rows = array(&document["rows"]);
    assert_eq!(rows.len(), 9);
    let row = |text: &str| document["rows"].row("expected_text", &json!(text));
    let found = row("さしすせそ");
    assert_eq!(found["status"], "uncertain");
    assert_fields(found, json!({"reason": "ctc_reading_found", "takes": []}));
    assert_fields(
        &found["ctc"],
        json!({"window_source_frames": [72000, 192000], "emission_id": "ctc-emissions", "matched_source_frames": [107520, 125760], "mean_probability": 1.0, "supported_tokens": 10, "total_tokens": 10}),
    );
    for (text, status, reason, window) in [
        (
            "たたたた",
            "missing",
            "asr_unbound_ctc_no_match",
            [72000, 192000],
        ),
        ("くも", "uncertain", "ctc_reading_too_long", [72000, 192000]),
        (
            "みるみる",
            "uncertain",
            "asr_window_inconclusive",
            [240000, 320000],
        ),
        (
            "めろめろ",
            "uncertain",
            "asr_window_inconclusive",
            [344000, 365000],
        ),
    ] {
        let item = row(text);
        assert_fields(item, json!({"status":status, "reason":reason, "takes":[]}));
        assert_fields(
            &item["ctc"],
            json!({"window_source_frames":window,"emission_id":"ctc-emissions"}),
        );
        assert!(item["ctc"]["matched_source_frames"].is_null());
    }
    assert_fields(
        &row("くも")["ctc"],
        json!({"rejected_source_frames":[76800,190080],
            "mean_probability":0.9286, "supported_tokens":13, "total_tokens":14}),
    );
    assert_eq!(row("またあしたおあいしましょう")["status"], "mismatch");
}

#[test]
fn coverage_checks_between_neighboring_retakes() {
    let case = ReplayCase::new(ObservationScenario::CoverageRetake);
    let report = case.analyze();
    let document = read_json(reported_file(&report, "line-coverage.json"));
    let rows = array(&document["rows"]);
    assert_eq!(rows.len(), 3);
    let row = |text: &str| document["rows"].row("expected_text", &json!(text));
    let found = row("さしすせそ");
    assert_eq!(found["status"], "uncertain");
    assert_eq!(found["reason"], "marker_ctc_recovered", "{found}");
    assert!(found["ctc"].is_null(), "{found}");
    let takes = array(&found["takes"]);
    assert_eq!(takes.len(), 1, "{found}");
    assert_fields(
        &takes[0],
        json!({"asr_indices": [], "observed_text": "", "status": "uncertain", "source_frames": [108480, 125760]}),
    );
    let recovery = &takes[0]["marker_recovery"];
    assert_fields(
        recovery,
        json!({"kind": "entire_reading", "marker_frame": 96000, "emission_id": "ctc-emissions"}),
    );
    let takes = row(PHRASE)["takes"].as_array().unwrap();
    assert_eq!(takes.len(), 2, "{takes:?}");
    for (take, range) in takes.iter().zip([[24000, 72000], [192000, 240000]]) {
        assert_fields(take, json!({"status": "covered", "source_frames": range}));
    }
    assert_eq!(row("ゆっくりおやすみ")["status"], "covered");
}

#[test]
fn coarse_unverified_script_words_are_not_gap_candidates() {
    assert_scripted_gap_target(ObservationScenario::CoarseUnverified, false, 3);
}

#[test]
fn neighboring_script_suffix_with_matching_reading_is_not_a_gap_candidate() {
    assert_scripted_gap_target(ObservationScenario::ScriptedSuffix, true, 5);
}

fn assert_scripted_gap_target(
    scenario: ObservationScenario,
    verified_suffix: bool,
    target_index: usize,
) {
    let case = ReplayCase::new(scenario);
    let track = &case.data.track;
    let (document, evidence) = read_report(&case.analyze());
    let segments = array(&document["observations"][0]["segments"]);
    let target = &segments[target_index];
    let line = &track.script.lines[1].id;
    let (target_start, target_end) = (
        target["start"].as_i64().unwrap(),
        target["end"].as_i64().unwrap(),
    );
    if verified_suffix {
        assert_fields(
            target,
            json!({"position_verified":true, "dialogue_id":null}),
        );
        for (index, line) in [(1, 0), (target_index - 1, 1), (target_index + 1, 3)] {
            assert_eq!(segments[index]["dialogue_id"], track.script.lines[line].id);
        }
    } else {
        assert_fields(
            target,
            json!({"position_verified":false, "dialogue_id":line}),
        );
        for index in [target_index - 1, target_index + 1] {
            assert_eq!(segments[index]["dialogue_id"], *line);
        }
    }
    assert!(
        array(&evidence["reads"])
            .iter()
            .all(|read| !array(&read["asr_indices"]).contains(&json!(target_index))),
        "the scripted target must not appear as a dialogue read: {evidence}"
    );
    let candidates = array(&document["candidates"]);
    for candidate in candidates {
        let id = candidate["candidate_id"].as_str().unwrap_or_default();
        if !id.starts_with("gap-") {
            continue;
        }
        let (start, end) = (
            candidate["start"].as_i64().unwrap(),
            candidate["end"].as_i64().unwrap(),
        );
        assert!(
            end <= target_start || start >= target_end,
            "gap candidate {id} {start}..{end} intersects the scripted target {target_start}..{target_end}"
        );
    }
    assert!(
        candidates.iter().any(|candidate| {
            candidate["candidate_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("gap-"))
                && candidate["start"].as_i64().unwrap() < 145_920
                && candidate["end"].as_i64().unwrap() > 144_000
        }),
        "truly unbound speech must remain a gap candidate: {candidates:?}"
    );
}

fn assert_unbound_speech_decisions(
    root: &Path,
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    archive: &otohane_io::analysis::AnalysisArtifact,
) {
    use otohane_plan::discovery::CandidateInput;
    let input = &archive.input;
    let [CandidateInput { start, end, .. }] = input.candidates.as_slice() else {
        panic!("expected one unbound speech candidate");
    };
    assert_eq!((*start, *end), (144_000, 145_920));
    let segment = &archive.source_asr.as_deref().unwrap()[1];
    assert_eq!(segment.text, "失礼しました");
    assert!(segment.dialogue_id.is_none());
    let document: serde_json::Value = serde_json::from_slice(archive.bytes.as_slice()).unwrap();
    assert_eq!(
        document["observations"][0]["segments"][1]["position_verified"],
        true
    );
    let clock = input.binding.clock();
    let speech = SourceRange::from_values(clock, *start, *end).unwrap();
    let path = root.join("edit.json");
    for keep in [true, false] {
        let drops = if keep {
            vec![]
        } else {
            vec![(*start, *end, DropReasonV3::Noise)]
        };
        let authored = crate::support::voice_edit(archive, &drops, &[]);
        fs::write(
            &path,
            otohane_io::edit_v3::encode_edit_v3(authored.ledger()).unwrap(),
        )
        .unwrap();
        let ready = crate::support::load_edit(&path);
        let retained_frames = emitted_frames(&voice_clips(snapshot, &ready), speech);
        assert_eq!(retained_frames, if keep { speech.len() } else { 0 });
    }
}
