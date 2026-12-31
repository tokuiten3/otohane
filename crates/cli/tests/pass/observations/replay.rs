use super::fixtures::{read_report, ObservationScenario, ReplayCase, ReplayFixture, PHRASE};
use crate::support::*;
use otohane_plan::snapshot::ContentHash;
use serde_json::json;
use std::fs;
use std::path::Path;

#[test]
fn public_replay_links_local_ctc_marker_protection_and_take_groups() {
    let mut case = ReplayCase::new(ObservationScenario::Dialogue);
    let root = case.temporary.path();
    let ReplayFixture {
        track,
        asr,
        local,
        replay,
    } = &case.data;
    let line = &track.script.lines[0].id;
    let analysis = root.join("analysis");
    let initial = case.analyze();
    let (document, evidence) = read_report(&initial);
    let other_line = &track.script.lines[1].id;
    assert!(array(&evidence["reads"]).iter().any(
        |read| read["dialogue_id"] == *other_line && read["alignment_observation_id"].is_null()
    ));
    assert!(evidence.get("unmeasured").is_none());
    let observations = array(&document["observations"]);
    assert!(observations
        .iter()
        .any(|item| item["kind"] == "ctc_emissions" && item["cache_key"] == replay.to_hex()));
    assert!(observations
        .iter()
        .any(|item| item["kind"] == "ctc_alignment" && item["state"] == "observed"));
    assert!(
        array(&document["candidate_groups"])
            .iter()
            .any(|item| item["kind"] == "take"),
        "{document}"
    );
    assert!(array(&document["independent_gap_evidence"])
        .iter()
        .any(|item| item["range"] == json!({"start":144000,"end":144960})));
    for relation in ["possible_slate", "uncorroborated", "corroborated_restart"] {
        row_by(array(&evidence["marker"]), "relation", relation);
    }
    assert!(
        array(&evidence["protected"])
            .iter()
            .any(|range| range[0].as_i64().unwrap() <= 191_040
                && range[1].as_i64().unwrap() > 192_000)
    );
    let restart = &evidence["restarts"][0];
    assert_fields(
        restart,
        json!({"first": [251520, 275520], "restart": [292800, 352320]}),
    );
    let map_dir = root.join("map");
    case.run(
        "map",
        &cli_args!["--track", "Tr1", "--analysis", analysis, "--out", map_dir],
        0,
    );
    let ledger = map_dir.join("edit.draft.json");
    let catalog = map_dir.join("map.json");
    let edit_args = cli_args!["--edit", ledger, "--map", catalog];
    case.run("check", &edit_args, 2);
    case.run("build", &edit_args, 2);
    assert!(!root.join("output/local_Tr1").exists());

    let dialogue_path = artifact_path(&initial, 1);
    let sealed = fs::read(dialogue_path).unwrap();
    fs::write(dialogue_path, b"{}").unwrap();
    let invalid = case.run("check", &edit_args, 4);
    assert_eq!(invalid["tracks"][0]["reasons"][0]["kind"], "invalid_input");
    assert!(
        invalid["tracks"][0]["error"]
            .as_str()
            .unwrap()
            .contains("dialogue-analysis.json"),
        "{invalid}"
    );
    fs::write(dialogue_path, sealed).unwrap();

    case.settings["tracks"]["Tr1"]["protected"] = json!([[191040, 192000], [280320, 281280]]);
    case.save();
    let (document, evidence) = read_report(&case.analyze());
    assert!(!array(&document["candidate_groups"])
        .iter()
        .any(|item| item["kind"] == "take"));
    assert!(evidence.get("unmeasured").is_none());
    let reads = array(&evidence["reads"]);
    assert!(reads
        .iter()
        .any(|read| read["dialogue_id"] == *line && read["retained"].is_null()));
    assert_eq!(evidence["restarts"], json!([]));
    let analyze_args = cli_args!["--out", analysis];
    case.settings["tracks"]["Tr1"]["protected"] = json!([]);
    case.settings["g2p_dictionary_sha256"] = json!(hash(b"another dictionary").to_hex());
    case.save();
    let different_dictionary = case.run("analyze", &analyze_args, 4);
    assert!(different_dictionary["tracks"][0]["error"]
        .as_str()
        .unwrap()
        .contains("辞書 SHA"));
    case.settings["g2p_dictionary_sha256"] = local["g2p_dictionary_sha256"].clone();
    case.save();

    let mut consecutive: serde_json::Value = serde_json::from_slice(asr).unwrap();
    consecutive["segments"] = json!([
        {"text":PHRASE,"range":[24000,72000],"position_verified":true},
        {"text":"あのこと","range":[72000,72960],"position_verified":true},
    ]);
    let consecutive = serde_json::to_vec(&consecutive).unwrap();
    fs::write(root.join("asr.json"), &consecutive).unwrap();
    let mut consecutive_local = local.clone();
    consecutive_local["asr_sha256"] = json!(hash(&consecutive).to_hex());
    consecutive_local["line_romanizations"][other_line] = json!("anokoto");
    consecutive_local["segment_words"] = json!({});
    save_json(root.join("local.json"), &consecutive_local);
    let (consecutive_archive, consecutive_evidence) = read_report(&case.analyze());
    let (recovered, reads): (Vec<_>, Vec<_>) = array(&consecutive_evidence["reads"])
        .iter()
        .partition(|read| read.get("marker_recovery").is_some());
    assert_eq!(recovered.len(), 1, "{recovered:?}");
    assert_eq!(recovered[0]["dialogue_id"], *line);
    assert_eq!(recovered[0]["asr_indices"], json!([]));
    assert_eq!(recovered[0]["marker_recovery"]["kind"], "entire_reading");
    let onset = recovered[0]["lexical"][0].as_i64().unwrap();
    assert!((191_040..240_960).contains(&onset), "{recovered:?}");
    assert_eq!(reads.len(), 2);
    assert_eq!(reads[0]["dialogue_id"], *line);
    assert_eq!(reads[1]["dialogue_id"], *other_line);
    assert_eq!(reads[0]["coarse"][1], reads[1]["coarse"][0]);
    assert!(array(&consecutive_archive["candidate_groups"])
        .iter()
        .filter(|item| item["kind"] == "take")
        .all(|item| item["dialogue_id"] == *line));
    println!(
        "two single dialogue readings joined without silence: {:?} and {:?}, take-boundary holds 0",
        reads[0]["coarse"], reads[1]["coarse"]
    );
    fs::write(root.join("asr.json"), asr).unwrap();

    let mut missing_reading = local.clone();
    missing_reading["line_romanizations"] = json!({});
    save_json(root.join("local.json"), &missing_reading);
    let (no_reading, evidence) = read_report(&case.analyze());
    assert!(array(&no_reading["candidate_groups"])
        .iter()
        .any(|item| item["kind"] == "take" && item["dialogue_id"] == *line));
    assert!(evidence.get("unmeasured").is_none());
    assert!(array(&evidence["reads"])
        .iter()
        .filter(|read| read["dialogue_id"] == *line)
        .all(|read| read["retained"].is_null()));
    for (unverified_index, occurrence_count) in [(1, 2), (2, 3)] {
        let mut recorded_asr: serde_json::Value = serde_json::from_slice(asr).unwrap();
        recorded_asr["segments"][unverified_index]["position_verified"] = json!(false);
        let mut matching_local = local.clone();
        if unverified_index == 2 {
            recorded_asr["segments"][2]["text"] = json!(PHRASE);
            matching_local["segment_words"] = json!({});
        }
        let recorded_asr = serde_json::to_vec(&recorded_asr).unwrap();
        matching_local["asr_sha256"] = json!(hash(&recorded_asr).to_hex());
        fs::write(root.join("asr.json"), recorded_asr).unwrap();
        save_json(root.join("local.json"), &matching_local);
        let (with_unverified, evidence) = read_report(&case.analyze());
        assert!(evidence.get("unmeasured").is_none());
        let takes = array(&evidence["reads"])
            .iter()
            .filter(|read| read["dialogue_id"] == *line)
            .collect::<Vec<_>>();
        assert_eq!(takes.len(), occurrence_count);
        let bounded = takes
            .iter()
            .filter(|read| !read["retained"].is_null())
            .count();
        assert_eq!(
            array(&with_unverified["candidate_groups"])
                .iter()
                .any(|item| item["kind"] == "take"),
            bounded >= 2,
            "{evidence}"
        );
        println!("{occurrence_count} reads including one unverified position: {bounded} bounded");
    }
    assert_eq!(fs::read_dir(root.join("home")).unwrap().count(), 0);
    println!("public archived CTC emits a complete-take question and independent measured sound 144000..144960; Marker distinguishes slate, wrong tap, and restart; CAL-09 splits at 275520 and 292800 and is vetoed by protection; reads without usable boundaries stay outside the take choices");
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn retained_ctc_kana_cue_reaches_probe_and_build() {
    use std::ffi::OsStr;
    let case = ReplayCase::new(ObservationScenario::Cue);
    let root = case.root();
    let track = &case.data.track;
    let snapshot = &track.snapshot;
    let analysis = root.join("analysis");
    let initial = case.analyze();
    let args = [
        "--track",
        "Tr1",
        "--from",
        "source",
        "--analysis",
        analysis.to_str().unwrap(),
        "--range",
        "0:960",
    ];
    let probe = case.run("probe", &args.map(OsStr::new), 0);
    let frames = &probe["cue_anchors"]["b0001:cue:q"]["source_frames"];
    assert_eq!(frames.as_array().unwrap().len(), 2, "{probe}");
    let path = Path::new(initial["tracks"][0]["artifacts"][0].as_str().unwrap());
    let archive = otohane_io::analysis::decode(fs::read(path).unwrap(), snapshot).unwrap();
    let clock = snapshot.bundle().clock();
    let ledger = crate::support::voice_edit(
        &archive,
        &[(96000, FRAMES, otohane_plan::edit_v3::DropReasonV3::Wait)],
        &[],
    );
    let mut ledger: serde_json::Value =
        serde_json::from_str(&otohane_io::edit_v3::encode_edit_v3(ledger.ledger()).unwrap())
            .unwrap();
    ledger["segments"][0]["lines"] = json!(["b0001"]);
    let ready = otohane_plan::edit_v3::ReadyEditLedgerV3::try_from(
        otohane_io::edit_v3::decode_edit_v3(&ledger.to_string()).unwrap(),
    )
    .unwrap();
    let outcome = otohane_cli::pass::finish_edit(
        track,
        path.parent().unwrap().parent().unwrap(),
        ContentHash::parse_hex(
            path.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap(),
        )
        .unwrap(),
        &ready,
        voice_pass_options(root, &binary(), &root.join("output"), clock),
        vec![],
    )
    .unwrap();
    let build = outcome.artifact.unwrap().join("build-report.json");
    let report: serde_json::Value = serde_json::from_slice(&fs::read(&build).unwrap()).unwrap();
    assert_eq!(
        report["se_projection"]["placement_sources"]["se:se0001:0"]["program"][0],
        frames[0]
    );
    let checks = report["checks"].to_string();
    assert!(
        checks.contains("se_stream_conflict.se0002.se0004"),
        "{checks}"
    );
    assert!(
        !checks.contains("se_stream_conflict.se0002.se0003")
            && !checks.contains("se_stream_conflict.se0003.se0004")
    );
    let mut args = args.to_vec();
    args.extend(["--build-report", build.to_str().unwrap()]);
    let bound = case.run(
        "probe",
        &args.into_iter().map(OsStr::new).collect::<Vec<_>>(),
        0,
    );
    assert_eq!(
        bound["cue_anchors"]["b0001:cue:q"],
        json!({"status":"resolved","source_frame":frames[0],"segment":"s-0"})
    );
}
