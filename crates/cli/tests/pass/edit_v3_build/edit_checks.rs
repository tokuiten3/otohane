use super::fixtures::{
    finding, Case, Scenario, BUILD_EDIT_ARGS, FIRST, FRAMES, MISREAD, PROMPT, RETAKE, SECOND_FRAME,
    TRACK_MAP, UNRELATED,
};
use crate::support::{
    public_cli, public_report, read_json as read, write_frames, write_json as write, JsonFields,
    LedgerMutator,
};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::process::Command;

pub(super) fn rendered_asr_opt_in_without_an_installed_server_stops_the_build() {
    let case = Case::fixture(Scenario::Clean, true);
    let command = case.command();
    let mut args = BUILD_EDIT_ARGS.iter().map(OsStr::new).collect::<Vec<_>>();
    args.push(OsStr::new("--final-asr"));
    let root = case.root.path();
    let report = public_report(public_cli(command, root, root, "build", &args), "build", 4);
    assert!(report.to_string().contains("--final-asr"), "{report}");
    assert!(!root.join("output/synthetic_Tr1").exists());
}

pub(super) fn edit_v3_help_matches_map_requirements() {
    let output = Command::new(env!("CARGO_BIN_EXE_otohane"))
        .arg("--help")
        .output()
        .unwrap();
    assert!(output.status.success());
    let help = String::from_utf8(output.stdout).unwrap();
    for command in ["build", "check"] {
        assert!(help.contains(&format!(
            "otohane {command} <work> [--analysis DIR] --edit PATH --map PATH"
        )));
    }
    assert!(help.contains(
        "otohane check <work> --build-report FILE [--analysis DIR] [--edit PATH] [--map PATH]"
    ));
    assert!(help.contains(
        "otohane install [--offline] [--verify] [--machine-home DIR] [--onnx-dir DIR] [--ort-lib FILE] [--json]"
    ));
    assert!(help.contains("otohane check <work> [--track ID] [--json]"));
    for retired in [
        "otohane listen ",
        "otohane verify ",
        "otohane audition-se ",
        "carry-decisions",
        "--decisions",
        "--old-analysis",
        "--review-range",
        "--intake",
        "--lane-draft",
    ] {
        assert!(!help.contains(retired), "{retired}");
    }
    for flag in ["--version", "-V"] {
        let output = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .arg(flag)
            .output()
            .unwrap();
        assert!(output.status.success(), "{flag}");
        assert_eq!(
            String::from_utf8(output.stdout).unwrap().trim(),
            format!("otohane {}", env!("CARGO_PKG_VERSION"))
        );
    }
    let align_help = Command::new(env!("CARGO_BIN_EXE_otohane"))
        .args(["align", "--help"])
        .output()
        .unwrap();
    assert!(align_help.status.success());
    let align_text = String::from_utf8(align_help.stdout).unwrap();
    assert!(
        align_text.starts_with("otohane align ") && align_text.contains("\nalign:"),
        "{align_text}"
    );
    assert!(!align_text.contains("作品入力:"), "{align_text}");
}

pub(super) fn check_warns_about_unconfigured_marker_audio() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("recording")).unwrap();
    fs::write(root.join("script.txt"), FIRST).unwrap();
    write(
        root.join("recording.json"),
        &json!({
            "schema": "otohane.v2-recorded-inputs.v1", "soundcraft": "unused", "tracks": {},
        }),
    );
    let configure = |tracks: &str, marker: Option<&str>| {
        let marker = marker.map_or(String::new(), |name| format!(", marker: {name}"));
        fs::write(
            root.join("otohane.yaml"),
            format!(
                "schema: otohane.work.v1\nwork_id: synthetic\ntracks: [{tracks}]\nscript: script.txt\noutput: output\n\
             audio: {{edit: 'recording/{{track}}.wav'{marker}}}\n\
             recording: {{marker_detection: {{threshold: 0.25, min_gap_frames: 1}}}}\n"
            ),
        )
        .unwrap();
    };
    for track in ["Tr1", "Tr10", "Intro"] {
        write_frames(
            &root.join(format!("recording/{track}.wav")),
            2,
            SECOND_FRAME,
            |_| 0,
        );
    }
    let marker = "recording/take_MaRkEr_001.WAV";
    let check = |track| Case::cli_at(root, "check", &["--track", track], 0)["tracks"][0].clone();
    configure("Tr1, Tr10, Intro", None);
    assert_eq!(check("Tr1")["reasons"], json!([]));
    write_frames(&root.join(marker), 1, SECOND_FRAME, |_| 0);
    write_frames(
        &root.join("recording/Intro-marker.wav"),
        1,
        SECOND_FRAME,
        |_| 0,
    );
    fs::write(root.join("recording/Tr10-marker.txt"), "notes").unwrap();
    let warning = finding(&check("Tr1"), "unused_marker_track");
    assert_eq!(warning["detail"]["blocking"], false);
    assert_eq!(warning["detail"]["finding"]["path"], marker);
    assert_eq!(check("Tr10")["reasons"], json!([]));
    assert_eq!(
        finding(&check("Intro"), "unused_marker_track")["detail"]["finding"]["path"],
        "recording/Intro-marker.wav"
    );
    configure("Tr1", Some(marker));
    assert_eq!(check("Tr1")["reasons"], json!([]));
    configure("Tr10", None);
    assert_eq!(check("Tr10")["reasons"].rows().len(), 2);

    let sibling_marker = "Marker/Marker_track01.wav";
    fs::create_dir_all(root.join("Original")).unwrap();
    fs::create_dir_all(root.join("Marker")).unwrap();
    write_frames(
        &root.join("Original/KU100_track01.wav"),
        2,
        SECOND_FRAME,
        |_| 0,
    );
    write_frames(&root.join(sibling_marker), 1, SECOND_FRAME, |_| 0);
    fs::write(
        root.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\ntracks: [Tr1]\nscript: script.txt\noutput: output\n\
         audio: {edit: 'Original/KU100_track{nn}.wav'}\n\
         recording: {marker_detection: {threshold: 0.25, min_gap_frames: 1}}\n",
    )
    .unwrap();
    assert_eq!(
        finding(&check("Tr1"), "unused_marker_track")["detail"]["finding"]["path"],
        sibling_marker
    );
}

pub(super) fn retake_validation_requires_grounded_speech() {
    for (scenario, first, second, expected) in [
        (Scenario::RetakeWithUnboundSpeech, MISREAD, RETAKE, 0),
        (Scenario::SpoofedRetake, PROMPT, UNRELATED, 2),
    ] {
        let case = Case::fixture(scenario, true);
        let ledger = read(case.ledger(1));
        let line = &ledger["segments"][4]["lines"][0];
        let segments = case.source_asr();
        segments[1].assert_fields(json!({"text":first,"dialogue_id":line}));
        assert_eq!(segments[2]["text"], second);
        assert!(segments[2]["dialogue_id"].is_null());
        let checked = case.check(&ledger, expected);
        if expected == 0 {
            assert_eq!(segments[1]["position_verified"], true);
            assert_eq!(segments[2]["position_verified"], false);
        } else {
            assert_eq!(
                finding(&checked, "dialogue_line_outside_use")["detail"]["finding"]["line_id"],
                *line
            );
        }
    }
}

pub(super) fn edit_check_reports_a_short_unattributed_island_without_blocking() {
    let case = Case::fixture(Scenario::PauseBounds, true);
    let mut ledger = read(case.ledger(1));
    let checked = case.check(&ledger, 0);
    let orphan = finding(&checked, "orphan_short_use");
    assert_eq!(orphan["detail"]["blocking"], false);
    assert_eq!(
        orphan["detail"]["finding"],
        json!({
            "kind": "orphan_short_use", "segment_id": "quiet-chain", "duration_ms": 50.0
        })
    );

    let chapter = ledger["segments"].row("id", &json!("retake"))["heard"].clone();
    let island = ledger["segments"]
        .rows_mut()
        .iter_mut()
        .find(|segment| segment["id"] == "quiet-chain")
        .unwrap();
    island["kind"] = json!("drop");
    island["reason"] = json!("wait");
    island["heard"] = chapter;
    island["content"] = json!("silence");
    let repaired = case.check_heard(&ledger, 0);
    assert!(!repaired["reasons"]
        .rows()
        .iter()
        .any(|reason| { reason["detail"]["finding"]["kind"] == "orphan_short_use" }));
}

pub(super) fn edit_check_enforces_catalog_and_ledger_evidence() {
    let case = Case::fixture(Scenario::Clean, false);
    let ledger = read(case.ledger(1));
    let map = TRACK_MAP;
    let probe = |doc: &Value, code| case.check(doc, code);
    let checked = probe(&ledger, 0);
    assert_eq!(
        finding(&checked, "marker_inside_use")["detail"]["blocking"],
        false
    );
    let acting = ledger["segments"][2]["performance_lines"][0].text();
    assert_eq!(
        checked["performance_attributions"][acting]["segment_id"],
        "acting"
    );
    let error = |report: &Value, message| report["error"].text().contains(message);
    assert!(error(&case.check_with_map(&ledger, None, 4), "--map PATH"));
    let marker = ledger["boundaries"]
        .rows()
        .iter()
        .position(|point| point["origin"] == "marker")
        .unwrap();
    let mut forged = ledger.clone();
    for (field, value) in [
        ("frame", json!(SECOND_FRAME + 1)),
        ("origin", json!("reading_edge")),
    ] {
        forged["boundaries"][marker] = ledger["boundaries"][marker].clone();
        forged["boundaries"][marker][field] = value;
        assert!(error(&probe(&forged, 4), "authoritative --map"));
    }
    let mut supplied = read(case.root.path().join(map));
    supplied["boundaries"]
        .rows_mut()
        .iter_mut()
        .find(|point| point["id"] == forged["boundaries"][marker]["id"])
        .unwrap()["origin"] = json!("reading_edge");
    write(case.root.path().join("forged-map.json"), &supplied);
    case.check_with_map(&forged, Some("forged-map.json"), 4);
    let mut draft = ledger.clone();
    draft.segment(
        1,
        json!({"kind":"unreviewed","reason":null,"heard":null,"content":null}),
    );
    finding(&probe(&draft, 2), "unreviewed");
    let mut unassigned = ledger.clone();
    unassigned
        .segment(0, json!({"lines": []}))
        .segment(2, json!({"performance_lines": []}))
        .segment(3, json!({"heard": null}));
    let result = case.check_unproven(&unassigned, 2);
    for kind in [
        "missing_dialogue_line",
        "unassigned_performance_line",
        "missing_heard",
    ] {
        finding(&result, kind);
    }
    let mut dropped_anchor = ledger.clone();
    let id = dropped_anchor.mint(198_000);
    dropped_anchor["se_anchors"][0]["boundary_id"] = id;
    let conflict = finding(&probe(&dropped_anchor, 2), "se_anchor_inside_drop");
    assert_eq!(
        conflict["detail"]["finding"]["nearest_retained_boundary"],
        ledger["segments"][2]["end"]
    );
    let mut reversed = ledger.clone();
    reversed["se_anchors"][2]["boundary_id"] = ledger["segments"][4]["start"].clone();
    assert!(error(&probe(&reversed, 4), "以前"));
    reversed["se_anchors"][2]["role"] = json!("start");
    assert!(error(&probe(&reversed, 4), "requires role Stop"));
    let mut missing = ledger.clone();
    let mut anchor = missing["se_anchors"].rows_mut().pop().unwrap();
    assert!(error(&probe(&missing, 4), "has no selected source point"));
    anchor["se_key"] = json!("se:5:tick%20音");
    missing["se_anchors"].rows_mut().push(anchor);
    assert!(error(&probe(&missing, 4), "unknown SE cue"));
    write(case.ledger(1), &ledger);
    let result = case.cli(
        "build",
        &[
            "--track",
            "Tr1",
            "--edit",
            "edit-1.json",
            "--map",
            map,
            "--drop-heard",
            "facts-1.json",
        ],
        4,
    );
    assert!(error(&result["tracks"][0], "全トラック"));
}

pub(super) fn edit_check_rejects_ungrounded_lines_mints_and_heard_and_reports_omissions() {
    let case = Case::fixture(Scenario::Clean, true);
    let ledger = read(case.ledger(1));
    let map = read(case.root.path().join(TRACK_MAP));
    let check = |doc: &Value, code| case.check(doc, code);
    let mut misplaced = ledger.clone();
    misplaced
        .segment(2, json!({"lines": ledger["segments"][4]["lines"]}))
        .segment(4, json!({"lines": []}));
    finding(&check(&misplaced, 2), "dialogue_line_outside_use");

    let sha = ledger["source"]["sha256"].text();
    let mint = |frame| format!("mint:{sha}:{frame}");
    let mut all_minted = ledger.clone();
    all_minted["boundaries"] =
        json!([0, FRAMES].map(|frame| json!({"id":mint(frame),"frame":frame,"origin":"minted"})));
    all_minted["segments"] = json!([{
        "kind":"use", "id":"whole", "start":mint(0), "end":mint(FRAMES),
        "lines":map["dialogue_lines"], "performance_lines":map["performance_lines"],
    }]);
    all_minted["se_anchors"] = json!([]);
    assert!(case.check_with_map(&all_minted, None, 4)["error"]
        .text()
        .contains("--map PATH"));
    let mut loud_mint = ledger.clone();
    let boundary = loud_mint.mint(43_200);
    loud_mint
        .segment(0, json!({"end":boundary}))
        .segment(1, json!({"start":boundary}));
    assert!(check(&loud_mint, 4)["error"].text().contains("20 ms 窓"));

    let mut forged = ledger.clone();
    forged["segments"][3]["heard"] = json!("fabricated-1");
    finding(&case.check_unproven(&forged, 2), "invalid_heard_reference");
    for handwritten in [json!("drop-004"), ledger["segments"][3]["heard"].clone()] {
        for (reason, content) in [
            ("retake", "noise"),
            ("staff", "staff"),
            ("cue", "silence"),
            ("noise", "noise"),
            ("wait", "breath"),
        ] {
            forged.segment(
                3,
                json!({"heard": handwritten, "reason": reason, "content": content}),
            );
            let refused = case.check_unproven(&forged, 2);
            assert_eq!(
                refused["reasons"]
                    .rows()
                    .iter()
                    .filter(|found| found["detail"]["finding"]["kind"] == "unverified_heard")
                    .filter(|found| found["detail"]["finding"]["segment_id"] == "retake")
                    .count(),
                1,
                "{handwritten} {reason}"
            );
        }
        for reason in ["retake", "staff", "cue"] {
            forged.segment(3, json!({"reason": reason, "content": null}));
            let refused = case.check_unproven(&forged, 2);
            finding(&refused, "missing_drop_content");
            finding(&refused, "unverified_heard");
        }
    }
    let mut spoofed_map = map.clone();
    spoofed_map["chapters"][0]["range"][1] = json!(FRAMES + 1);
    write(case.root.path().join("forged-clips.json"), &spoofed_map);
    assert!(
        case.check_with_map(&ledger, Some("forged-clips.json"), 4)["error"]
            .text()
            .contains("クリップ ID または原音範囲")
    );

    let mut dropped = ledger.clone();
    dropped
        .segment(
            1,
            json!({"performance_lines": map["performance_lines"], "note": "　 ", "heard": null}),
        )
        .segment(2, json!({"performance_lines": []}));
    let blocked = case.check_unproven(&dropped, 2);
    finding(&blocked, "missing_heard");
    finding(&blocked, "missing_performance_drop_note");
    dropped.segment(
        1,
        json!({"heard": ledger["segments"][1]["heard"], "note": "不採用の演技を確認"}),
    );
    finding(
        &case.check_heard(&dropped, 2),
        "non_lexical_line_adjacent_drop",
    );
    dropped["segments"][1]["reason"] = json!("retake");
    check(&dropped, 0);

    let mut omitted = ledger.clone();
    omitted["omitted_lines"] = json!([{"line_id":map["dialogue_lines"][1], "reason":"director_cut", "note":"演出で省略した"}]);
    finding(&check(&omitted, 2), "duplicate_dialogue_line");
    omitted["segments"][4]["lines"] = json!([]);
    assert_eq!(
        finding(&check(&omitted, 0), "omitted_lines")["detail"]["finding"]["lines"],
        omitted["omitted_lines"]
    );
    let saved = &omitted["omitted_lines"][0];
    let amend = |field: &str, value: &str| {
        let mut row = saved.clone();
        row[field] = json!(value);
        json!([row])
    };
    for (change, expected) in [
        (amend("note", " "), "missing_omitted_line_note"),
        (json!([saved, saved]), "duplicate_dialogue_line"),
        (amend("line_id", "unknown-line"), "unknown_dialogue_line"),
    ] {
        let mut candidate = omitted.clone();
        candidate["omitted_lines"] = change;
        finding(&check(&candidate, 2), expected);
    }
}

pub(super) fn heard_lines_verify_listening_and_check_clip_intersection() {
    let case = Case::fixture(Scenario::SpoofedRetake, true);
    let ledger = read(case.ledger(1));
    let map = read(case.root.path().join(TRACK_MAP));
    let line = ledger["segments"][4]["lines"][0].clone();
    let segment_id = ledger["segments"][4]["id"].clone();
    let chapter = map["chapters"][0]["id"].clone();

    finding(&case.check(&ledger, 2), "dialogue_line_outside_use");

    for bad_clip in ["drop-004", "fabricated-1"] {
        let mut bad = ledger.clone();
        bad["heard_lines"] = json!([{
            "line_id": line,
            "segment_id": segment_id,
            "heard": bad_clip,
            "note": "交差しないまたは未知のクリップ指定",
        }]);
        let checked = case.check(&bad, 2);
        finding(&checked, "invalid_heard_reference");
        finding(&checked, "dialogue_line_outside_use");
    }

    let mut verified = ledger;
    verified["heard_lines"] = json!([{
        "line_id": line,
        "segment_id": segment_id,
        "heard": chapter,
        "note": "実聴で採用区間内の発話を直接確認済み",
    }]);
    case.check(&verified, 0);
}
