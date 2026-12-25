use super::fixtures::se_catalog;
use crate::support::{binary, write_wav, Fixture, FRAMES};
use otohane_cli::pass;
use otohane_plan::edit_v3::ReadyEditLedgerV3;
use serde_json::json;
use std::fs;

pub(super) fn compiled_script_places_simultaneous_se_and_bakes_the_session_media() {
    use crate::support::write_frames;
    use otohane_io::snapshot::ProfileInput;
    use otohane_io::work::{PrepareOptions, Work};
    let fixture = Fixture::with_transcript(
        false,
        false,
        48_960,
        |path, step, amplitude, head| {
            write_wav(path, step, amplitude, head);
            let mut bytes = fs::read(path).unwrap();
            let start = bytes.windows(4).position(|v| v == b"data").unwrap() + 8;
            for frame in bytes[start..].as_chunks_mut::<4>().0.iter_mut().take(960) {
                frame[2..].fill(0);
            }
            fs::write(path, bytes).unwrap();
        },
        |work| {
            let config = work.join("otohane.yaml");
            let yaml = fs::read_to_string(&config)
                .unwrap()
                .replace("script.txt", "script.yaml");
            fs::write(config, format!("{yaml}se_labels: labels.yaml\n")).unwrap();
            fs::write(
                work.join("script.yaml"),
                r#"schema: voice.script.v1
variant: recording
cast: {a: {}}
timeline:
  - id: b0001
    kind: utterance
    speaker: a
    text: はじめのことばです
    binaural: {angle: 90, distance_m: 0.1, voice: whisper}
    cues: {q: {codepoint_offset: 1}}
    se_events:
      - {id: se0001, label: pulse, at: start, owner: a}
      - {id: se0002, label: sides, at: "cue:q", pan: 0}
  - {id: b0002, kind: utterance, speaker: a, text: おわりのしらせです, binaural: {angle: -90, distance_m: 0.1, voice: whisper}, se_events: [{id: se0003, label: pulse, at: start, owner: a}]}
"#,
            )
            .unwrap();
            fs::write(work.join("labels.yaml"),"pulse: {spatial_role: follow_actor, asset: effect, source_start_s: 0, source_end_s: 0.3, gain_db: -20, after_se_gap_s: 2}\nsides: {asset: accent, source_start_s: 0, source_end_s: 0.3, gain_db: -20, spatial_role: {fixed: 0.5}}\n").unwrap();
            fs::write(work.join("catalog.json"), "synthetic").unwrap();
            write_frames(&work.join("effect.wav"), 1, FRAMES, |f| {
                if (500..1500).contains(&f) {
                    4096
                } else {
                    0
                }
            });
            write_frames(&work.join("accent.wav"), 2, FRAMES, |_| 0);
            let side = work.join("accent.wav");
            let mut bytes = fs::read(&side).unwrap();
            let payload = bytes.windows(4).position(|w| w == b"data").unwrap() + 8;
            for (frame, channel) in (2500..3500)
                .map(|i| (i, 0))
                .chain((4500..5500).map(|i| (i, 1)))
            {
                let at = payload + 4 * frame + 2 * channel;
                bytes[at..at + 2].copy_from_slice(&4096i16.to_le_bytes());
            }
            fs::write(side, bytes).unwrap();
            let mut catalog = se_catalog(work);
            catalog[0].channels = 1;
            Work::load(work)
                .unwrap()
                .prepare_track(
                    "Tr1",
                    PrepareOptions {
                        clock_id: 7,
                        profile: ProfileInput {
                            id: "synthetic".into(),
                            version: "v1".into(),
                            path: work.join("profile.json"),
                        },
                        catalog_path: Some(work.join("catalog.json")),
                        catalog: &catalog,
                        sync_profile: None,
                    },
                )
                .unwrap()
        },
        ["はじめのことばです", "おわりのしらせです"],
        &[],
    );
    let mut ledger: serde_json::Value = serde_json::from_str(
        &otohane_io::edit_v3::encode_edit_v3(fixture.edit(true).ledger()).unwrap(),
    )
    .unwrap();
    ledger["segments"][0]["lines"] = json!(["b0001", "b0002"]);
    let ready = ReadyEditLedgerV3::try_from(
        otohane_io::edit_v3::decode_edit_v3(&ledger.to_string()).unwrap(),
    )
    .unwrap();
    let binary = binary();
    let error = pass::finish_edit(
        &fixture.track,
        &fixture.analysis,
        fixture.analysis_id,
        &ready,
        fixture.options(&binary),
        vec![],
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("unresolved cue se0002"),
        "{error}"
    );
    ledger["se_anchors"] = json!([{"se_key":"se0002","role":"point","pan":-0.75,"source_anchor":{"voice":ledger["source"]["source_id"],"segment":"s-0","boundary":"b-0","edge":"start"}}]);
    let ready = ReadyEditLedgerV3::try_from(
        otohane_io::edit_v3::decode_edit_v3(&ledger.to_string()).unwrap(),
    )
    .unwrap();
    let outcome = pass::finish_edit(
        &fixture.track,
        &fixture.analysis,
        fixture.analysis_id,
        &ready,
        fixture.options(&binary),
        vec![],
    )
    .unwrap();
    let path = outcome.artifact.expect("rendered concurrent SE");
    let report: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join("build-report.json")).unwrap()).unwrap();
    assert!(report["input_diagnostics"]
        .as_array()
        .unwrap()
        .iter()
        .any(|d| d["code"] == "se_pan_voice_mismatch" && d["cue_id"] == "se0001"));
    for key in ["se:se0001:0", "se:se0002:0"] {
        assert_eq!(
            report["se_projection"]["placement_sources"][key]["program"],
            json!([0, 14400])
        );
    }
    assert_eq!(
        report["se_projection"]["placement_sources"]["se:se0003:0"]["program"],
        json!([336000, 350400])
    );
    let timeline: serde_json::Value =
        serde_json::from_slice(&fs::read(path.join("timeline.json")).unwrap()).unwrap();
    assert_eq!(
        timeline["se"]
            .as_array()
            .unwrap()
            .iter()
            .map(|se| se["pan"].as_f64().unwrap())
            .collect::<Vec<_>>(),
        [0.75, -0.75, -0.75]
    );
    let mut audio = otohane_io::audio::AudioReader::open(&path.join("soundcraft/se.wav")).unwrap();
    for (frame, expected) in [
        (
            1000,
            ((1.75 * std::f64::consts::FRAC_PI_4).tan()).powf(3.0 / 3.0103),
        ),
        (3000, 0.0),
        (5000, 0.5),
    ] {
        audio.seek_frame(frame).unwrap();
        let mut sample = [0.0; 2];
        audio.read_frames(&mut sample).unwrap();
        assert!(sample[0] > 0.0);
        assert!(
            (sample[1] / sample[0] - expected).abs() < 0.001,
            "frame {frame}: {sample:?}"
        );
    }
}
