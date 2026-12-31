#![cfg(test)]

use otohane_io::{
    edit_v3::{decode_edit_v3, encode_edit_v3, encode_edit_v3_without_accepts},
    script::Script,
};
use otohane_plan::{
    edit_v3::{DropReasonV3, SeamCrossfadeV3, SegmentKindV3},
    Error,
};
use serde_json::{json, Value};

fn decode(doc: &Value) -> std::io::Result<otohane_plan::edit_v3::EditLedgerV3> {
    decode_edit_v3(&doc.to_string())
}
fn document() -> Value {
    let sha = "ab".repeat(32);
    let mint = format!("mint:{sha}:30");
    json!({
        "schema": "otohane.edit.v3",
        "work_id": "work",
        "track_id": "Tr1",
        "source": {"source_id": "voice", "sha256": sha, "clock_id": 17, "sample_rate": 48000, "frame_count": 100},
        "marker": {"media_id": "marker", "sha256": "cd".repeat(32), "clock_id": 17, "sample_rate": 48000, "frame_count": 100},
        "boundaries": [
            {"id": "source-end", "frame": 100, "origin": "source_edge"},
            {"id": "source-start", "frame": 0, "origin": "source_edge"},
            {"id": mint, "frame": 30, "origin": "minted"},
            {"id": "reading", "frame": 60, "origin": "reading_edge"},
        ],
        "segments": [
            {"id": "spoken", "start": "source-start", "end": mint, "kind": "use", "order": 2, "lines": ["dialogue"], "performance_lines": ["performance"], "note": "採用"},
            {"id": "pause", "start": mint, "end": "reading", "kind": "drop", "reason": "wait", "heard": "excerpt"},
            {"id": "draft", "start": "reading", "end": "source-end", "kind": "unreviewed", "note": "未確認"},
        ],
        "se_anchors": [
            {"se_key": "cue", "boundary_id": mint, "role": "point"},
            {"se_key": "loop", "boundary_id": "source-start", "role": "start"},
            {"se_key": "loop", "boundary_id": "reading", "role": "stop"},
        ],
    })
}

fn crossfade_document() -> Value {
    let mut doc = document();
    doc["boundaries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "next", "frame": 80, "origin": "reading_edge"}));
    doc["segments"][0].as_object_mut().unwrap().remove("order");
    doc["segments"][2] = json!({"id": "second", "start": "reading", "end": "next", "kind": "use"});
    doc["segments"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "third", "start": "next", "end": "source-end", "kind": "use"}));
    doc
}

fn fade(left: &str, right: &str, before_ms: f64, after_ms: f64) -> Value {
    json!({"left_segment": left, "right_segment": right, "before_ms": before_ms, "after_ms": after_ms})
}

#[test]
fn seam_crossfades_round_trip_and_empty_keeps_the_original_encoding() {
    let mut doc = crossfade_document();
    let original = encode_edit_v3_without_accepts(&decode(&doc).unwrap()).unwrap();
    doc["seam_crossfades"] = json!([]);
    let empty = decode(&doc).unwrap();
    assert_eq!(encode_edit_v3(&empty).unwrap(), original);
    let mut crossfade = fade("spoken", "second", 0.0, 0.03125);
    crossfade["note"] = json!("余韻をつなぐ");
    doc["seam_crossfades"] = json!([crossfade]);
    let ledger = decode(&doc).unwrap();
    let encoded = encode_edit_v3_without_accepts(&ledger).unwrap();
    assert_ne!(encoded, original);
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap()["seam_crossfades"],
        doc["seam_crossfades"]
    );
    assert_eq!(decode_edit_v3(&encoded).unwrap(), ledger);

    for (index, order) in [(0, 1), (2, 3), (3, 2)] {
        doc["segments"][index]["order"] = json!(order);
    }
    doc["seam_crossfades"] = json!([fade("spoken", "third", 0.0, 0.125)]);
    assert!(decode(&doc).is_ok());
}

#[test]
fn seam_crossfades_reject_invalid_segments_frames_and_handles() {
    let mut doc = crossfade_document();
    let valid = fade("spoken", "second", 0.0, 0.125);
    let rejects = |doc: &Value, reason: &str| {
        let error = decode(doc).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(error.to_string().contains(reason), "{error}");
    };
    for (invalid, reason) in [
        (
            fade("spoken", "third", 0.0, 0.125),
            "adjacent in playback order",
        ),
        (
            fade("spoken", "pause", 0.0, 0.125),
            "reference use segments",
        ),
        (
            fade("missing", "second", 0.0, 0.125),
            "reference use segments",
        ),
        (
            fade("second", "third", 0.0, 0.125),
            "discontinuous source seam",
        ),
        (
            fade("spoken", "second", -0.125, 0.125),
            "finite and nonnegative",
        ),
        (
            fade("spoken", "second", 0.0, -0.125),
            "finite and nonnegative",
        ),
        (fade("spoken", "second", 0.0, 0.02), "at least two frames"),
        (
            fade("spoken", "second", 1.0, 0.0),
            "duration exceeds a use segment",
        ),
        (
            fade("spoken", "second", 0.0, 1.0),
            "duration exceeds a use segment",
        ),
    ] {
        doc["seam_crossfades"] = json!([invalid]);
        rejects(&doc, reason);
    }
    doc["seam_crossfades"] = json!([valid, valid]);
    rejects(&doc, "duplicate seam_crossfades pair");

    for (index, order) in [(0, 2), (2, 1), (3, 3)] {
        doc["segments"][index]["order"] = json!(order);
    }
    doc["seam_crossfades"] = json!([fade("second", "spoken", 0.125, 0.0)]);
    rejects(&doc, "handle exceeds source extent");
    doc["seam_crossfades"] = json!([fade("second", "spoken", 0.0, 0.125)]);
    rejects(&doc, "handle intersects a retained voice body");

    doc["segments"][2]["order"] = json!(3);
    doc["segments"][3]["order"] = json!(1);
    doc["seam_crossfades"] = json!([fade("third", "spoken", 0.0, 0.125)]);
    rejects(&doc, "handle exceeds source extent");

    let ledger = decode(&crossfade_document()).unwrap();
    for nonfinite in [f64::NAN, f64::INFINITY] {
        let crossfade = SeamCrossfadeV3 {
            left_segment: ledger.segments()[0].id.clone(),
            right_segment: ledger.segments()[2].id.clone(),
            before_ms: 0.0,
            after_ms: nonfinite,
            note: None,
        };
        assert_eq!(
            ledger.clone().with_seam_crossfades(vec![crossfade]),
            Err(Error::Invalid(
                "seam_crossfades milliseconds must be finite and nonnegative"
            ))
        );
    }
}

#[test]
fn json_round_trip_preserves_typed_bindings_and_boundary_ids() {
    let ledger = decode(&document()).unwrap();
    assert_eq!(ledger.binding().clock().id(), 17);
    assert_eq!(ledger.marker().unwrap().media_id().as_str(), "marker");
    assert_eq!(ledger.se_anchors()[0].boundary_id, ledger.segments()[0].end);
    assert!(matches!(
        ledger.segments()[1].kind,
        SegmentKindV3::Drop {
            reason: DropReasonV3::Wait,
            heard: Some(_),
            ..
        }
    ));
    let encoded = encode_edit_v3(&ledger).unwrap();
    assert_eq!(decode_edit_v3(&encoded).unwrap(), ledger);
    let value: Value = serde_json::from_str(&encoded).unwrap();
    assert!(ledger.accepted_findings().is_empty());
    assert!(value.get("accepted_findings").is_none());
    assert!(value["segments"][1].get("content").is_none());
    assert_eq!(value["segments"][0]["start"], "source-start");
    assert_eq!(
        value["segments"][1]["start"],
        value["se_anchors"][0]["boundary_id"]
    );
}

#[test]
fn drop_content_round_trips_and_participates_in_edit_identity() {
    let mut doc = document();
    let encode = |doc: &Value| encode_edit_v3_without_accepts(&decode(doc).unwrap()).unwrap();
    let original = encode(&doc);
    doc["segments"][1]["content"] = Value::Null;
    assert_eq!(encode(&doc), original);
    for content in ["silence", "breath", "performance", "noise", "staff"] {
        doc["segments"][1]["content"] = json!(content);
        let encoded = encode(&doc);
        assert_ne!(encoded, original);
        let round_trip: Value = serde_json::from_str(&encoded).unwrap();
        assert_eq!(round_trip["segments"][1]["content"], content);
        assert_eq!(encode(&round_trip), encoded);
    }
    doc["segments"][1]["content"] = json!("other");
    assert!(decode(&doc).is_err());
}

#[test]
fn finding_acceptances_round_trip_without_changing_encoded_edit_choices() {
    let mut doc = document();
    let original = encode_edit_v3(&decode(&doc).unwrap()).unwrap();
    let acceptance =
        json!({"finding_id":"script_unbound:1", "fingerprint":"abc", "reason":"演技を残す"});
    doc["accepted_findings"] = json!([acceptance]);
    let ledger = decode(&doc).unwrap();
    assert_eq!(
        ledger.accepted_findings()[0].finding_id.as_str(),
        "script_unbound:1"
    );
    assert_eq!(ledger.accepted_findings()[0].reason, "演技を残す");
    let encoded = encode_edit_v3(&ledger).unwrap();
    assert_eq!(decode_edit_v3(&encoded).unwrap(), ledger);
    assert_eq!(encode_edit_v3_without_accepts(&ledger).unwrap(), original);

    for (field, value) in [
        ("finding_id", json!("invalid id")),
        ("reason", json!(" \t")),
        ("fingerprint", json!("")),
        ("unknown", json!(true)),
    ] {
        doc["accepted_findings"] = json!([acceptance]);
        doc["accepted_findings"][0][field] = value;
        assert!(decode(&doc).is_err(), "{field}");
    }
    doc["accepted_findings"] = json!([acceptance, acceptance]);
    assert!(decode(&doc)
        .unwrap_err()
        .to_string()
        .contains("duplicate accepted finding"));
}

#[test]
fn rejects_unknown_fields_and_invalid_bindings_and_references() {
    let base = document();
    for (pointer, extra_field) in [
        ("", "extra"),
        ("/source", "extra"),
        ("/marker", "extra"),
        ("/boundaries/0", "extra"),
        ("/segments/0", "start_frame"),
        ("/segments/1", "frame"),
        ("/segments/2", "end_frame"),
        ("/se_anchors/0", "frame"),
    ] {
        let mut invalid = base.clone();
        invalid.pointer_mut(pointer).unwrap()[extra_field] = json!(17);
        let error = decode(&invalid).unwrap_err();
        assert!(
            error.to_string().contains("unknown field"),
            "{pointer}: {error}"
        );
    }
    for (path, value) in [
        ("/schema", json!("otohane.edit.v4")),
        ("/segments/0/start", json!("missing")),
        ("/segments/0/end", json!(30)),
        ("/se_anchors/0/boundary_id", json!("missing")),
        ("/se_anchors/0/boundary_id", json!(30)),
        ("/boundaries/2/frame", json!(31)),
        ("/boundaries/0/frame", json!(-1)),
        ("/marker/clock_id", json!(20)),
    ] {
        let mut invalid = base.clone();
        *invalid.pointer_mut(path).unwrap() = value;
        assert_eq!(
            decode(&invalid).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData,
            "{path}"
        );
    }
}

#[test]
fn binding_digests_accept_any_hex_case_and_reject_everything_else() {
    let lowercase = encode_edit_v3(&decode(&document()).unwrap()).unwrap();
    for (binding, reason) in [
        ("source", r#"Invalid("source extent or sha256")"#),
        (
            "marker",
            r#"Invalid("marker binding must match source clock and extent")"#,
        ),
    ] {
        let mut doc = document();
        let digest = doc[binding]["sha256"].as_str().unwrap().to_uppercase();
        doc[binding]["sha256"] = json!(digest);
        assert_eq!(encode_edit_v3(&decode(&doc).unwrap()).unwrap(), lowercase);
        for digest in ["ab".repeat(31), "gg".repeat(32), "声".repeat(32)] {
            doc[binding]["sha256"] = json!(digest);
            assert_eq!(decode(&doc).unwrap_err().to_string(), reason);
        }
    }
}

#[test]
fn loaded_script_supplies_dialogue_and_performance_ids_in_order() {
    let scratch = tempfile::tempdir().unwrap();
    let path = scratch.path().join("script.txt");
    std::fs::write(
        &path,
        "こんにちは\n[演技: ため息]\n[ト書き: 暗転]\n[SE: ドア]\nまたね\n【息を吐く】\n",
    )
    .unwrap();
    let script = Script::load(&path).unwrap();
    let (dialogue, performance) = script.line_ids();
    assert_eq!(
        dialogue.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
        [script.lines[0].id.as_str(), script.lines[4].id.as_str()]
    );
    assert_eq!(
        performance.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
        [script.lines[1].id.as_str(), script.lines[5].id.as_str()]
    );
}

#[test]
fn omitted_lines_keep_their_reason_and_remain_part_of_the_encoded_edit_choices() {
    let mut doc = document();
    let old_edit = encode_edit_v3_without_accepts(&decode(&doc).unwrap()).unwrap();
    doc["omitted_lines"] = json!([
        {"line_id":"unrecorded", "reason":"not_recorded", "note":"未収録"},
        {"line_id":"cut", "reason":"director_cut", "note":"演出で省略"},
    ]);
    let ledger = decode(&doc).unwrap();
    let encoded = encode_edit_v3_without_accepts(&ledger).unwrap();
    assert_ne!(encoded, old_edit);
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap()["omitted_lines"],
        doc["omitted_lines"]
    );
    assert_eq!(decode_edit_v3(&encoded).unwrap(), ledger);
    doc["omitted_lines"][0]["reason"] = json!("unspecified");
    assert!(decode(&doc).is_err());
}

#[test]
fn heard_lines_round_trip_validate_membership_and_bind_to_edit_identity() {
    let mut doc = document();
    let old_edit = encode_edit_v3_without_accepts(&decode(&doc).unwrap()).unwrap();
    doc["heard_lines"] = json!([
        {"line_id":"dialogue", "segment_id":"spoken", "heard":"excerpt", "note":"実聴で該当use区間に発話あり"},
    ]);
    let ledger = decode(&doc).unwrap();
    let encoded = encode_edit_v3_without_accepts(&ledger).unwrap();
    assert_ne!(encoded, old_edit);
    assert_eq!(
        serde_json::from_str::<Value>(&encoded).unwrap()["heard_lines"],
        doc["heard_lines"]
    );
    assert_eq!(decode_edit_v3(&encoded).unwrap(), ledger);

    let entry = doc["heard_lines"][0].clone();
    let mut empty_note = doc.clone();
    empty_note["heard_lines"][0]["note"] = json!("   ");
    assert!(decode(&empty_note).is_err());

    let mut wrong_seg = doc.clone();
    wrong_seg["heard_lines"][0]["segment_id"] = json!("pause");
    assert!(decode(&wrong_seg).is_err());

    let mut missing_line = doc.clone();
    missing_line["heard_lines"][0]["line_id"] = json!("other-line");
    assert!(decode(&missing_line).is_err());

    let mut dup = doc;
    dup["heard_lines"] = json!([entry.clone(), entry]);
    assert!(decode(&dup).is_err());
}

#[test]
fn interleaved_voice_allocations_require_a_confirmed_split_and_exact_coverage() {
    use otohane_io::edit_v4::{decode, encode};
    use otohane_plan::decisions::Id;
    use std::collections::BTreeMap;
    let mut edit = document();
    edit["speaker"] = json!("A");
    edit["se_anchors"] = json!([]);
    edit["segments"][0]["lines"] = json!(["b0001", "b0003"]);
    edit["segments"][0]["performance_lines"] = json!([]);
    edit["boundaries"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"gap","origin":"quiet_valley","frame":12}));
    let mut doc = json!({"schema":"otohane.edit.v4","track":"Tr1","work_id":"work","voices":{
        "A":{"edit":edit,"allocations":[{"segment":"spoken","utterance_id":"b0001","src_start":0,"src_end":30}]}
    }});
    let slots = BTreeMap::from([(
        "A".to_owned(),
        BTreeMap::from([
            (Id::parse("b0001".into()).unwrap(), 0),
            (Id::parse("b0003".into()).unwrap(), 2),
        ]),
    )]);
    let read = |doc: &Value| decode(&serde_json::to_vec(doc).unwrap(), &slots);
    assert!(read(&doc)
        .unwrap_err()
        .to_string()
        .contains("unsplit_interleaved_use"));
    doc["voices"]["A"]["allocations"] = json!([
        {"segment":"spoken","utterance_id":"b0001","src_start":0,"src_end":12},
        {"segment":"spoken","utterance_id":"b0003","src_start":12,"src_end":30}
    ]);
    doc["voices"]["A"]["se_anchors"] = json!({
        "se0001": {"kind": "program", "block_id": "b0001", "edge": "start", "pan": 0.375}
    });
    for pair in [false, true] {
        let mut expected = slots.clone();
        let mut valid = doc.clone();
        if pair {
            expected.insert("B".into(), slots["A"].clone());
            valid["voices"]["B"] = valid["voices"]["A"].clone();
            valid["voices"]["B"]["edit"]["speaker"] = json!("B");
        }
        let parse = |v: &Value| decode(&serde_json::to_vec(v).unwrap(), &expected);
        parse(&valid).unwrap();
        let mut reversed = valid.clone();
        let parts = &mut reversed["voices"]["A"]["allocations"];
        parts[0]["utterance_id"] = json!("b0003");
        parts[1]["utterance_id"] = json!("b0001");
        assert!(parse(&reversed)
            .unwrap_err()
            .to_string()
            .contains("order reversed"));
        let lane = &mut valid["voices"]["A"];
        lane["edit"]["segments"][0]["lines"] = json!(["b0001"]);
        lane["allocations"].as_array_mut().unwrap().pop();
        lane["allocations"][0]["src_end"] = json!(30);
        assert!(parse(&valid)
            .unwrap_err()
            .to_string()
            .contains("missing required"));
    }
    let ledgers = read(&doc).unwrap();
    let encoded = encode(&ledgers).unwrap();
    assert_eq!(decode(&encoded, &slots).unwrap(), ledgers);
    let encoded = String::from_utf8(encoded).unwrap();
    for (field, value) in [("frame_count", "1"), ("A", "{}")] {
        let key = format!("\"{field}\":");
        let duplicate = encoded.replacen(&key, &format!("{key} {value}, {key}"), 1);
        let error = decode(duplicate.as_bytes(), &slots)
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("duplicate") && error.contains(field),
            "{error}"
        );
    }
    doc["voices"]["A"]["allocations"][1]["src_start"] = json!(11);
    assert!(read(&doc)
        .unwrap_err()
        .to_string()
        .contains("allocation coverage"));
}

#[test]
fn unison_heads_share_program_frames_and_overlapping_source_probes_return_both_lanes() {
    use otohane_io::{
        edit_v4::decode,
        timeline_v3::{LaneInput, Timeline},
    };
    use otohane_plan::snapshot::ContentHash;
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.yaml");
    std::fs::write(&path, "schema: otohane.script.v1\nvariant: recording\ncast: {A: {}, B: {}}\ntimeline:\n  - kind: unison\n    id: b0001\n    sync: per_line_speech_onset\n    lines:\n      - id: b0002\n        voices: {A: {id: b0003, text: あ}, B: {id: b0004, text: い}}\n      - id: b0005\n        voices: {A: {id: b0006, text: う}, B: {id: b0007, text: え}}\n").unwrap();
    let script = Script::load(&path).unwrap();
    let mut voices = serde_json::Map::new();
    for (speaker, ids) in [("A", ["b0003", "b0006"]), ("B", ["b0004", "b0007"])] {
        let mut edit = document();
        edit["speaker"] = json!(speaker);
        edit["source"]["source_id"] = json!(format!("work_Tr1:voice:{speaker}:edit"));
        edit["se_anchors"] = json!([]);
        edit["segments"][0]["lines"] = json!(ids);
        edit["segments"][0]["performance_lines"] = json!([]);
        voices.insert(
            speaker.into(),
            json!({"edit":edit,"allocations":[
                {"segment":"spoken","utterance_id":ids[0],"src_start":0,"src_end":15},
                {"segment":"spoken","utterance_id":ids[1],"src_start":15,"src_end":30}
            ]}),
        );
    }
    let doc = json!({"schema":"otohane.edit.v4","track":"Tr1","work_id":"work","voices":voices});
    let ledgers = decode(
        &serde_json::to_vec(&doc).unwrap(),
        &script.voice_slots().unwrap(),
    )
    .unwrap();
    let input = |speaker: &str, ids: [&str; 2], ranges: [[i64; 2]; 2]| LaneInput {
        ir: None,
        edges: None,
        quiet: vec![],
        analysis_id: ContentHash::parse_hex(&"cd".repeat(32)).unwrap(),
        ledger: &ledgers[speaker],
        cue_candidates: Default::default(),
        snapshot: ContentHash::parse_hex(&"ab".repeat(32)).unwrap(),
        speech: ids
            .into_iter()
            .zip(ranges)
            .map(|(id, range)| (id.to_owned(), vec![range]))
            .collect(),
    };
    let mut inputs = BTreeMap::from([
        (
            "A".into(),
            input("A", ["b0003", "b0006"], [[4, 15], [15, 29]]),
        ),
        (
            "B".into(),
            input("B", ["b0004", "b0007"], [[2, 15], [15, 30]]),
        ),
    ]);
    let t = Timeline::plan(
        &script,
        &inputs,
        48000,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(t.lanes["A"].clips[0].program, [0, 15]);
    assert_eq!(t.lanes["B"].clips[0].program, [2, 17]);
    assert_eq!(t.lanes["A"].clips[1].program, [17, 32]);
    assert_eq!(t.lanes["B"].clips[1].program, [17, 32]);
    assert_eq!(t.excerpt("b0002", "b0005").unwrap(), [0, 32]);
    assert!(t.excerpt("b0003", "b0003").is_err());
    let roundtrip = Timeline::decode(&serde_json::to_vec(&t).unwrap()).unwrap();
    assert_eq!(roundtrip.project([4, 5], None).unwrap().len(), 2);
    assert_eq!(
        roundtrip.project([2, 3], Some("B")).unwrap()[0]["program"],
        json!([4, 5])
    );
    inputs
        .get_mut("B")
        .unwrap()
        .speech
        .insert("b0007".into(), vec![[17, 30]]);
    let shifted = Timeline::plan(
        &script,
        &inputs,
        48000,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    assert_eq!(shifted.lanes["A"].clips[1].program, [19, 34]);
    assert_eq!(shifted.lanes["B"].clips[1].program, [17, 32]);

    let lane = inputs.get_mut("B").unwrap();
    let clock = lane.ledger.edit().binding().clock();
    let spans = |values: &[[i64; 2]]| {
        use otohane_plan::interval::{DisjointSpans, SourceRange};
        DisjointSpans::new(
            clock,
            values
                .iter()
                .map(|&[a, b]| SourceRange::from_values(clock, a, b).unwrap())
                .collect(),
        )
        .unwrap()
    };
    lane.edges = Some([
        spans(&[[0, 100]]),
        spans(&[[0, 1], [12, 18], [28, 100]]),
        spans(&[]),
    ]);
    lane.speech.remove("b0007");
    let both = Timeline::plan(
        &script,
        &inputs,
        48000,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    let b = &both.lanes["B"].clips;
    assert_eq!(b[0].program[0] + 2, 4);
    assert_eq!(b[1].program[0] + 3, both.lanes["A"].clips[1].program[0]);
    assert_eq!(b[1].acoustic.as_deref(), Some([[18, 28]].as_slice()));
    assert!(b[1].speech.is_empty());
    assert_eq!(
        Timeline::decode(&serde_json::to_vec(&both).unwrap()).unwrap(),
        both
    );

    std::fs::write(&path, json!({"schema":"otohane.script.v1","variant":"recording","cast":{"A":{},"B":{}},
        "timeline":[{"kind":"utterance","id":"b0003","speaker":"A","text":"あ"},
        {"kind":"utterance","id":"b0004","speaker":"B","text":"い","gap_override_s":0.001},
        {"kind":"parallel_group","id":"b0005","lead":{"id":"b0006","speaker":"A","text":"う"},
        "concurrent":[{"id":"b0007","speaker":"B","text":"え","role":"peer","anchor":"start","offset_ms":-1}]}]}).to_string()).unwrap();
    let regular = Script::load(&path).unwrap();
    let placed = Timeline::plan(
        &regular,
        &inputs,
        48000,
        &Default::default(),
        &Default::default(),
    )
    .unwrap();
    let (a, b) = (&placed.lanes["A"].clips, &placed.lanes["B"].clips);
    assert_eq!(b[0].program[0] + 1 - a[0].program[1], 48);
    assert_eq!(b[1].program[0], b[0].program[1]);
    assert_eq!(a[1].program[0] - (b[1].program[0] + 3), 48);
}

#[test]
fn speaker_spacing_and_parallel_edit_controls_apply_on_the_program_clock() {
    use otohane_io::{
        edit_v4::decode,
        timeline_v3::{LaneInput, Timeline},
    };
    use otohane_plan::snapshot::ContentHash;
    use std::collections::BTreeMap;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.yaml");
    let plan = |timeline: Value, omit_b: bool| -> std::io::Result<Timeline> {
        let doc = json!({"schema":"otohane.script.v1","variant":"recording","cast":{"a":{},"b":{}},"timeline":timeline});
        std::fs::write(&path, doc.to_string())?;
        let script = Script::load(&path)?;
        let mut voices = serde_json::Map::new();
        for (speaker, id) in [("a", "b0001"), ("b", "b0003")] {
            let mut edit = document();
            edit["speaker"] = json!(speaker);
            edit["source"]["source_id"] = json!(format!("work_Tr1:voice:{speaker}:edit"));
            edit["segments"][0]["lines"] = json!([id]);
            edit["segments"][0]["performance_lines"] = json!([]);
            edit["se_anchors"] = json!([]);
            let mut allocations =
                json!([{"segment":"spoken","utterance_id":id,"src_start":0,"src_end":30}]);
            if speaker == "b" && omit_b {
                edit["segments"][0] = json!({"id":"spoken","kind":"drop","start":"source-start","end":edit["boundaries"][2]["id"],"reason":"wait","heard":"excerpt"});
                edit["omitted_lines"] =
                    json!([{"line_id":id,"reason":"not_recorded","note":"omitted"}]);
                allocations = json!([]);
            }
            voices.insert(
                speaker.into(),
                json!({"edit":edit,"allocations":allocations}),
            );
        }
        let ledgers = decode(
            &serde_json::to_vec(
                &json!({"schema":"otohane.edit.v4","track":"Tr1","work_id":"work","voices":voices}),
            )?,
            &script.voice_slots()?,
        )?;
        let hash = ContentHash::parse_hex(&"ab".repeat(32)).unwrap();
        let inputs = ledgers
            .iter()
            .map(|(s, l)| {
                let id = if s == "a" { "b0001" } else { "b0003" };
                (
                    s.clone(),
                    LaneInput {
                        ir: None,
                        edges: None,
                        quiet: vec![[0, 100]],
                        analysis_id: hash,
                        snapshot: hash,
                        ledger: l,
                        cue_candidates: Default::default(),
                        speech: BTreeMap::from([(id.to_owned(), vec![[4, 20]])]),
                    },
                )
            })
            .collect();
        Timeline::plan(
            &script,
            &inputs,
            48000,
            &Default::default(),
            &Default::default(),
        )
    };
    let a = json!({"id":"b0001","kind":"utterance","speaker":"a","text":"あ","se_events":[{"id":"se0002","label":"chime","at":"end"}]});
    let b = json!({"id":"b0003","kind":"utterance","speaker":"b","text":"い"});
    let mut bed = b.clone();
    bed["kind"] = json!("bed_start");
    bed["duration_hint_sec"] = json!(20);
    let stop = json!({"kind":"bed_stop","speaker":"b","id":"b0004"});
    let placed = plan(json!([bed, a, stop]), false).unwrap();
    let clip = &placed.lanes["b"].clips[0];
    assert_eq!(clip.program, [0, 20]);
    assert_eq!(clip.source, [0, 20]);
    assert_eq!(clip.fade_out, 20);
    assert_eq!(placed.blocks["b0001"], [0, 30]);
    assert_eq!(placed.program_frames, 30);
    let omitted = plan(json!([bed, a, stop]), true).unwrap();
    assert!(omitted.lanes["b"].clips.is_empty());
    assert_eq!(omitted.program_frames, placed.program_frames);
    assert!(plan(json!([bed, stop, a]), false).is_err());
    let clash = json!({"kind":"utterance","speaker":"b","id":"b0005","text":"い"});
    assert!(plan(json!([bed, clash, a, stop]), false)
        .unwrap_err()
        .to_string()
        .contains("same-speaker"));
    assert!(plan(json!([bed, a]), false).is_err());
    assert!(plan(json!([stop, a, b]), false).is_err());
    bed["duration_hint_sec"] = json!(0);
    assert!(plan(json!([bed, a, stop]), false).is_err());
    let spacing = plan(
        json!([
            a,
            {"id":"b0002","kind":"se_event","mode":"standalone_gap","gap_override_s":0.45,"se":{"id":"se0001","label":"bell"}},
            b
        ]),
        false,
    )
    .unwrap();
    assert_eq!(spacing.blocks["b0001"], [0, 30]);
    assert_eq!(spacing.blocks["b0002"], [30, 21630]);
    assert_eq!(spacing.lanes["a"].clips.len(), 1);
    assert_eq!(spacing.lanes["b"].clips[0].program, [21630, 21660]);
    assert_eq!(spacing.se_anchors["se0001"], 30);
    assert_eq!(spacing.se_anchors["se0002"], 30);
    assert_eq!(spacing.excerpt("b0001", "b0001").unwrap(), [0, 30]);

    let doc = json!({
        "schema":"otohane.script.v1","variant":"recording","cast":{"a":{},"b":{}},
        "timeline":[
            {"id":"b0001","kind":"utterance","speaker":"a","text":"あ"},
            {"id":"b0002","kind":"se_event","mode":"standalone_gap","gap_override_s":0.45,"se":{"id":"se0001","label":"bell"}},
            {"id":"b0003","kind":"utterance","speaker":"b","text":"い"}
        ]
    });
    std::fs::write(&path, doc.to_string()).unwrap();
    let seam_script = Script::load(&path).unwrap();
    let make_seam = |anchor_to_seam: bool| -> std::io::Result<Timeline> {
        let mut voices = serde_json::Map::new();
        for (speaker, id) in [("a", "b0001"), ("b", "b0003")] {
            let mut edit = document();
            edit["speaker"] = json!(speaker);
            edit["source"]["source_id"] = json!(format!("work_Tr1:voice:{speaker}:edit"));
            edit["se_anchors"] = json!([]);
            let allocations = if speaker == "a" {
                let b0 = edit["boundaries"][1]["id"].clone();
                let b_mid = edit["boundaries"][2]["id"].clone();
                let b_end = edit["boundaries"][3]["id"].clone();
                let b_src_end = edit["boundaries"][0]["id"].clone();
                edit["segments"] = json!([
                    {"id":"u0","kind":"use","start":b0,"end":b_mid,"lines":[id]},
                    {"id":"u1","kind":"use","start":b_mid,"end":b_end,"lines":[id]},
                    {"id":"drop_rest","kind":"drop","start":b_end,"end":b_src_end,"reason":"wait","heard":"drop-a-001"}
                ]);
                if anchor_to_seam {
                    voices.insert(
                        "a".into(),
                        json!({
                            "edit": edit,
                            "allocations": [
                                {"segment":"u0","utterance_id":id,"src_start":0,"src_end":30},
                                {"segment":"u1","utterance_id":id,"src_start":30,"src_end":60}
                            ],
                            "se_anchors": {"se0001":{"kind":"source","voice":"a","segment":"u0","boundary":b_mid,"edge":"end"}}
                        }),
                    );
                    continue;
                }
                json!([
                    {"segment":"u0","utterance_id":id,"src_start":0,"src_end":30},
                    {"segment":"u1","utterance_id":id,"src_start":30,"src_end":60}
                ])
            } else {
                edit["segments"][0]["lines"] = json!([id]);
                edit["segments"][0]["performance_lines"] = json!([]);
                json!([{"segment":"spoken","utterance_id":id,"src_start":0,"src_end":30}])
            };
            voices.insert(
                speaker.into(),
                json!({"edit":edit,"allocations":allocations}),
            );
        }
        let ledgers = decode(
            &serde_json::to_vec(
                &json!({"schema":"otohane.edit.v4","track":"Tr1","work_id":"work","voices":voices}),
            )?,
            &seam_script.voice_slots()?,
        )?;
        let hash = ContentHash::parse_hex(&"ab".repeat(32)).unwrap();
        let inputs = ledgers
            .iter()
            .map(|(s, l)| {
                let (id, speech) = if s == "a" {
                    ("b0001", vec![[4, 50]])
                } else {
                    ("b0003", vec![[4, 20]])
                };
                (
                    s.clone(),
                    LaneInput {
                        ir: None,
                        edges: None,
                        quiet: vec![[0, 100]],
                        analysis_id: hash,
                        snapshot: hash,
                        ledger: l,
                        cue_candidates: Default::default(),
                        speech: BTreeMap::from([(id.to_owned(), speech)]),
                    },
                )
            })
            .collect();
        Timeline::plan(
            &seam_script,
            &inputs,
            48000,
            &BTreeMap::from([("se0001".to_owned(), [0, 21600])]),
            &Default::default(),
        )
    };
    assert!(make_seam(true)
        .unwrap_err()
        .to_string()
        .contains("SpacingUnavailable"));
    assert_eq!(make_seam(false).unwrap().se_anchors["se0001"], 60);

    let blocked_doc = json!({
        "schema": "otohane.script.v1",
        "variant": "recording",
        "cast": {"a": {}, "b": {}},
        "timeline": [
            {"id": "b0005", "kind": "utterance", "speaker": "b", "text": "い"},
            {"id": "b0001", "kind": "utterance", "speaker": "a", "text": "あ", "transition": "overlap"},
            {"id": "b0002", "kind": "se_event", "mode": "standalone_gap", "gap_override_s": 0.45, "se": {"id": "se0001", "label": "bell"}}
        ]
    });
    std::fs::write(&path, blocked_doc.to_string()).unwrap();
    let blocked_script = Script::load(&path).unwrap();
    let mut blocked_voices = serde_json::Map::new();
    for (speaker, id, end) in [("b", "b0005", 40), ("a", "b0001", 4)] {
        let mut edit = document();
        edit["speaker"] = json!(speaker);
        edit["source"]["source_id"] = json!(format!("work_Tr1:voice:{speaker}:edit"));
        edit["se_anchors"] = json!([]);
        let b0 = edit["boundaries"][1]["id"].clone();
        let b_mid = json!(format!(
            "mint:{}:{end}",
            edit["source"]["sha256"].as_str().unwrap()
        ));
        edit["boundaries"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": b_mid, "frame": end, "origin": "minted"}));
        edit["segments"] = json!([
            {"id": "spoken", "kind": "use", "start": b0, "end": b_mid, "lines": [id]},
            {"id": "tail", "kind": "drop", "start": b_mid, "end": edit["boundaries"][0]["id"], "reason": "wait", "heard": "drop-a-001"}
        ]);
        blocked_voices.insert(speaker.into(), json!({"edit": edit, "allocations": [{"segment": "spoken", "utterance_id": id, "src_start": 0, "src_end": end}]}));
    }
    let blocked_ledgers = decode(
        &serde_json::to_vec(&json!({"schema": "otohane.edit.v4", "track": "Tr1", "work_id": "work", "voices": blocked_voices}))
            .unwrap(),
        &blocked_script.voice_slots().unwrap(),
    )
    .unwrap();
    let hash = ContentHash::parse_hex(&"ab".repeat(32)).unwrap();
    let blocked_inputs: BTreeMap<String, LaneInput<'_>> = blocked_ledgers
        .iter()
        .map(|(s, l)| {
            let (id, speech, quiet) = if s == "a" {
                ("b0001", vec![[0, 4]], vec![])
            } else {
                ("b0005", vec![[0, 39]], vec![[39, 40]])
            };
            (
                s.clone(),
                LaneInput {
                    ir: None,
                    edges: None,
                    quiet,
                    analysis_id: hash,
                    snapshot: hash,
                    ledger: l,
                    cue_candidates: Default::default(),
                    speech: BTreeMap::from([(id.to_owned(), speech)]),
                },
            )
        })
        .collect();
    let blocked = Timeline::plan(
        &blocked_script,
        &blocked_inputs,
        48000,
        &BTreeMap::from([("se0001".to_owned(), [0, 100])]),
        &Default::default(),
    )
    .unwrap_err();
    assert!(
        blocked.to_string().contains("SpacingUnavailable"),
        "{blocked}"
    );
    let mut parallel = json!({"id":"b0002","kind":"parallel_group","lead":a,"concurrent":[{"id":"b0003","speaker":"b","text":"い","anchor":"start","role":"overlay","offset_ms":2100}]});
    assert!(plan(json!([parallel]), false)
        .unwrap_err()
        .to_string()
        .contains("parallel_lane_overflow"));
    parallel["max_overrun_ms"] = json!(2100);
    assert_eq!(
        plan(json!([parallel]), false).unwrap().blocks["b0003"][0],
        100800
    );
    assert!(plan(json!([parallel]), true)
        .unwrap_err()
        .to_string()
        .contains("unallocated utterance"));
    parallel["allow_solo"] = json!(true);
    assert!(plan(json!([parallel]), true).unwrap().lanes["b"]
        .clips
        .is_empty());
}
