use super::fixtures::{binary, prepare_with_sync};
use super::test_wave::{hash, wave, wave_samples, wave_with_level};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::se::GainDb;
use otohane_plan::time::Clock;
use otohane_plan::timeline::{FadeLaw, SeamRequest, TransitionRequest};
use std::{fs, path::Path};

pub(super) fn prepared_work_and_file_edit_reach_the_render_and_pcm_qc() {
    check_prepared_work(false);
}

pub(super) fn processed_render_measures_onsets_against_original_edit_audio() {
    check_prepared_work(true);
}

fn check_prepared_work(processed: bool) {
    use otohane_io::{audio::read_verified_pcm24, edit_v3::decode_edit_v3};
    use otohane_plan::{
        edit_v3::{plan_voice_v3, ReadyEditLedgerV3, VoicePlanInput},
        measurement::MeasurementState,
    };
    use serde_json::json;

    let binary = binary();
    let root = tempfile::tempdir().unwrap();
    let work = root.path();
    let processed_config = if processed {
        ", processed: processed.wav"
    } else {
        ""
    };
    fs::write(work.join("otohane.yaml"), format!(
        "work_id: synthetic\noutput: out\ntracks: [Tr1]\nscript: script.txt\nediting_profile: profile.json\naudio: {{edit: edit.wav, delivery: center.wav{processed_config}}}\n"
    )).unwrap();
    fs::write(work.join("script.txt"), "合成入力の台詞\n").unwrap();
    let profile = work.join("profile.json");
    fs::write(&profile, b"{}").unwrap();
    let level = |frame| {
        if (91_200..96_000).contains(&frame) || (117_600..124_800).contains(&frame) {
            32
        } else {
            1
        }
    };
    let sync = if processed {
        let mut state = 0x293a_c057_u32;
        let noise: Vec<_> = (0..192_000)
            .map(|_| {
                std::array::from_fn::<_, 2, _>(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state >> 24) as i16 / 8 - 16
                })
            })
            .collect();
        for (name, scale) in [("edit.wav", 2), ("processed.wav", 1)] {
            wave_samples(&work.join(name), 48_000, 2, 192_000, |frame, channel| {
                scale * level(frame) * noise[frame as usize][channel as usize]
            });
        }
        Some(otohane_dsp::synchronization::SyncProfile {
            window_frames: 512,
            search_lag_frames: 12,
            min_ac_rms: 0.0001,
            min_correlation: 0.8,
            min_phat_peak_margin: 0.04,
            min_correlation_margin: 0.04,
        })
    } else {
        wave_with_level(&work.join("edit.wav"), 48_000, 2, 192_000, level);
        None
    };
    wave(&work.join("center.wav"), 48_000, 1, 192_000);
    let prepared = prepare_with_sync(work, &[], sync);
    let snapshot = &prepared.snapshot;
    let source = snapshot.source_binding();
    let clock = source.clock();
    let cut = [96_000, 120_000];
    let boundaries = [0, cut[0], cut[1], 192_000].map(
        |frame| json!({"id": format!("b-{frame}"), "frame": frame, "origin": "candidate_edge"}),
    );
    let edit = json!({
        "schema": "otohane.edit.v3",
        "work_id": source.work_id().as_str(),
        "track_id": source.track_id().as_str(),
        "source": {
            "source_id": source.source_id().as_str(), "sha256": source.sha256(),
            "clock_id": clock.id(), "sample_rate": 48_000, "frame_count": 192_000
        },
        "boundaries": boundaries,
        "segments": [
            {"id": "before", "kind": "use", "start": "b-0", "end": "b-96000"},
            {"id": "wait", "kind": "drop", "start": "b-96000", "end": "b-120000", "reason": "wait"},
            {"id": "after", "kind": "use", "start": "b-120000", "end": "b-192000"}
        ],
    });
    let path = work.join("edit.json");
    fs::write(&path, edit.to_string()).unwrap();
    let ledger = decode_edit_v3(&fs::read_to_string(path).unwrap()).unwrap();
    let ready = ReadyEditLedgerV3::try_from(ledger).unwrap();
    let input = VoicePlanInput {
        program_clock: Clock::new(2, clock.rate()).unwrap(),
        clean: DisjointSpans::new(
            clock,
            vec![
                SourceRange::from_values(clock, cut[0], cut[0] + 48).unwrap(),
                SourceRange::from_values(clock, cut[1] - 96, cut[1]).unwrap(),
            ],
        )
        .unwrap(),
        split_points: vec![],
        gain: GainDb::new(-3.0).unwrap(),
        seam_requests: vec![SeamRequest::new(
            0,
            TransitionRequest::Crossfade {
                before: 96,
                after: 48,
                law: FadeLaw::EqualPower,
            },
        )],
    };
    let ir = plan_voice_v3(snapshot, &ready, input).unwrap();

    let output = work.join("verified");
    let evidence = otohane_render::voice_build::render_with_work_and_qc_with_runtime(
        &prepared,
        &ir,
        &prepared.load_build_work(work).unwrap(),
        Path::new(&binary),
        &output,
        None,
        Default::default(),
        None,
    )
    .unwrap();
    if processed {
        assert_eq!(
            snapshot.bundle().render_voice(),
            snapshot
                .audio(otohane_plan::snapshot::AudioRole::Processed)
                .unwrap()
                .media()
        );
        assert_ne!(snapshot.bundle().render_voice(), snapshot.bundle().edit());
        let [onset] = evidence.qc.onsets.as_slice() else {
            panic!("the edited join must produce one CAL-36 diagnostic")
        };
        assert!(
            matches!(onset.state(), MeasurementState::Measured(value)
            if value.source_cut_frame == cut[1] && value.sound_before_cut_frames.is_some()),
            "{:?}",
            onset.state()
        );
        return;
    }
    let artifact_hash = hash(&fs::read(output.join("timeline.json")).unwrap());
    assert_eq!(evidence.timeline_sha256, artifact_hash);
    assert_eq!(evidence.soundcraft.ir_sha256, artifact_hash.to_hex());
    assert_eq!(ir.length(), 168_000);
    let mix = output.join("soundcraft/mix.wav");
    let voice = output.join("soundcraft/voice.wav");
    assert_eq!(
        hash(&fs::read(&mix).unwrap()).to_hex(),
        evidence.soundcraft.wavs["mix"].wav_sha256
    );
    assert_eq!(
        hash(&fs::read(&voice).unwrap()).to_hex(),
        evidence.soundcraft.wavs["voice"].wav_sha256
    );
    for id in [
        "mix.geometry",
        "voice.geometry",
        "mix.saturation",
        "mix.true_peak",
    ] {
        assert!(evidence
            .qc
            .physical
            .iter()
            .any(|value| value.context().id().as_str() == id));
    }
    assert!(evidence.qc.physical.iter().all(|result| {
        let target = result.context().target();
        target.ir_hash() == Some(artifact_hash)
            && target.pcm_hash().is_some()
            && matches!(result.state(), MeasurementState::Measured(_))
            && !result.blocks_completion()
    }));
    let level = evidence
        .qc
        .seams
        .iter()
        .find(|result| result.context().check_id().as_str() == "voice.seam.level-step")
        .unwrap();
    assert_eq!(level.context().target().ir_hash(), Some(artifact_hash));
    let MeasurementState::Measured(step) = level.state() else {
        panic!("the fixture has measurable voice on both sides of the seam")
    };
    assert_eq!(step.program_frame, cut[0]);
    let attenuation = evidence
        .qc
        .attenuation
        .iter()
        .find(|check| check.context().check_id().as_str() == "voice.seam.join-attenuation")
        .unwrap();
    assert!(!attenuation.context().required());
    assert_eq!(
        attenuation.context().target().ir_hash(),
        Some(artifact_hash)
    );
    assert_eq!(
        attenuation.context().target().pcm_hash(),
        level.context().target().pcm_hash()
    );
    let MeasurementState::Measured(dip) = attenuation.state() else {
        panic!("CAL-21 fixture must have both outer windows above the voice floor")
    };
    assert_eq!(dip.program_frame, cut[0] + 48);
    let [onset] = evidence.qc.onsets.as_slice() else {
        panic!("the discontinuous cut must produce one CAL-36 diagnostic")
    };
    assert!(!onset.context().required());
    assert_eq!(onset.context().target(), attenuation.context().target());
    let MeasurementState::Measured(diagnostic) = onset.state() else {
        panic!("CAL-36 fixture must have a measurable source floor")
    };
    assert_eq!(diagnostic.source_cut_frame, cut[1]);
    let before = diagnostic.sound_before_cut_frames.unwrap();
    assert!(before > 960);
    assert_eq!(
        onset.findings()[0].severity(),
        otohane_plan::decisions::Severity::Report
    );
    assert!(!onset.blocks_completion());
    println!(
        "CAL-36 source cut {}, audible activity {} frames before cut",
        diagnostic.source_cut_frame, before
    );
    assert!(read_verified_pcm24(&mix, snapshot.identity())
        .unwrap_err()
        .to_string()
        .contains("recorded SHA-256"));
    println!(
        "real IO, edit ledger, voice plan and SoundCraft: {} PCM24 frames, seam step {:+.1} dB, CAL-21 attenuation {:+.1} dB at carrier {}",
        ir.length(),
        step.step_db.value(),
        dip.attenuation_db.value(),
        dip.program_frame
    );
}
