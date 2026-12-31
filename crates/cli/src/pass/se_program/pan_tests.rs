use super::*;
use crate::pass::acoustics::LoadedAcoustics;
use crate::pass::test_support::{acoustics, edit_with_cues, voice_timeline, CueAnchor};
use otohane_io::work::{PrepareOptions, PreparedTrack, Work};
use otohane_plan::{
    edit::{SeOverride, TrackDecisions},
    edit_v3::{ReadyEditLedgerV3, SeAnchorRole},
    interval::DisjointSpans,
    time::Source,
};
use otohane_render::projection::session::SessionProjection;
use std::path::Path;

fn write_mono_sine(path: &Path, frames: usize, amplitude: f64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("mkdir wav");
    }
    let samples: Vec<i32> = (0..frames)
        .map(|i| {
            ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                * amplitude
                * f64::from(i32::MAX)) as i32
        })
        .collect();
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).expect("write wav");
}

fn build_single_speaker_fixture(
    root: &Path,
    script_text: &str,
    labels_yaml: &str,
    decisions: &TrackDecisions,
) -> PreparedTrack {
    write_mono_sine(&root.join("Tr1.wav"), 96_000, 0.1);
    write_mono_sine(&root.join("se/a.wav"), 4_800, 0.2);
    write_mono_sine(&root.join("se/b.wav"), 4_800, 0.2);
    std::fs::write(root.join("Tr1.txt"), script_text).expect("write script");
    std::fs::write(root.join("se_labels.yaml"), labels_yaml).expect("write labels");
    std::fs::write(
        root.join("otohane.yaml"),
        concat!(
            "schema: otohane.work.v1\n",
            "work_id: demo\n",
            "script: '{track}.txt'\n",
            "audio: { edit: '{track}.wav' }\n",
            "se: { labels: se_labels.yaml }\n",
            "tracks: [Tr1]\n",
        ),
    )
    .expect("write work");
    std::fs::create_dir_all(root.join("decisions")).expect("decisions directory");
    std::fs::write(
        root.join("decisions/Tr1.json"),
        serde_json::to_vec(decisions).expect("encode decisions"),
    )
    .expect("write decisions");
    let work = Work::load(root).expect("load work");
    work.prepare_lane(
        &work.tracks[0],
        PrepareOptions {
            clock_id: 1,
            catalog_path: None,
            catalog: &[],
            sync_profile: None,
        },
        &otohane_io::work::PreparationContext::discover(),
    )
    .expect("prepare track")
}

fn ready_ledger_and_ir(
    prepared: &PreparedTrack,
    anchors: &[(&str, i64, Option<Pan>)],
) -> (
    ReadyEditLedgerV3,
    TimelineIr,
    LoadedAcoustics,
    DisjointSpans<Source>,
) {
    let snapshot = &prepared.snapshot;
    let frames = snapshot.source_binding().frame_count();
    let clock = snapshot.bundle().clock();
    let cues = anchors
        .iter()
        .map(|&(key, frame, pan)| CueAnchor {
            key,
            frame,
            pan,
            role: SeAnchorRole::Point,
        })
        .collect::<Vec<_>>();
    let line = prepared.script.dialogue().next().unwrap().0.id.as_str();
    let ready = edit_with_cues(snapshot, &[(0, frames, None, Some(line))], &cues);
    let ir = voice_timeline(snapshot, 2, &[0, frames]);
    (
        ready,
        ir,
        acoustics(clock, &[(0, frames)], &[], &[]),
        DisjointSpans::empty(clock),
    )
}

fn stereo_channel_rms(path: &Path) -> (f64, f64) {
    let sha = otohane_io::snapshot::hash_path(path).expect("hash wav");
    otohane_io::audio::with_verified_audio(path, sha, |reader| {
        assert_eq!(reader.info().channels, 2);
        let mut buf = vec![0.0; 16_384];
        let mut l_sq = 0.0_f64;
        let mut r_sq = 0.0_f64;
        let mut count = 0_u64;
        loop {
            let n = reader.read_frames(&mut buf)?;
            if n == 0 {
                break;
            }
            for frame in buf[..n * 2].as_chunks::<2>().0 {
                l_sq += frame[0] * frame[0];
                r_sq += frame[1] * frame[1];
                count += 1;
            }
        }
        Ok(((l_sq / count as f64).sqrt(), (r_sq / count as f64).sqrt()))
    })
    .expect("read stereo wav")
}

#[test]
fn single_speaker_se_pan_precedence_and_multi_layer_application() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path();
    let script_text = concat!(
        "こんにちは。\n",
        "[SE: 単発]{id=cue-override}\n",
        "[SE: 単発]{id=label-override}\n",
        "[SE: 別音]{id=ledger-only}\n",
        "[SE: 複合]{id=combo-1}\n",
    );
    let labels_yaml = concat!(
        "schema: otohane.se-labels.v1\n",
        "labels:\n",
        "  単発:\n",
        "    path: se/a.wav\n",
        "    range_s: [0.0, 0.05]\n",
        "  別音:\n",
        "    path: se/b.wav\n",
        "    range_s: [0.0, 0.05]\n",
        "  複合:\n",
        "    patterns:\n",
        "      - layers:\n",
        "          - { path: se/a.wav, range_s: [0.0, 0.05], at_s: 0.0 }\n",
        "          - { path: se/b.wav, range_s: [0.0, 0.05], at_s: 0.02 }\n",
    );
    let mut decisions = TrackDecisions::default();
    decisions.se_overrides.insert(
        "label-single".into(),
        SeOverride {
            label: "単発".into(),
            anchor_id: None,
            context_fingerprint: "fp-label".into(),
            gain_db: None,
            pan: Some(-0.4),
        },
    );
    decisions.se_overrides.insert(
        "cue-override".into(),
        SeOverride {
            label: "単発".into(),
            anchor_id: Some("cue-override".into()),
            context_fingerprint: "fp-cue".into(),
            gain_db: None,
            pan: Some(0.5),
        },
    );
    decisions.se_overrides.insert(
        "combo-1".into(),
        SeOverride {
            label: "複合".into(),
            anchor_id: Some("combo-1".into()),
            context_fingerprint: "fp-combo".into(),
            gain_db: None,
            pan: Some(-0.8),
        },
    );
    let prepared = build_single_speaker_fixture(root, script_text, labels_yaml, &decisions);
    let se_ids: Vec<String> = prepared
        .script
        .lines
        .iter()
        .filter(|line| matches!(line.kind, otohane_io::script::LineKind::Se { .. }))
        .map(|line| line.id.clone())
        .collect();
    assert_eq!(se_ids.len(), 4);

    let (ready, ir, acoustics, empty) = ready_ledger_and_ir(
        &prepared,
        &[
            (
                se_ids[0].as_str(),
                12_000,
                Some(Pan::new(0.2).expect("pan")),
            ),
            (
                se_ids[1].as_str(),
                24_000,
                Some(Pan::new(0.2).expect("pan")),
            ),
            (
                se_ids[2].as_str(),
                36_000,
                Some(Pan::new(0.3).expect("pan")),
            ),
            (
                se_ids[3].as_str(),
                48_000,
                Some(Pan::new(0.1).expect("pan")),
            ),
        ],
    );
    let positions = BTreeMap::new();
    let inputs = SeInputs {
        track: &prepared,
        ready: &ready,
        dialogue_positions: &positions,
        acoustics: Some(&acoustics),
        spacing_audible: Some(&empty),
        cue_candidates: None,
    };
    let planned = plan(inputs, ir, None).expect("plan se");
    let by_id: BTreeMap<_, _> = planned
        .ir
        .se()
        .iter()
        .map(|p| (p.id().as_str(), p.pan().value()))
        .collect();
    assert_eq!(by_id[format!("se:{}:0", se_ids[0]).as_str()], 0.5);
    assert_eq!(by_id[format!("se:{}:0", se_ids[1]).as_str()], -0.4);
    assert_eq!(by_id[format!("se:{}:0", se_ids[2]).as_str()], 0.3);
    assert_eq!(by_id[format!("se:{}:0", se_ids[3]).as_str()], -0.8);
    assert_eq!(by_id[format!("se:{}:1", se_ids[3]).as_str()], -0.8);
}

#[test]
fn single_speaker_se_pan_override_changes_baked_stereo_lr_balance() {
    let run = |pan_val: f64| -> (f64, f64) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let script_text = "こんにちは。\n[SE: 単発]{id=cue-pan}\n";
        let labels_yaml = concat!(
            "schema: otohane.se-labels.v1\n",
            "labels:\n",
            "  単発:\n",
            "    path: se/a.wav\n",
            "    range_s: [0.0, 0.05]\n",
        );
        let mut decisions = TrackDecisions::default();
        decisions.se_overrides.insert(
            "cue-pan".into(),
            SeOverride {
                label: "単発".into(),
                anchor_id: Some("cue-pan".into()),
                context_fingerprint: "fp-pan".into(),
                gain_db: None,
                pan: Some(pan_val),
            },
        );
        let prepared = build_single_speaker_fixture(root, script_text, labels_yaml, &decisions);
        let se_id = prepared
            .script
            .lines
            .iter()
            .find(|line| matches!(line.kind, otohane_io::script::LineKind::Se { .. }))
            .expect("se line")
            .id
            .clone();
        let (ready, ir, acoustics, empty) =
            ready_ledger_and_ir(&prepared, &[(se_id.as_str(), 12_000, None)]);
        let positions = BTreeMap::new();
        let inputs = SeInputs {
            track: &prepared,
            ready: &ready,
            dialogue_positions: &positions,
            acoustics: Some(&acoustics),
            spacing_audible: Some(&empty),
            cue_candidates: None,
        };
        let planned = plan(inputs, ir, None).expect("plan se");
        assert_eq!(planned.ir.se()[0].pan().value(), pan_val);

        let mut project = SessionProjection {
            sample_rate: 48_000,
            program_frame_count: planned.ir.length(),
            media: vec![],
            tracks: vec![],
            regions: vec![],
            se_media: vec![],
            se_tracks: vec![],
            se_regions: vec![],
            global_output_gain_db: 0.0,
        };
        let media_dir = root.join("media");
        std::fs::create_dir(&media_dir).expect("create media directory");
        otohane_render::program::project_speaker_effects(
            &prepared,
            &planned.ir,
            &mut project,
            &media_dir,
            otohane_render::soundcraft::render::ProjectionBinding {
                snapshot_sha256: prepared.snapshot.identity(),
                ir_sha256: prepared.snapshot.identity(),
            },
        )
        .expect("project effects");
        assert_eq!(project.se_media.len(), 1);
        stereo_channel_rms(Path::new(&project.se_media[0].path))
    };

    let (right_l, right_r) = run(0.5);
    assert!(
        right_r > right_l * 1.5,
        "pan 0.5 should favor right channel: L={right_l}, R={right_r}"
    );
    let (left_l, left_r) = run(-0.8);
    assert!(
        left_l > left_r * 2.0,
        "pan -0.8 should favor left channel: L={left_l}, R={left_r}"
    );
}
