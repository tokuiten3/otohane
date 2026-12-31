use super::fixtures::{
    archive_selected_se, mint_source_edge, se_fixture, se_fixture_inner, selected_edit,
    write_se_recording, SE_ANCHORS,
};
use crate::support::{
    analyze_and_map, binary, os_args, read_json, recorded_cli, recorded_segments, replace_text,
    verified_speech, write_json, JsonFields, FRAMES,
};
use otohane_cli::workflow::OutcomeReason;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

#[test]
fn generated_se_boundaries_preserve_voice_and_performance_geometry() {
    let fixture = se_fixture(false);
    let archive = fixture.archived_analysis();
    let edges = &archive.input.candidate_edges;
    for expected in [48_000, 144_000, 149_280, 150_240] {
        assert!(
            edges.contains(&expected),
            "missing boundary {expected}: {edges:?}"
        );
    }
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn selected_se_anchors_reach_both_outputs_and_review_check() {
    use otohane_io::script::LineKind;

    let binary = binary();
    let fixture = se_fixture_inner(false, Some((3, 9.0)), false);
    let asr = verified_speech(
        &fixture.track,
        &[
            ("はじめのことばです", 0, 6_000),
            ("おわりのしらせです", 336_000, FRAMES),
        ],
    );
    let (analysis_id, archive, ids) = archive_selected_se(&fixture, &asr);
    let ordinary: Vec<_> = fixture
        .track
        .script
        .lines
        .iter()
        .filter(|line| matches!(line.kind, LineKind::Dialogue(_)))
        .collect();
    assert_eq!(
        archive.dialogue_positions[&ordinary[0].id][0].end().value(),
        6_000
    );
    assert!(!archive.dialogue_positions.contains_key(&ordinary[1].id));
    assert_eq!(
        archive.dialogue_positions[&ordinary[2].id][0]
            .start()
            .value(),
        336_000
    );
    let ready = selected_edit(&fixture.track, &archive, true, &SE_ANCHORS);
    let build = || fixture.pass(&binary).analysis(analysis_id).build(&ready);
    let asset = fixture.root.path().join("effect.wav");
    let parked = fixture.root.path().join("effect-held.wav");
    fs::rename(&asset, &parked).unwrap();
    let missing = build().unwrap_err();
    assert_eq!(missing.status().exit_code(), 4, "{missing}");
    assert!(!fixture.output.exists());
    fs::rename(parked, asset).unwrap();
    let built = build().unwrap();
    println!("required SE disappeared after analysis: {missing}; exit 4, no build; restored input renders");
    let build_id = built.build_id.unwrap();
    let path = built.artifact.unwrap();
    let read = |name| read_json(path.join(name));
    let placements = read("se-placements.json");
    let loop_id = format!("se:{}:0", ids[&2]);
    let accent_id = format!("se:{}:0", ids[&3]);
    assert_eq!(placements["placements"].rows().len(), 2);
    assert_eq!(placements["stops"][0]["cue_id"], ids[&5]);
    assert_eq!(placements["stops"][0]["linked_start"], ids[&2]);
    placements["stops"][0].assert_fields(json!({
        "program_stop_frame": 42_000, "placements": [loop_id],
    }));
    let report = read("build-report.json");
    assert_eq!(
        report["se_projection"]["placement_sources"][&loop_id]["program"],
        json!([10_000, 42_000])
    );
    assert_eq!(
        report["se_projection"]["placement_sources"][&accent_id]["program"],
        json!([12_000, 31_200])
    );
    let common = report["gain"]["common_gain_db"].number();
    for (id, expected) in [(&loop_id, common - 25.0), (&accent_id, common - 30.0 + 9.0)] {
        let actual = report["se_projection"]["placement_sources"][id]["net_gain_db"].number();
        assert!(
            (actual - expected).abs() < 1e-9,
            "{id}: {actual} != {expected}"
        );
    }
    let diagnostics = &report["input_diagnostics"];
    diagnostics[0].assert_fields(json!({
        "code": "se_word_gain_default", "label": "accent",
    }));
    assert_eq!(read("context.json")["input_diagnostics"], *diagnostics);
    let checks = &report["checks"];
    assert!(checks.get(format!("se.plan.spacing.{}", ids[&2])).is_none());
    assert!(checks.get(format!("se.plan.spacing.{}", ids[&3])).is_none());
    for id in [&loop_id, &accent_id] {
        let result = &checks[&format!("se.placement.level.{id}")];
        assert_eq!(result["state"], "measured");
        assert!(result["value"]["isolated"]["wav_sha256"].is_string());
    }
    assert_ne!(
        report["output_wav_sha256"]["mix"],
        report["output_wav_sha256"]["voice"]
    );
    let overlap_id = format!("se_stream_conflict.{}.{}", ids[&3], ids[&2]);
    let review = &checks[&overlap_id]["findings"][0];
    assert_eq!(
        checks[&overlap_id]["value"]["basis"],
        json!({
            "kind": "stream_conflict",
            "resources": ["object=bell"],
        })
    );
    assert_eq!(review["severity"], "review");
    assert!(built
        .reasons
        .contains(&OutcomeReason::Review(overlap_id.clone())));
    let mut accepted = read("edit.json");
    accepted["accepted_findings"] = json!([{
        "reason": "重ねたSEが意図した結果",
        "finding_id": review["id"], "fingerprint": review["fingerprint"],
    }]);
    let active = fixture.root.path().join("accept-se.json");
    write_json(&active, &accepted);
    let result = fixture
        .pass(&binary)
        .analysis(analysis_id)
        .check(&active, build_id, true)
        .unwrap();
    assert_eq!(result.build_id, Some(build_id), "{:?}", result.reasons);
    assert!(!result.reasons.contains(&OutcomeReason::Review(overlap_id)));
    assert!(!result.reasons.contains(&OutcomeReason::RequiredUnmeasured(
        "voice.cutcheck.script-match".into()
    )));
    assert_eq!(
        fs::read_dir(path.join("soundcraft/se-stems"))
            .unwrap()
            .count(),
        4
    );
    let mut reversed = SE_ANCHORS;
    reversed[2].1 = 9_000;
    let reversed_edit = selected_edit(&fixture.track, &archive, true, &reversed);
    let invalid = fixture
        .pass(&binary)
        .analysis(analysis_id)
        .build(&reversed_edit)
        .unwrap_err();
    assert_eq!(invalid.status().exit_code(), 4);
    assert!(invalid
        .to_string()
        .contains("継続SE「loop」の停止（行 5）が開始（行 2）以前"));
    println!("SE build put the loop at 10000..42000 and the accent at 12000..31200; real isolated PCM was checked again, and the accepted overlap cleared with mandatory voice evidence still pending");
}

#[test]
fn cli_check_rejects_reversed_continuous_se_and_identifies_deleted_se_point() {
    use otohane_io::script::LineKind;

    let fixture = se_fixture(false);
    let work = fixture.root.path();
    write_se_recording(
        work,
        recorded_segments(&[
            ("はじめのことばです", 0, 6_000, true),
            ("おわりのしらせです", 336_000, FRAMES, true),
        ]),
        &["effect", "accent"],
        Path::new("/usr/bin/true"),
        &[[5_040, 6_960], [47_520, 48_960], [335_040, 336_480]],
    );
    let line_ids: BTreeMap<_, _> = fixture
        .track
        .script
        .lines
        .iter()
        .filter(|line| matches!(line.kind, LineKind::Se { .. }))
        .map(|line| (line.line_number, line.id.clone()))
        .collect();
    let home = work.join("cli-home");
    fs::create_dir_all(&home).unwrap();
    let cli = |verb: &str, args: &[&OsStr], expected| {
        let report = recorded_cli(&home, work, verb, args, expected);
        if verb != "map" && verb != "probe" {
            assert_eq!(report["exit_code"], expected);
        }
        report
    };

    let analysis_root = work.join("public-analysis");
    let map_dir = work.join("map");
    let map = analyze_and_map(&cli, &analysis_root, &map_dir);
    let catalog = map_dir.join("map.json");
    let path = work.join("edit.json");
    let args = os_args![
        "--analysis",
        analysis_root,
        "--edit",
        path,
        "--map",
        catalog
    ];
    let mut ledger = crate::support::keep_edit(&map_dir, &map);
    let [reversed_stop, start, point, valid_stop] = [96_000, 105_600, 115_200, 124_800]
        .map(|frame| mint_source_edge(&cli, &analysis_root, "Tr1", frame, &mut ledger));
    let stop_cue = &line_ids[&5];
    let start_cue = &line_ids[&2];
    ledger["segments"][0]["lines"] = json!([map["dialogue_lines"][0], map["dialogue_lines"][2]]);
    ledger["omitted_lines"] = json!([{
        "line_id": map["dialogue_lines"][1], "reason": "not_recorded", "note":"原音に対応する台詞がない",
    }]);
    ledger["se_anchors"] = json!([
        {"se_key":start_cue,"boundary_id":start,"role":"start"},
        {"se_key":line_ids[&3],"boundary_id":point,"role":"point"},
        {"se_key":stop_cue,"boundary_id":reversed_stop,"role":"stop"},
    ]);
    let save = |edit: &Value| write_json(&path, edit);
    save(&ledger);
    let reversed_check = cli("check", &args, 4);
    let err = reversed_check["tracks"][0]["error"].text();
    assert!(
        err.contains("継続SE「loop」の停止（行 5）が開始（行 2）以前"),
        "{reversed_check}"
    );

    ledger["se_anchors"][2]["boundary_id"] = valid_stop;
    let mut alias = ledger.clone();
    alias["se_anchors"][0]["se_key"] = json!("se:1:loop");
    alias["se_anchors"][0]["pan"] = json!(-0.75);
    alias["se_anchors"][2]["pan"] = json!(0.75);
    save(&alias);
    let conflict = cli("check", &args, 4);
    assert!(
        conflict["tracks"][0]["error"]
            .as_str()
            .unwrap()
            .contains("conflicting start and stop pan"),
        "{conflict}"
    );
    alias["se_anchors"][2]["pan"] = json!(-0.75);
    save(&alias);
    cli("check", &args, 0);
    let mut deleted = ledger.clone();
    let left = reversed_stop;
    let right = point;
    deleted["segments"] = json!([
        {"id":"first", "kind":"use", "start":ledger["segments"][0]["start"], "end":left, "lines":[map["dialogue_lines"][0]]},
        {"id":"drop", "kind":"drop", "start":left, "end":right, "reason":"wait"},
        {"id":"last", "kind":"use", "start":right, "end":ledger["segments"][0]["end"], "lines":[map["dialogue_lines"][2]]},
    ]);
    save(&deleted);
    let deleted_check = cli("check", &args, 2);
    assert!(
        deleted_check["reasons"].rows().iter().any(|reason| {
            reason["detail"]["blocking"] == true
                && reason["detail"]["finding"]["se_key"] == *start_cue
        }),
        "{deleted_check}"
    );

    save(&ledger);
    cli("check", &args, 0);

    let accent_wav = work.join("accent.wav");
    let accent_backup = work.join("accent.wav.bak");
    fs::rename(&accent_wav, &accent_backup).unwrap();
    let missing_se_check = cli("check", &args, 4);
    let missing_err = missing_se_check["tracks"][0]["error"].text();
    assert!(!missing_err.is_empty(), "{missing_se_check}");

    fs::rename(&accent_backup, &accent_wav).unwrap();

    let labels = work.join("labels.yaml");
    replace_text(
        &labels,
        "gain_db: -25, after_voice_gap_s: 0.05",
        "gain_db: -20, after_voice_gap_s: 0.10",
    );
    let config = work.join("otohane.yaml");
    replace_text(&config, "output: output", "output: relocated");
    cli("check", &args, 0);

    replace_text(
        &labels,
        "after_voice_gap_s: 0.10, end_post_roll_s: 0.2}",
        "after_voice_gap_s: 0.10, end_post_roll_s: 0.2, allow_nonverbal_overlap: true}",
    );
    let stale_check = cli("check", &args, 4);
    let stale_err = stale_check["tracks"][0]["error"].text();
    assert!(
        stale_err.contains("catalog binding differs"),
        "{stale_check}"
    );
}
