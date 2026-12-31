#![cfg(test)]

use otohane_io::{
    edit_v4::decode,
    script::Script,
    timeline_v3::{LaneInput, Timeline},
};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    snapshot::ContentHash,
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io};

const FRAMES: i64 = 1000;

fn edit(speaker: &str, segments: &[(&str, i64, i64, Option<&str>)]) -> Value {
    let sha = "ab".repeat(32);
    let mint = |frame: i64| format!("mint:{sha}:{frame}");
    let mut boundaries =
        vec![json!({"id": mint(segments[0].1), "frame": segments[0].1, "origin": "minted"})];
    boundaries.extend(
        segments
            .iter()
            .map(|&(_, _, end, _)| json!({"id": mint(end), "frame": end, "origin": "minted"})),
    );
    let segments: Vec<_> = segments
        .iter()
        .map(|&(id, start, end, line)| match line {
            Some(line) => json!({"id": id, "kind": "use", "start": mint(start), "end": mint(end), "lines": [line]}),
            None => json!({"id": id, "kind": "drop", "start": mint(start), "end": mint(end), "reason": "wait", "heard": id}),
        })
        .collect();
    json!({
        "schema": "otohane.edit.v3", "work_id": "work", "track_id": "Tr1", "speaker": speaker,
        "source": {"source_id": format!("work_Tr1:voice:{speaker}:edit"), "sha256": sha,
            "sample_rate": 48000, "frame_count": FRAMES, "clock_id": 1},
        "boundaries": boundaries, "segments": segments, "se_anchors": []
    })
}

fn plan(timeline: &Value, cues: &[(&str, &[i64])]) -> io::Result<Timeline> {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("script.yaml");
    let script = json!({"schema": "otohane.script.v1", "variant": "recording",
        "cast": {"a": {}, "b": {}}, "timeline": timeline});
    std::fs::write(&path, script.to_string())?;
    let script = Script::load(&path)?;
    let mut a = edit(
        "a",
        &[
            ("a0", 0, 200, Some("b0002")),
            ("a1", 200, 240, None),
            ("a2", 240, 440, Some("b0005")),
            ("a3", 440, 500, None),
            ("a4", 500, 700, Some("b0005")),
            ("a5", 700, FRAMES, None),
        ],
    );
    a["seam_crossfades"] =
        json!([{"left_segment": "a2", "right_segment": "a4", "before_ms": 0.5, "after_ms": 0.25}]);
    let b = edit(
        "b",
        &[
            ("b0", 0, 150, Some("b0003")),
            ("b1", 150, 400, Some("b0007")),
            ("b2", 400, FRAMES, None),
        ],
    );
    let end = a["segments"][4]["end"].clone();
    let voices = json!({
        "a": {"edit": a, "allocations": [
            {"segment": "a0", "utterance_id": "b0002", "src_start": 0, "src_end": 200},
            {"segment": "a2", "utterance_id": "b0005", "src_start": 240, "src_end": 440},
            {"segment": "a4", "utterance_id": "b0005", "src_start": 500, "src_end": 700}],
            "se_anchors": {"se0002": {"kind": "source", "voice": "a", "segment": "a4", "boundary": end, "edge": "end"}}},
        "b": {"edit": b, "allocations": [
            {"segment": "b0", "utterance_id": "b0003", "src_start": 0, "src_end": 150},
            {"segment": "b1", "utterance_id": "b0007", "src_start": 150, "src_end": 400}]}
    });
    let ledgers = decode(
        &serde_json::to_vec(
            &json!({"schema": "otohane.edit.v4", "track": "Tr1", "work_id": "work", "voices": voices}),
        )?,
        &script.voice_slots()?,
    )?;
    let hash = ContentHash::parse_hex(&"ab".repeat(32)).map_err(io::Error::other)?;
    let inputs = ledgers
        .iter()
        .map(|(speaker, ledger)| {
            let (quiet, speech) = if speaker == "a" {
                (
                    vec![[0, 20], [180, 260], [430, 510], [680, FRAMES]],
                    vec![
                        ("b0002", vec![[20, 180]]),
                        ("b0005", vec![[260, 430], [510, 680]]),
                    ],
                )
            } else {
                (
                    vec![[0, 10], [140, 170], [390, FRAMES]],
                    vec![("b0003", vec![[10, 140]]), ("b0007", vec![[170, 390]])],
                )
            };
            let clock = ledger.edit().binding().clock();
            let spans = |ranges: &[[i64; 2]]| {
                DisjointSpans::new(
                    clock,
                    ranges
                        .iter()
                        .map(|&[start, end]| SourceRange::from_values(clock, start, end).unwrap())
                        .collect(),
                )
                .unwrap()
            };
            let input = LaneInput {
                ir: None,
                edges: Some([spans(&[[0, FRAMES]]), spans(&quiet), spans(&[])]),
                quiet,
                analysis_id: hash,
                snapshot: hash,
                ledger,
                cue_candidates: cues
                    .iter()
                    .filter(|_| speaker == "a")
                    .map(|(key, points)| ((*key).to_owned(), points.to_vec()))
                    .collect(),
                speech: speech
                    .into_iter()
                    .map(|(id, r)| (id.to_owned(), r))
                    .collect(),
            };
            (speaker.clone(), input)
        })
        .collect::<BTreeMap<_, _>>();
    Timeline::plan(
        &script,
        &inputs,
        48000,
        &BTreeMap::new(),
        &Default::default(),
    )
}

fn blocks(anchor: &str) -> Value {
    json!([
        {"id": "b0001", "kind": "parallel_group",
            "lead": {"id": "b0002", "speaker": "a", "text": "あいう", "cues": {"q": {"codepoint_offset": 1}},
                "se_events": [{"id": "se0003", "label": "tick", "at": "cue:q"}]},
            "concurrent": [{"id": "b0003", "speaker": "b", "role": "peer", "anchor": anchor, "text": "え"}]},
        {"id": "b0004", "kind": "se_event", "mode": "standalone_gap", "gap_override_s": 0.01, "se": {"id": "se0001", "label": "bell"}},
        {"id": "b0005", "kind": "utterance", "speaker": "a", "text": "お"},
        {"id": "b0006", "kind": "se_event", "mode": "standalone_gap", "gap_override_s": 0.02, "se": {"id": "se0002", "label": "door"}},
        {"id": "b0007", "kind": "utterance", "speaker": "b", "text": "か"}
    ])
}

#[test]
fn plan_places_cues_crossfades_and_repeated_gaps_on_one_clock() {
    let timeline = plan(&blocks("cue:q"), &[("b0002:cue:q", &[100, 220])]).unwrap();
    assert_eq!(
        serde_json::to_string(&timeline).unwrap() + "\n",
        include_str!("fixtures/timeline-plan.json")
    );
}

#[test]
fn cues_resolve_only_to_one_program_frame() {
    let error =
        |anchor, cues: &[(&str, &[i64])]| plan(&blocks(anchor), cues).unwrap_err().to_string();
    for cues in [
        &[][..],
        &[("b0002:cue:q", &[100, 120][..])],
        &[("b0002:cue:q", &[220][..])],
    ] {
        assert_eq!(error("cue:q", cues), "unresolved parallel cue anchor");
        assert_eq!(error("start", cues), "unresolved SE anchor se0003");
    }
}
