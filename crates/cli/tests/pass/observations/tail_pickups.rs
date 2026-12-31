use super::fixtures::{
    emitted_frames, voice_clips, ObservationScenario, ReplayCase, ReplayFixture,
};
use crate::support::*;
use otohane_plan::edit_v3::DropReasonV3;
use otohane_plan::interval::SourceRange;
use otohane_plan::snapshot::ContentHash;
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};

#[path = "../../../../plan/tests/support/edit.rs"]
mod edit_fixture;

#[test]
fn public_replay_places_selected_tail_pickups_at_body_positions() {
    let case = ReplayCase::new(ObservationScenario::TailPickups);
    let report = case.analyze();
    let discovery = tail_pickup_path(&artifact_path(&report));
    fs::remove_file(&discovery).unwrap();
    assert_eq!(report, case.analyze());
    assert!(discovery.is_file());
    assert_tail_pickups(&case, &report);
}

fn tail_pickup_path(archive: &Path) -> PathBuf {
    let analysis = archive.parent().unwrap();
    analysis
        .parent()
        .unwrap()
        .join("tail-pickups")
        .join(Path::new(analysis.file_name().unwrap()).with_extension("json"))
}

fn assert_tail_pickups(case: &ReplayCase, report: &serde_json::Value) {
    use otohane_plan::discovery::DiscoveryGroupKindInput;
    let root = case.root();
    let ReplayFixture {
        track, asr, local, ..
    } = &case.data;
    let snapshot = &track.snapshot;
    let analysis_path = artifact_path(report);
    let document = read_json(&analysis_path);
    let pickup_path = tail_pickup_path(&analysis_path);
    assert!(array(&report["tracks"][0]["artifacts"]).contains(&json!(pickup_path)));
    let discovered = read_json(pickup_path);
    assert_eq!(
        discovered,
        json!({
            "schema": "otohane.tail-pickups.v1",
            "analysis_id": analysis_path.parent().unwrap().file_name().unwrap().to_str().unwrap(),
            "asr_observation_id": document["observations"][0]["observation_id"],
            "body_end_source_frame": 288000,
            "matches": [
                {
                    "dialogue_id": track.script.lines[1].id, "script_line_number": 2,
                    "asr_index": 5, "source_frames": [324000, 336000],
                    "text_distance": 0.0, "consecutive_dialogue_lines": 2,
                },
                {
                    "dialogue_id": track.script.lines[2].id, "script_line_number": 3,
                    "asr_index": 6, "source_frames": [348000, 372000],
                    "text_distance": 0.0, "consecutive_dialogue_lines": 2,
                },
            ],
        })
    );
    let dialogue_rows = array(&document["dialogue"]);
    assert_eq!(dialogue_rows.len(), 4, "{document}");
    for (row, line) in dialogue_rows.iter().zip(&track.script.lines) {
        assert_eq!(row["dialogue_id"], json!(line.id), "{row}");
    }
    assert_eq!(
        array(&document["candidate_groups"])
            .iter()
            .filter(|item| item["kind"] == "move_before")
            .count(),
        2,
        "{}",
        document["candidate_groups"]
    );
    let archive =
        otohane_io::analysis::decode(fs::read(&analysis_path).unwrap(), snapshot).unwrap();
    let input = &archive.input;
    let candidates: std::collections::BTreeMap<_, _> = input
        .candidates
        .iter()
        .map(|candidate| (&candidate.id, (candidate.start, candidate.end)))
        .collect();
    let mut moves = Vec::new();
    let mut takes = Vec::new();
    for group in &input.candidate_groups {
        match &group.kind {
            DiscoveryGroupKindInput::Take {
                dialogue_id,
                candidate_ids,
            } => {
                let [a, b] = candidate_ids.as_slice() else {
                    panic!("ambiguous take {group:?}")
                };
                let (body, pickup) = if candidates[a].0 < 288_000 {
                    (a, b)
                } else {
                    (b, a)
                };
                let (early, late) = (candidates[body], candidates[pickup]);
                assert!(early.0 < 288_000 && early.1 <= late.0 && late.0 >= 288_000);
                assert!(
                    late.0 >= 312_000 || late.1 <= 300_000,
                    "unmatched retake cue"
                );
                let order = track
                    .script
                    .lines
                    .iter()
                    .position(|line| &line.id == dialogue_id)
                    .unwrap();
                takes.push((order, pickup, body));
            }
            DiscoveryGroupKindInput::MoveBefore {
                candidate_ids,
                before_candidate_ids,
            } => {
                let ([pickup], [body]) =
                    (candidate_ids.as_slice(), before_candidate_ids.as_slice())
                else {
                    panic!("ambiguous move {group:?}");
                };
                assert!(!group.id.is_empty());
                moves.push((pickup, body));
            }
            _ => {}
        }
    }
    takes.sort_by_key(|&(order, ..)| order);
    assert_eq!(takes.len(), 2);
    let choices: Vec<_> = takes
        .into_iter()
        .map(|(_, pickup, body)| {
            let index = moves
                .iter()
                .position(|pair| *pair == (pickup, body))
                .expect("missing move for take");
            moves.swap_remove(index);
            (candidates[pickup], candidates[body])
        })
        .collect();
    assert!(moves.is_empty());
    let clock = input.binding.clock();
    let decide = |replace: [bool; 2]| {
        let mut frames = std::collections::BTreeSet::from([0, input.binding.frame_count()]);
        let mut drops = Vec::new();
        let mut moves = Vec::new();
        for (index, &(pickup, body)) in choices.iter().enumerate() {
            let rejected = if replace[index] {
                frames.extend([pickup.0, pickup.1]);
                moves.push((pickup, body.0));
                body
            } else {
                pickup
            };
            frames.extend([rejected.0, rejected.1]);
            drops.push(rejected);
        }
        let frames: Vec<_> = frames.into_iter().collect();
        let mut parts: Vec<_> = frames
            .windows(2)
            .map(|frame| {
                let range = (frame[0], frame[1]);
                let reason = drops.contains(&range).then_some(DropReasonV3::Retake);
                (range.0, range.1, reason, None)
            })
            .collect();
        let mut retained: Vec<_> = parts.iter_mut().filter(|part| part.2.is_none()).collect();
        retained.sort_by_key(|part| {
            moves
                .iter()
                .find(|(range, _)| *range == (part.0, part.1))
                .map_or((part.0, true), |(_, before)| (*before, false))
        });
        for (order, part) in retained.into_iter().enumerate() {
            part.3 = Some(order.try_into().unwrap());
        }
        edit_fixture::edit(snapshot, &parts)
    };
    let source = |start: i64, end: i64| SourceRange::from_values(clock, start, end).unwrap();
    let program_at = |clips: &[(SourceRange, i64)], range: (i64, i64)| -> i64 {
        clips
            .iter()
            .filter(|(clip, _)| clip.intersects(source(range.0, range.1)).unwrap())
            .map(|(_, program)| *program)
            .min()
            .unwrap_or_else(|| panic!("no voice clip covers {range:?}"))
    };

    for replace in [[true, true], [false, true]] {
        let clips = voice_clips(snapshot, &decide(replace));
        for (&(pickup, body), adopt_pickup) in choices.iter().zip(replace) {
            for ((start, end), retained) in [(pickup, adopt_pickup), (body, !adopt_pickup)] {
                assert_eq!(
                    emitted_frames(&clips, source(start, end)),
                    if retained { end - start } else { 0 }
                );
            }
        }
        if replace[0] {
            for (start, end) in [(24_000, 72_000), (240_000, 288_000), (300_000, 312_000)] {
                assert_eq!(emitted_frames(&clips, source(start, end)), end - start);
            }
            let positions = [
                (24_000, 72_000),
                choices[0].0,
                choices[1].0,
                (240_000, 288_000),
            ]
            .map(|range| program_at(&clips, range));
            assert!(
                positions.windows(2).all(|pair| pair[0] < pair[1]),
                "pickup order: {positions:?}"
            );
        }
    }
    let mut recorded_asr: serde_json::Value = serde_json::from_slice(asr).unwrap();
    recorded_asr["segments"][3]["text"] = json!("これでおしまいにしますよ");
    recorded_asr["segments"][5]["position_verified"] = json!(false);
    recorded_asr["segments"][5]["range"][1] = json!(348_000);
    let recorded_asr = serde_json::to_vec(&recorded_asr).unwrap();
    let mut local = local.clone();
    local["asr_sha256"] = json!(ContentHash::of(&recorded_asr).to_hex());
    fs::write(root.join("asr.json"), recorded_asr).unwrap();
    write_json(root.join("local.json"), &local);
    let report = case.analyze();
    let analysis_path = artifact_path(&report);
    let document = read_json(&analysis_path);
    let discovered = read_json(tail_pickup_path(&analysis_path));
    assert_eq!(array(&discovered["matches"]).len(), 1);
    assert_fields(
        &discovered["matches"][0],
        json!({"asr_index": 6, "consecutive_dialogue_lines": 1}),
    );
    assert!(
        array(&document["candidates"]).iter().any(|candidate| {
            candidate["candidate_id"]
                .as_str()
                .is_some_and(|id| id.starts_with("gap-unverified-sound-"))
                && candidate["start"].as_i64().unwrap() < 336_000
                && candidate["end"].as_i64().unwrap() > 324_000
        }),
        "unverified sound must stay a separate gap candidate"
    );
    assert_eq!(
        array(&document["candidate_groups"])
            .iter()
            .filter(|item| item["kind"] == "move_before")
            .count(),
        1,
        "{}",
        document["candidate_groups"]
    );
    assert_eq!(fs::read_dir(root.join("home")).unwrap().count(), 0);
}
