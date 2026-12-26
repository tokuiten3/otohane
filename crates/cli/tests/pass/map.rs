use super::support::*;
use std::{collections::BTreeMap, f64::consts::TAU, fs, path::Path};

use otohane_io::{audio::AudioReader, edit_v3::decode_edit_v3, snapshot::hash_path};
use otohane_plan::edit_v3::{DropReasonV3, SegmentKindV3};
use serde_json::{json, Value};

use super::se::{se_fixture_with_labels, SE_LABELS};

fn seconds(seconds: i64) -> i64 {
    seconds * i64::from(RATE)
}

fn range(value: &Value) -> [i64; 2] {
    serde_json::from_value(value.clone()).unwrap()
}

#[test]
fn map_preserves_quiet_valley_inside_an_archived_se_observation_range() {
    let fixture = se_fixture_with_labels(
        false,
        None,
        false,
        |path, stepped, amplitude, head| {
            write_wav_with_carrier(path, stepped, amplitude, head, |frame| {
                if (15_360..18_240).contains(&frame) {
                    0.0
                } else {
                    (frame as f64 * TAU / 48.0).sin()
                }
            });
        },
        SE_LABELS,
        "[SE: accent]\n",
    );
    let work = fixture.root.path();
    let analysis_file = fixture.analysis_path();
    let archive = load_json(&analysis_file);
    assert!(array(&archive["candidate_ranges"]).contains(&json!([0, 48_000])));
    let map = cli_report(
        cli_command(),
        work,
        work,
        "map",
        &cli_args![
            "--track",
            "Tr1",
            "--analysis",
            analysis_file.parent().unwrap(),
            "--out",
            work.join("map")
        ],
        0,
    );
    let boundaries = array(&map["boundaries"]);
    let boundary_id = |frame, origin| {
        &boundaries
            .iter()
            .find(|boundary| boundary["frame"] == frame && boundary["origin"] == origin)
            .unwrap_or_else(|| panic!("missing {origin} boundary at {frame}: {boundaries:?}"))["id"]
    };
    boundary_id(0, "candidate_edge");
    boundary_id(48_000, "candidate_edge");
    let valley = boundary_id(16_800, "quiet_valley");
    for clips in ["short_clips", "chapters"] {
        assert!(
            array(&map[clips])
                .iter()
                .any(|clip| { array(&clip["boundary_ids"]).contains(valley) }),
            "{clips} did not include {valley}"
        );
    }
}

#[test]
fn map_connects_archived_observations_to_listening_wavs_and_a_full_draft() {
    const SINGLE: &str = "きょうはよくはれましたね";
    const MARKED: &str = "机のうえに紙を置きます";
    const RETAKEN: &str = "そろそろ窓を開けましょう";
    const LAST: &str = "最後までありがとうございました";
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    fs::write(
        work.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\n\
         audio: {edit: edit.wav, marker: marker.wav}\n\
         recording: {marker_detection: {threshold: 0.25, min_gap_frames: 1}}\n",
    )
    .unwrap();
    fs::write(
        work.join("script.txt"),
        format!("{SINGLE}\n{MARKED}\n{RETAKEN}\n[演技: 紙を動かす]\n{LAST}\n"),
    )
    .unwrap();
    let frames = seconds(131);
    let raw = work.join("edit.wav");
    let edit_sound = [(4, 6), (8, 10), (14, 16), (30, 32), (96, 98), (114, 116)];
    write_stereo_frames(&raw, frames, |frame| {
        let time = frame / i64::from(RATE);
        let frequency = if time == 60 {
            100.0
        } else if edit_sound
            .iter()
            .any(|&(start, stop)| (start..stop).contains(&time))
        {
            1000.0
        } else {
            return 0;
        };
        (3000.0 * (TAU * frequency * frame as f64 / f64::from(RATE)).sin()).round() as i16
    });
    let antiphase = seconds(60)..seconds(61);
    set_right_channel(&raw, |frame, left| {
        if antiphase.contains(&(frame as i64)) {
            -left
        } else {
            left / 2
        }
    });
    let marker = work.join("marker.wav");
    write_frames(&marker, 1, frames, |frame| {
        if (seconds(9)..seconds(9) + 20).contains(&frame) {
            24_000
        } else {
            0
        }
    });

    let segments = [
        (SINGLE, 4, 6, true),
        (MARKED, 8, 10, true),
        (RETAKEN, 14, 16, true),
        ("位置不明の発話", 76, 82, false),
        (RETAKEN, 96, 98, true),
        (LAST, 114, 116, true),
    ]
    .map(|(text, start, end, verified)| (text, seconds(start), seconds(end), verified));
    save_json(root.join("profile.json"), &json!({}));
    save_json(
        root.join("asr.json"),
        &recorded_asr_frames(file_sha(&raw), frames, recorded_segments(&segments)),
    );
    save_json(
        root.join("recording.json"),
        &profile_recording("test", json!({"Tr1":{"asr":"asr.json"}})),
    );
    let analysis = root.join("analysis");
    let producer = recording_env_command(root.join("recording.json"));
    cli_report(
        producer,
        root,
        &work,
        "analyze",
        &cli_args!["--track", "Tr1", "--out", analysis],
        0,
    );
    let project = analysis.join("synthetic_Tr1");
    let revision = project.join(load_json(project.join("latest.json")).as_str().unwrap());
    let receipt = load_json(revision.join("analysis-receipt.json"));
    let run = |analysis: &Path, out: &Path, code| {
        cli_report(
            cli_command(),
            root,
            &work,
            "map",
            &cli_args!["--track", "Tr1", "--analysis", analysis, "--out", out],
            code,
        )
    };
    let out = root.join("map");
    let map = run(&analysis, &out, 0);
    assert_eq!(map, load_json(out.join("map.json")));
    assert_fields(
        &map,
        json!({"schema": "otohane.map.v1", "valley_method": "local_v2", "work_id": "synthetic", "track_id": "Tr1"}),
    );
    assert_eq!(map["analysis_id"], receipt["analysis_id"]);
    assert_eq!(map["snapshot_sha256"], receipt["snapshot_sha256"]);
    assert_eq!(map["source"]["frame_count"], frames);
    assert_eq!(map["source"]["clock_id"], 7);
    assert_eq!(
        map["marker"]["sha256"],
        hash_path(&marker).unwrap().to_hex()
    );
    assert_eq!(map["marker_points"], json!([seconds(9)]));
    assert_eq!(array(&map["performance_lines"]).len(), 1);
    assert_eq!(array(&map["dialogue_lines"]).len(), 4);
    let coverage = load_json(revision.join("line-coverage.json"));
    let first_row = array(&coverage["rows"])
        .iter()
        .find(|row| row["line_id"] == map["dialogue_lines"][0])
        .unwrap();
    assert_fields(
        first_row,
        json!({"status": "covered", "reason": "matching_take"}),
    );
    let boundaries = array(&map["boundaries"]);
    let keys: Vec<_> = boundaries
        .iter()
        .map(|b| {
            (
                b["frame"].as_i64().unwrap(),
                b["origin"].as_str().unwrap(),
                b["id"].as_str().unwrap(),
            )
        })
        .collect();
    assert!(keys.windows(2).all(|pair| pair[0] < pair[1]));
    assert_eq!(keys.first().unwrap().0, 0);
    assert_eq!(keys.last().unwrap().0, frames);
    let bounds_by_id: BTreeMap<_, _> = keys.iter().map(|&(frame, _, id)| (id, frame)).collect();
    for origin in [
        "candidate_edge",
        "reading_edge",
        "quiet_valley",
        "marker",
        "source_edge",
    ] {
        assert!(
            keys.iter().any(|&(_, found, _)| found == origin),
            "{origin}"
        );
    }

    let open_clip = |clip: &Value, length: i64| {
        let reader = AudioReader::open(&out.join(clip["wav"].as_str().unwrap())).unwrap();
        let info = reader.info();
        assert_eq!(
            (info.sample_rate, info.channels, info.frames),
            (RATE, 2, length as u64)
        );
        assert_eq!(info.format & 0xffff, 3);
        reader
    };
    let assert_gain = |reader: &mut AudioReader, at: i64, right: i16, gain_db: f64| {
        reader.seek_frame(at as u64).unwrap();
        let mut pair = [0.0; 2];
        assert_eq!(reader.read_frames(&mut pair).unwrap(), 1);
        let gain = 10.0_f64.powf(gain_db / 20.0) / 32_768.0;
        for (sample, input) in pair.into_iter().zip([3000, right]) {
            assert!((sample - f64::from(input) * gain).abs() <= 1.0 / 8_388_608.0);
        }
    };
    let takes = array(&map["takes"]);
    let retake = takes
        .iter()
        .find(|t| t["dialogue_id"] == map["dialogue_lines"][2])
        .unwrap();
    let source_ranges = array(&retake["source_ranges"]);
    let clip_ranges = array(&retake["clip_ranges"]);
    let anchors = array(&retake["take_boundaries"]);
    assert_eq!(source_ranges.len(), 2);
    assert_eq!(clip_ranges.len(), 2);
    assert_eq!(anchors.len(), 2);
    let mut wav = open_clip(retake, retake["frames"].as_i64().unwrap());
    for ((source, clip), (anchors, at)) in source_ranges
        .iter()
        .zip(clip_ranges)
        .zip(anchors.iter().zip([14, 96]))
    {
        assert_eq!(
            bounds_by_id[anchors["start_boundary_id"].as_str().unwrap()],
            seconds(at)
        );
        assert_eq!(
            bounds_by_id[anchors["end_boundary_id"].as_str().unwrap()],
            seconds(at + 2)
        );
        let [start, end] = range(source);
        let [in_frame, out_frame] = range(clip);
        assert_eq!(end - start, out_frame - in_frame);
        let at = seconds(at) + 12;
        assert!((start..end).contains(&at));
        assert_gain(
            &mut wav,
            in_frame + at - start,
            1500,
            retake["gain_db"].as_f64().unwrap(),
        );
    }
    let padding = range(&clip_ranges[0])[1];
    assert_eq!(range(&clip_ranges[1])[0] - padding, seconds(1) / 4);
    wav.seek_frame(padding as u64).unwrap();
    let mut pair = [1.0; 2];
    wav.read_frames(&mut pair).unwrap();
    assert_eq!(pair, [0.0; 2]);

    let shorts = array(&map["short_clips"]);
    for short in shorts {
        let [start, end] = range(&short["range"]);
        assert!((seconds(6)..=seconds(10)).contains(&(end - start)));
        open_clip(short, end - start);
        assert!(short.get("low_band_ratio").is_some() && short["l_minus_r_db"].is_number());
        assert_eq!(
            short["boundary_ids"],
            json!(keys
                .iter()
                .filter(|&&(frame, ..)| (start..=end).contains(&frame))
                .map(|&(_, _, id)| id)
                .collect::<Vec<_>>())
        );
    }
    let short_at = |at, reason| {
        shorts
            .iter()
            .find(|clip| {
                let [start, end] = range(&clip["range"]);
                (start..end).contains(&seconds(at))
                    && array(&clip["reasons"]).iter().any(|value| value == reason)
            })
            .unwrap_or_else(|| panic!("missing short at {at} with reason {reason}: {shorts:?}"))
    };
    let staff = short_at(31, "non_asr_audible");
    assert!(staff["low_band_ratio"].as_f64().unwrap() < 0.01);
    assert!((staff["l_minus_r_db"].as_f64().unwrap() - 6.02).abs() < 0.02);
    let leak = short_at(60, "quiet_with_audible");
    assert!(leak["low_band_ratio"].as_f64().unwrap() > 0.99);
    short_at(79, "unverified");

    let chapters = array(&map["chapters"]);
    let mut last = 0;
    for chapter in chapters {
        let [start, end] = range(&chapter["range"]);
        assert_eq!(start, if last == 0 { 0 } else { last - seconds(8) });
        assert!((seconds(60)..=seconds(90)).contains(&(end - start)));
        let mut wav = open_clip(chapter, end - start);
        for boundary in array(&chapter["boundary_ids"]) {
            assert!((start..=end).contains(&bounds_by_id[boundary.as_str().unwrap()]));
        }
        let known = if start == 0 { 30 } else { 114 };
        assert_gain(
            &mut wav,
            seconds(known) + 12 - start,
            1500,
            chapter["gain_db"].as_f64().unwrap(),
        );
        last = end;
    }
    assert_eq!(last, frames);
    assert_eq!(chapters.len(), 2);

    let draft =
        decode_edit_v3(&fs::read_to_string(out.join(map["draft_edit"].as_str().unwrap())).unwrap())
            .unwrap();
    let mut cursor = 0;
    for (segment, range) in draft.resolved_segments() {
        assert_eq!(range.start().value(), cursor);
        assert_eq!(bounds_by_id[segment.start.as_str()], cursor);
        cursor = range.end().value();
        assert_eq!(bounds_by_id[segment.end.as_str()], cursor);
    }
    assert_eq!(cursor, frames);
    let at = |at| {
        draft
            .resolved_segments()
            .find(|(_, range)| (range.start().value()..range.end().value()).contains(&seconds(at)))
            .map(|(segment, _)| &segment.kind)
            .unwrap()
    };
    assert!(
        matches!(at(5), SegmentKindV3::Use { order: None, lines, .. }
        if lines[0].as_str() == map["dialogue_lines"][0])
    );
    assert!(matches!(
        at(7),
        SegmentKindV3::Drop {
            reason: DropReasonV3::Wait,
            heard: None,
            ..
        }
    ));
    for review in [9, 15, 31, 60, 79, 97] {
        assert!(
            matches!(at(review), SegmentKindV3::Unreviewed { .. }),
            "{review}: {:?}",
            at(review)
        );
    }
    let decisions = array(&map["decision_points"]);
    let unreviewed = draft
        .resolved_segments()
        .filter(|(segment, _)| matches!(segment.kind, SegmentKindV3::Unreviewed { .. }))
        .count();
    assert_eq!(decisions.len(), unreviewed);
    let decision_at = |at| {
        decisions
            .iter()
            .find(|point| {
                let [start, end] = range(&point["range"]);
                (start..end).contains(&seconds(at))
            })
            .unwrap()
    };
    let retaken = decision_at(97);
    assert_eq!(range(&retaken["range"]), [seconds(96), seconds(98)]);
    assert_eq!(retaken["asr_text"], json!([RETAKEN]));
    assert_eq!(retaken["matching_lines"], json!([map["dialogue_lines"][2]]));
    assert!(array(&retaken["candidate_lines"]).contains(&map["dialogue_lines"][2]));
    let unknown = decision_at(79);
    assert_eq!(unknown["asr_text"], json!(["位置不明の発話"]));
    assert!(unknown.get("matching_lines").is_none());
    for silent in decisions
        .iter()
        .filter(|point| point.get("asr_text").is_none() && point["audible"] != true)
    {
        assert!(silent.get("candidate_lines").is_none(), "{silent}");
    }

    let check = |edit: &Path| {
        recording_report(
            root,
            &work,
            "check",
            &cli_args![
                "--analysis",
                analysis,
                "--edit",
                edit,
                "--map",
                out.join("map.json")
            ],
            2,
        )
    };
    let checked = check(&out.join("edit.draft.json"));
    let questions = array(&checked["tracks"][0]["questions"]);
    assert_eq!(questions.len(), 1);
    assert_eq!(
        questions[0]["line_ids"],
        json!([
            map["dialogue_lines"][1],
            map["dialogue_lines"][2],
            map["dialogue_lines"][3]
        ])
    );
    let candidates = array(&questions[0]["candidates"]);
    assert!(candidates.contains(retaken));
    assert!(array(&questions[0]["choices"]).contains(&json!("保留")));
    let mut edited = load_json(out.join("edit.draft.json"));
    edited["omitted_lines"] = json!([{"line_id": map["dialogue_lines"][2], "reason": "director_cut", "note": "監督指示"}]);
    save_json(root.join("edited.json"), &edited);
    let checked = check(&root.join("edited.json"));
    let questions = array(&checked["tracks"][0]["questions"]);
    assert_eq!(questions.len(), 2);
    for (question, row) in questions.iter().zip([1, 3]) {
        assert_eq!(question["line_ids"], json!([map["dialogue_lines"][row]]));
        assert!(array(&question["candidates"])
            .iter()
            .all(|point| point["candidate_lines"] == question["line_ids"]));
    }

    let inside_analysis = revision.join("map");
    run(&revision, &inside_analysis, 4);
    assert!(!inside_analysis.exists());
    assert_eq!(run(&revision, &root.join("explicit"), 0), map);
}

#[test]
fn scriptless_map_and_check_offer_asr_and_untranscribed_activity_separately() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::write(
        root.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\ntracks: [Tr1]\nscript: script.txt\noutput: build\naudio: {edit: edit.wav}\n",
    )
    .unwrap();
    fs::write(root.join("script.txt"), "").unwrap();
    let raw = root.join("edit.wav");
    let frames = seconds(10);
    write_frames(&raw, 1, frames, |frame| {
        if [1, 4, 7].contains(&(frame / i64::from(RATE))) {
            if frame % 4 < 2 {
                4000
            } else {
                -4000
            }
        } else {
            0
        }
    });
    save_json(root.join("profile.json"), &json!({}));
    save_json(
        root.join("asr.json"),
        &recorded_verified(
            file_sha(&raw),
            frames,
            &[("聞こえることば", seconds(1), seconds(2))],
        ),
    );
    save_json(
        root.join("recording.json"),
        &profile_recording("test", json!({"Tr1":{"asr":"asr.json"}})),
    );
    let analysis = root.join("analysis");
    recording_report(root, root, "analyze", &cli_args!["--out", analysis], 0);
    let out = root.join("map");
    let map = cli_report(
        cli_command(),
        root,
        root,
        "map",
        &cli_args!["--track", "Tr1", "--analysis", analysis, "--out", out],
        0,
    );
    let check = |edit: &Path| {
        recording_report(
            root,
            root,
            "check",
            &cli_args![
                "--analysis",
                analysis,
                "--edit",
                edit,
                "--map",
                out.join("map.json")
            ],
            2,
        )
    };
    let checked = check(&out.join("edit.draft.json"));
    let questions = array(&checked["tracks"][0]["questions"]);
    assert_eq!(questions.len(), 3, "{questions:?}");
    for (question, start) in questions.iter().zip([1, 4, 7]) {
        let point = &question["candidates"][0];
        assert_eq!(range(&point["range"]), [seconds(start), seconds(start + 1)]);
        assert_eq!(point["asr_text"].is_array(), start == 1);
        assert!(array(&map["decision_points"]).contains(point));
        assert!(array(&point["short_clips"])
            .iter()
            .any(|id| array(&map["short_clips"]).iter().any(
                |clip| clip["id"] == *id && out.join(clip["wav"].as_str().unwrap()).is_file()
            )));
    }
    let mut edited = load_json(out.join("edit.draft.json"));
    let id = &questions[1]["candidates"][0]["segment_id"];
    let adopted = edited["segments"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|s| s["id"] == *id)
        .unwrap();
    adopted["kind"] = json!("use");
    adopted["lines"] = json!([]);
    adopted["performance_lines"] = json!([]);
    save_json(root.join("edited.json"), &edited);
    let checked = check(&root.join("edited.json"));
    assert_eq!(
        checked["tracks"][0]["questions"],
        json!([questions[0], questions[2]])
    );
}
