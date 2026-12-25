use super::fixtures::{analyze_selected_se, se_fixture_with_labels, se_prepared, selected_edit};
use crate::support::{
    append_text, binary, build_report, recorded, run_verify, script_line, verified_pcm,
    verified_speech, write_wav, JsonFields, FRAMES,
};
use otohane_cli::workflow::OutcomeReason;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::ObservationValue;
use serde_json::json;
use std::fs;

pub(super) fn continuous_switch_fades_reach_the_render_and_verify_pack() {
    use otohane_plan::observation::{ChannelEnvelope, ObservationState};
    const START: i64 = 10_343;
    const SWITCH: i64 = 26_399;
    const STOP_ANCHOR: i64 = SWITCH + 120;
    const FADE: i64 = 3_264;
    const OUT_END: i64 = SWITCH + FADE;
    const END: i64 = SWITCH + 61_440 + 120;
    const QUIET: (i64, i64) = (25_440, 26_400);
    const LABELS: &str = "loop: {asset: effect, source_start_s: 0, source_end_s: 0.4, gain_db: -25, after_se_gap_s: 0.025}
fast: {asset: accent, source_start_s: 0.0005, source_end_s: 0.3205, gain_db: -25, after_voice_gap_s: 0.05}
tap: {asset: accent, source_start_s: 0, source_end_s: 0.01, gain_db: -30}
accent:
  gain_db: -28
  spans_performed_sound: true
  patterns:
    - layers:
        - {asset: effect, source_start_s: 0, source_end_s: 0.01, at_s: 0}
        - {asset: accent, source_start_s: 0, source_end_s: 0.01, at_s: 0.005, gain_db: -2}
";
    let binary = binary();
    let mut fixture = se_fixture_with_labels(
        true,
        None,
        false,
        |path, stepped, level, head| {
            write_wav(path, stepped, level, head);
            let mut wav = fs::read(path).unwrap();
            wav[44 + QUIET.0 as usize * 4..44 + QUIET.1 as usize * 4].fill(0);
            fs::write(path, wav).unwrap();
        },
        LABELS,
        "[SE: tap]\n[SE: accent]\n",
    );
    let work = fixture.root.path();
    let clock = fixture.track.snapshot.bundle().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let quiet = range(QUIET.0, QUIET.1);
    fixture.audible = fixture
        .audible
        .difference(&DisjointSpans::new(clock, vec![quiet]).unwrap())
        .unwrap();
    let ObservationState::Observed(ObservationValue::Envelope(levels)) = fixture.envelope.state()
    else {
        panic!("fixture must have a measured envelope");
    };
    let mut levels = levels.clone();
    for window in &mut levels.windows {
        if quiet.contains(window.range).unwrap() {
            window.channels.fill(ChannelEnvelope {
                rms: 0.0,
                peak: 0.0,
            });
        }
    }
    fixture.envelope = recorded(
        &fixture.track,
        "envelope",
        ObservationValue::Envelope(levels),
        [
            ("window_samples".into(), "480".into()),
            ("hop_samples".into(), "480".into()),
        ]
        .into(),
    );
    let asr = verified_speech(
        &fixture.track,
        &[
            ("はじめのことばです", 0, 4_800),
            ("さかながゆうやけにおよぐ", 17_000, QUIET.0),
            ("おわりのしらせです", 336_000, FRAMES),
        ],
    );
    let cue_id = |line_number| script_line(&fixture.track, line_number).id.as_str();
    let cues = [
        (2, START),
        (3, 12_000),
        (4, 16_000),
        (6, STOP_ANCHOR),
        (7, SWITCH),
        (9, END),
    ];
    let (analysis_id, archive) = analyze_selected_se(&fixture, &asr);
    assert_eq!(
        archive.dialogue_positions[cue_id(5)][0].end().value(),
        QUIET.0
    );
    let ready = selected_edit(&fixture.track, &archive, false, &cues);
    let built = fixture
        .pass(&binary)
        .analysis(analysis_id)
        .build(&ready)
        .unwrap();
    let artifact = built.artifact.unwrap();
    use crate::support::read_json as read;
    let placements = read(artifact.join("se-placements.json"));
    let loop_id = format!("se:{}:0", cue_id(2));
    let fast_id = format!("se:{}:0", cue_id(7));
    let checks = build_report(&artifact)["checks"].clone();
    let transition = format!("se.placement.level.{fast_id}.se_transition_in_silence");
    assert!(checks[format!("se.placement.level.{fast_id}")]["findings"]
        .rows()
        .iter()
        .any(|finding| finding["id"] == transition && finding["severity"] == "review"));
    assert!(!built.reasons.contains(&OutcomeReason::Review(transition)));
    for line in [2, 7] {
        assert!(checks
            .get(format!("se.plan.spacing.{}", cue_id(line)))
            .is_none());
    }
    let effects = placements["placements"].rows();
    let effect = |id| effects.iter().find(|p| p["id"] == id).unwrap();
    assert_eq!(effect(loop_id.as_str())["program"], json!([START, OUT_END]));
    assert_eq!(effect(fast_id.as_str())["program"], json!([SWITCH, END]));
    assert_eq!(effect(loop_id.as_str())["loop_offset_frames"], FADE - 120);
    assert_eq!(effect(fast_id.as_str())["loop_offset_frames"], FADE - 120);
    let stops = placements["stops"].rows();
    let outgoing_stop = stops
        .iter()
        .find(|stop| stop["cue_id"] == cue_id(6))
        .unwrap();
    outgoing_stop.assert_fields(json!({
        "program_stop_anchor_frame": STOP_ANCHOR, "program_stop_frame": OUT_END,
    }));
    assert_eq!(effects.len(), 5);

    let engine = read(artifact.join("soundcraft/render-manifest.json"));
    for effect in effects {
        let id = effect["id"].text();
        let fade = if effect["playback"] == "repeat" {
            FADE
        } else {
            0
        };
        assert_eq!(effect["fade_in_frames"], fade);
        assert_eq!(effect["fade_out_frames"], fade);
        let regions = engine["placements"]
            .rows()
            .iter()
            .filter(|p| {
                p["region_id"]
                    .text()
                    .starts_with(&format!("se-region:{id}:"))
            })
            .collect::<Vec<_>>();
        assert_eq!(
            regions.len(),
            if id == fast_id {
                5
            } else if id == loop_id {
                2
            } else {
                1
            }
        );
        for (index, region) in regions.iter().enumerate() {
            let fade_in = if index == 0 { fade } else { 0 };
            let fade_out = if index + 1 == regions.len() { fade } else { 0 };
            assert_eq!(region["fade_in"], fade_in);
            assert_eq!(region["fade_out"], fade_out);
        }
        if fade > 0 {
            assert_eq!(regions.last().unwrap()["length"], FADE);
        }
    }
    let se = verified_pcm(&artifact.join("soundcraft/se.wav"));
    let mix = verified_pcm(&artifact.join("mix.wav"));
    assert_eq!(se.info.frames, mix.info.frames);
    let peak = |start: i64, end: i64| {
        se.samples[(start * 2) as usize..(end * 2) as usize]
            .iter()
            .fold(0.0_f64, |peak, sample| peak.max(sample.abs()))
    };
    let steady = peak(START + FADE, START + FADE + 96);
    assert!(steady > 0.01);
    assert!(peak(START, START + 96) < steady / 10.0);
    assert!(peak(SWITCH + FADE / 2, SWITCH + FADE / 2 + 96) > steady * 0.7);
    assert!(peak(END - 96, END) < steady / 10.0);

    let verify = work.join("verify");
    run_verify(
        work,
        &artifact.join("build-report.json"),
        &verify,
        &[("--edit", &artifact.join("edit.json"))],
        2,
    );
    let manifest = read(verify.join("manifest.json"));
    let events = manifest["required_clips"].rows();
    assert!(events.iter().any(|clip| clip["event"]["phase"] == "switch"
        && clip["event"]["program_frame"] == SWITCH
        && clip["event"]["previous_stop_frame"] == STOP_ANCHOR));

    let config = work.join("otohane.yaml");
    append_text(&config, "continuous_se_onset: require_voice_overlap\n");
    let strict = se_prepared(work);
    assert_eq!(
        strict.snapshot.identity(),
        fixture.track.snapshot.identity()
    );
    assert_ne!(
        strict.build_settings_sha256,
        fixture.track.build_settings_sha256
    );
    let error = fixture
        .pass(&binary)
        .track(&strict)
        .analysis(analysis_id)
        .build(&ready)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("継続 SE の行 9 に台詞または演技の重なりが確認できません"),
        "{error}"
    );
}
