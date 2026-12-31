use otohane_io::{script::Script, work::Work};
use std::fs;

use super::fixtures::wav;
use super::support::links::link_fixture;

#[test]
fn unison_event_without_reference_uses_first_listed_voice() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.yaml");
    std::fs::write(
        &path,
        r#"schema: otohane.script.v1
variant: recording
cast: {z: {}, a: {}}
timeline:
  - kind: se_event
    id: b0005
    mode: standalone_gap
    se: {id: se0002, label: intro}
  - kind: unison
    id: b0001
    sync: per_line_speech_onset
    lines:
      - id: b0002
        voices:
          z: {id: b0003, text: 合図, cues: {q: {codepoint_offset: 1}}}
          a: {id: b0004, text: 声}
        se_events: [{id: se0001, label: bell, at: 'cue:q'}]
"#,
    )
    .unwrap();
    let mut script = Script::load(&path).unwrap();
    assert_eq!(script.events["se0001"].utterance(), Some("b0003"));
    assert_eq!(
        script.inline_cues().collect::<Vec<_>>(),
        [("b0003", "q", 1)]
    );
    let slots = script.voice_slots().unwrap();
    let id = |s: &str| otohane_plan::decisions::Id::parse(s.into()).unwrap();
    assert_eq!(slots["z"][&id("b0003")], 1);
    assert_eq!(slots["a"][&id("b0004")], 1);
    script.retain_voice("z").unwrap();
    assert_eq!(script.voice_slots().unwrap()["z"][&id("b0003")], 0);
    assert_eq!(script.speakers().unwrap(), ["z".into()].into());
    assert_eq!(script.events.len(), 1);
    assert!(matches!(
        script.events["se0001"].at,
        otohane_io::script::EventAt::Cue { offset: 1, .. }
    ));
}

#[test]
fn allow_solo_is_rejected_outside_parallel_group_and_unison() {
    let dir = tempfile::tempdir().unwrap();
    for (name, block) in [
        (
            "utterance.yaml",
            "  - id: b0001\n    kind: utterance\n    speaker: a\n    text: あ\n    allow_solo: true\n",
        ),
        (
            "se_event.yaml",
            "  - id: b0001\n    kind: se_event\n    mode: standalone_gap\n    gap_override_s: 0.45\n    se: {id: se0001, label: tap}\n    allow_solo: true\n",
        ),
    ] {
        let path = dir.path().join(name);
        std::fs::write(
            &path,
            format!("schema: otohane.script.v1\nvariant: recording\ncast: {{a: {{}}}}\ntimeline:\n{block}"),
        )
        .unwrap();
        let error = Script::load(&path).unwrap_err();
        assert!(
            error.to_string().contains("unexpected allow_solo"),
            "{name}: {error}"
        );
    }
}

#[test]
fn resolves_speaker_roles_without_suggesting_another_actors_recording() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let config = root.join("otohane.yaml");
    let yaml = "schema: otohane.work.v1
work_id: test
output: build
cast:
  B: {name: 'B'}
  A: {name: 'A'}
script: script.txt
audio: {edit: 'unused.wav', delivery: '{speaker}-{nn}-delivery.wav'}
tracks:
  - id: Tr1
    voices_template: {edit: '{speaker}-{track}.wav'}
    voices:
      A: {delivery: null}
      B: {edit: Marker-Tr1.wav}
";
    fs::write(&config, yaml).unwrap();
    for name in ["A-Tr1.wav", "Marker-Tr1.wav", "B-01-delivery.wav"] {
        wav(&root.join(name), 64);
    }
    fs::write(root.join("script.txt"), "test").unwrap();
    let work = Work::load(root).unwrap();
    let track = &work.tracks[0];
    assert!(track.voices["A"].delivery.is_none());
    assert!(track.voices["A"].edit.ends_with("A-Tr1.wav"));
    assert!(track.voices["B"]
        .delivery
        .as_ref()
        .unwrap()
        .ends_with("B-01-delivery.wav"));
    assert!(work.unused_marker_tracks(root, track).is_empty());
    fs::write(
        &config,
        yaml.replace(
            "  B: {name: 'B'}\n  A: {name: 'A'}",
            "  A: {name: 'A'}\n  B: {name: 'B'}",
        ),
    )
    .unwrap();
    assert_eq!(
        work.stage_hashes.analysis,
        Work::load(root).unwrap().stage_hashes.analysis
    );
}

#[test]
fn rejects_shared_recordings_across_resolved_speaker_roles() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["a.wav", "shared.wav"] {
        wav(&root.join(name), 64);
    }
    link_fixture(root.join("shared.wav"), root.join("alias.wav"), false);
    fs::write(root.join("script.txt"), "test").unwrap();
    for spec in [
        "tracks: [{id: Tr1, voices: {a: {edit: shared.wav}, b: {edit: shared.wav}}}]",
        "audio: {edit: '{speaker}.wav'}\ntracks: [{id: Tr1, voices: {a: {edit: shared.wav}, b: {edit: shared.wav}}}]",
        "tracks: [{id: Tr1, voices: {a: {edit: a.wav, delivery: alias.wav}, b: {edit: shared.wav}}}]",
    ] {
        fs::write(
            root.join("otohane.yaml"),
            format!("schema: otohane.work.v1\nwork_id: test\noutput: build\ncast: {{a: {{name: 'A'}}, b: {{name: 'B'}}}}\nscript: script.txt\n{spec}"),
        )
        .unwrap();
        let error = Work::load(root).err().unwrap().to_string();
        assert!(error.contains("same file"), "{error}");
    }
}

#[test]
fn parallel_controls_are_typed() {
    use serde_json::json;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("track.yaml");
    let mut doc = json!({
        "schema": "otohane.script.v1",
        "variant": "recording",
        "next_ids": {"block": 4, "se": 1},
        "cast": {"a": {}, "b": {}},
        "timeline": [{
            "kind": "parallel_group",
            "id": "b0001",
            "allow_solo": true,
            "max_overrun_ms": 2500,
            "lead": {"id": "b0002", "speaker": "a", "text": "あ"},
            "concurrent": [{"id": "b0003", "speaker": "b", "role": "peer", "anchor": "start", "offset_ms": -125.5, "text": "い"}]
        }]
    });
    fs::write(&path, doc.to_string()).unwrap();
    assert!(Script::load(&path).is_ok());
    for (key, value) in [
        ("allow_solo", json!(1)),
        ("max_overrun_ms", json!(-1)),
        ("offset_ms", json!("100")),
    ] {
        let mut bad = doc.clone();
        if key == "offset_ms" {
            bad["timeline"][0]["concurrent"][0][key] = value;
        } else {
            bad["timeline"][0][key] = value;
        }
        fs::write(&path, bad.to_string()).unwrap();
        assert!(Script::load(&path).is_err());
    }
    doc["timeline"][0]["allow_solo"] = json!(false);
    fs::write(&path, doc.to_string()).unwrap();
    assert!(Script::load(&path).is_ok());
}
