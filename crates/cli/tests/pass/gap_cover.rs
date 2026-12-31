use super::support::*;
use otohane_cli::pass::{self, ScriptMatchSource};
use otohane_cli::workflow::Status;
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::UnalignedText,
    snapshot::ContentHash,
};
use serde_json::json;
use std::{fs, path::PathBuf};

fn measured_analysis(fixture: &Fixture) -> (PathBuf, ContentHash, serde_json::Value) {
    let clock = fixture.track.snapshot.bundle().clock();
    let empty = DisjointSpans::empty(clock);
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let mut transcript = verified_transcript(
        &fixture.track,
        &[("台詞です", 0, 48000), ("別の台詞です", 160000, FRAMES)],
    );
    transcript.unplaced_ranges = Some(empty.clone());
    transcript.unaligned.push(UnalignedText {
        text: "台詞です 別の台詞です".into(),
        window: range(0, FRAMES),
    });
    let asr = transcript_observation(&fixture.track, transcript);
    let analysis_root = fixture.root.path().join("measured-analysis");
    let analysis_id = fixture.measure(&asr, &empty, &[], &analysis_root).unwrap();
    let receipt = load_json(
        analysis_root
            .join(analysis_id.to_hex())
            .join("dialogue-gap-inputs.json"),
    );
    (analysis_root, analysis_id, receipt)
}

fn voice_sources(artifact: &std::path::Path) -> Vec<serde_json::Value> {
    let timeline = load_json(artifact.join("timeline.json"));
    array(&timeline["items"])
        .iter()
        .filter(|item| item["kind"] == "voice")
        .map(|item| item["source"].clone())
        .collect()
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn digital_zeros_are_retained_and_build_completes() {
    use otohane_plan::{
        edit_v3::{plan_voice_v3, VoicePlanInput},
        gain_plan::GainOutcome,
    };
    use otohane_render::{
        gain::{measure_work_gain_for_work_cached, RetainedMeasurementCache, RetainedTrack},
        voice_build::render_with_work_and_qc_with_runtime,
    };

    let binary = binary();
    let fixture = Fixture::with_audio(
        false,
        false,
        48_960,
        move |path, _, _, _| {
            write_stereo_frames(path, FRAMES, |frame| {
                if (20_017..48_313).contains(&frame) || (80_017..108_313).contains(&frame) {
                    0
                } else {
                    let seconds = frame as f64 / f64::from(RATE);
                    let duration = FRAMES as f64 / f64::from(RATE);
                    let edge = (seconds.min(duration - seconds) / 0.006).min(1.0);
                    let phase = std::f64::consts::TAU * (400.0 * seconds + 143.0 * seconds.powi(2));
                    let mut level = 0.25 + 0.75 * ((seconds - 1.5) / 0.05).clamp(0.0, 1.0);
                    for (start, end) in [(20_017_i64, 48_313), (80_017, 108_313)] {
                        let distance = if frame < start {
                            start - frame
                        } else {
                            frame - end + 1
                        };
                        level *= (distance as f64 / 480.0).min(1.0);
                    }
                    (phase.cos() * edge * level * 1_800.0) as i16
                }
            })
        },
        |_| {},
        "{edit: edit.wav}",
        prepared,
        ["台詞です", "別の台詞です"],
        &[],
    );
    let (analysis_root, analysis_id, receipt) = measured_analysis(&fixture);
    assert!(receipt.get("digital_zero_cuts").is_none());
    let snapshot = &fixture.track.snapshot;
    let archive = read_archive(analysis_root.join(analysis_id.to_hex()), snapshot);
    assert!(
        archive.input.candidate_groups.is_empty(),
        "exact zero runs must not create gap candidates: {:?}",
        archive.input.candidate_groups
    );

    let ready = voice_edit(&archive, &[], &[]);
    let root = fixture.root.path();
    let clock = snapshot.bundle().clock();
    let mut plan = fixture.options(&binary).plan;
    plan.split_points = vec![clock.at(94_000).unwrap()];
    let retained = plan_voice_v3(snapshot, &ready, plan.clone()).unwrap();
    let gain = measure_work_gain_for_work_cached(
        &fixture.track.load_build_work(root).unwrap(),
        &[RetainedTrack {
            snapshot,
            ir: &retained,
        }],
        None,
        &RetainedMeasurementCache::default(),
        None,
    )
    .unwrap()
    .outcome;
    let GainOutcome::Ready(gain) = gain else {
        panic!("{gain:?}")
    };
    let reference_ir = plan_voice_v3(
        snapshot,
        &ready,
        VoicePlanInput {
            gain: gain.tracks.as_slice()[0].voice_gain,
            ..plan.clone()
        },
    )
    .unwrap();
    let reference = render_with_work_and_qc_with_runtime(
        &fixture.track,
        &reference_ir,
        &fixture.track.load_build_work(root).unwrap(),
        &binary,
        &root.join("reference"),
        None,
        Default::default(),
        None,
    )
    .unwrap();
    let (_, recorded_match) = recorded_script_match(
        snapshot,
        &reference,
        "はじめのことばです",
        "つぎのことばです",
    );
    let mut options = fixture.options(&binary);
    options.plan = plan;
    options.script_match = Some(ScriptMatchSource::Recorded(&recorded_match));
    let built = pass::finish_edit(
        &fixture.track,
        &analysis_root,
        analysis_id,
        &ready,
        options,
        vec![],
    )
    .unwrap();
    assert_eq!(
        built.status,
        Status::Complete,
        "{:?}; alignment {:?}",
        built.reasons,
        reference.qc.cutcheck.state()
    );
    let artifact = built.artifact.unwrap();
    assert!(gap_checks(&artifact, "voice.gap.digital_zero_hole").is_empty());
    assert_eq!(
        voice_sources(&artifact),
        vec![json!([0, 94_000]), json!([94_000, FRAMES])]
    );
    let mix = artifact.join("mix.wav");
    let mix_hash = otohane_io::snapshot::hash_path(&mix).unwrap();
    assert_eq!(
        mix_hash,
        otohane_io::snapshot::hash_path(&artifact.join("soundcraft/voice.wav")).unwrap(),
        "without SE the published mix must equal the voice bus"
    );
    let pcm = otohane_io::audio::read_verified_pcm24(&mix, mix_hash).unwrap();
    let stereo = pcm.samples.as_chunks::<2>().0;
    for (start, end) in [(20_017_usize, 48_313_usize), (80_017, 108_313)] {
        assert!(
            stereo[start..end].iter().all(|frame| *frame == [0.0, 0.0]),
            "exact zero run {start}..{end} must reach the published mix"
        );
    }
}

fn gap_checks(artifact: &std::path::Path, check_id: &str) -> Vec<serde_json::Value> {
    let report = load_json(artifact.join("build-report.json"));
    report["checks"]
        .as_object()
        .unwrap()
        .values()
        .filter(|check| check["check_id"] == check_id)
        .cloned()
        .collect()
}

#[test]
#[ignore = "requires the real headless renderer"]
fn rendered_gap_checks_report_the_defects_and_clear_after_cutting_them() {
    use otohane_plan::{
        decisions::Id,
        edit_v3::{
            DropReasonV3::{Cue, Noise, Retake, Staff, Wait},
            EditLedgerV3, ReadyEditLedgerV3, SegmentKindV3,
        },
    };

    let binary = binary();
    let fixture = Fixture::with_transcript(
        false,
        false,
        48_000,
        |path, _, _, _| {
            write_stereo_frames(path, FRAMES, |frame| {
                let seconds = frame as f64 / f64::from(RATE);
                let carrier =
                    (std::f64::consts::TAU * (350.0 * seconds + 108.0 * seconds * seconds)).sin();
                if !(48_000..336_000).contains(&frame) {
                    (carrier * 2_000.0) as i16
                } else if (110_000..122_000).contains(&frame) {
                    (carrier * 350.0) as i16
                } else if (245_000..250_000).contains(&frame) {
                    0
                } else if (250_000..335_000).contains(&frame) {
                    (carrier * 2.0) as i16
                } else if frame % 4 < 2 {
                    1
                } else {
                    -1
                }
            });
        },
        prepared,
        ["台詞です", "別の台詞です"],
        &[],
    );
    let archive = fixture.archived(fixture.analysis_id);
    let build = |drops: &[_], with_quiet_line: bool| {
        let mut ready = voice_edit(&archive, drops, &[]);
        if with_quiet_line {
            let ledger = ready.ledger();
            let mut segments = ledger.segments().to_vec();
            let quiet = segments
                .iter_mut()
                .find(|segment| segment.id.as_str() == "s-245000")
                .unwrap();
            let SegmentKindV3::Use { lines, .. } = &mut quiet.kind else {
                panic!("the quiet segment must be retained");
            };
            lines.push(Id::parse(fixture.track.script.lines[0].id.clone()).unwrap());
            ready = ReadyEditLedgerV3::try_from(
                EditLedgerV3::new(
                    ledger.binding().clone(),
                    ledger.marker().cloned(),
                    ledger.boundaries().clone(),
                    segments,
                    ledger.se_anchors().to_vec(),
                )
                .unwrap(),
            )
            .unwrap();
        }
        fixture
            .build_edit(fixture.analysis_id, &ready, fixture.options(&binary))
            .unwrap()
    };
    let outcome = build(
        &[(241_000, 245_000, Retake), (335_000, 336_000, Wait)],
        false,
    );
    let artifact = outcome.artifact.as_ref().unwrap();
    let zero = gap_checks(artifact, "voice.gap.digital_zero_hole");
    let [zero] = zero.as_slice() else {
        panic!("{zero:?}")
    };
    assert_eq!(zero["findings"][0]["severity"], "review");
    assert_eq!(zero["value"]["program_range"]["end"], 246_000);
    assert!(zero["value"]["duration_ms"].as_f64().unwrap() >= 100.0);

    let silent = gap_checks(artifact, "voice.segment.silent_after_retake");
    let [silent] = silent.as_slice() else {
        panic!("{silent:?}")
    };
    assert_eq!(silent["findings"][0]["severity"], "review");
    assert_fields(
        &silent["value"],
        json!({"segment_id": "s-245000", "program_range": {"start": 241000, "end": 331000}}),
    );
    assert!(silent["value"]["rms_dbfs"].as_f64().unwrap() < -55.0);

    let noise = gap_checks(artifact, "voice.gap.intra_take_pause_noise");
    let [noise] = noise.as_slice() else {
        panic!("{noise:?}")
    };
    assert_eq!(noise["findings"][0]["severity"], "report");
    assert_eq!(noise["value"]["source_range"]["start"], 48_000);
    assert!(noise["value"]["duration_ms"].as_f64().unwrap() >= 3500.0);
    let peak = &noise["value"]["peak_200ms_program_range"];
    assert!((110_000..122_000).contains(&peak["start"].as_i64().unwrap()));
    assert_eq!(noise["value"]["listen_gain_db"], 12.0);
    assert!(!outcome.reasons.iter().any(|reason| {
        matches!(reason, otohane_cli::workflow::OutcomeReason::Review(id) if id.starts_with("voice.gap.intra_take_pause_noise"))
    }));

    for (left, right, with_line, detected) in [
        (Noise, Cue, false, true),
        (Noise, Wait, false, true),
        (Wait, Cue, false, true),
        (Staff, Wait, false, true),
        (Noise, Cue, true, false),
        (Wait, Wait, false, false),
    ] {
        let outcome = build(
            &[(241_000, 245_000, left), (335_000, 336_000, right)],
            with_line,
        );
        let checks = gap_checks(
            &outcome.artifact.unwrap(),
            "voice.segment.silent_after_retake",
        );
        assert_eq!(
            checks.len(),
            usize::from(detected),
            "{left:?}, {right:?}, {with_line}"
        );
        for check in checks {
            assert_eq!(check["value"]["segment_id"], "s-245000");
        }
    }

    let repaired = build(
        &[(110_000, 122_000, Noise), (122_000, 336_000, Retake)],
        false,
    );
    let artifact = repaired.artifact.unwrap();
    for check_id in [
        "voice.gap.digital_zero_hole",
        "voice.segment.silent_after_retake",
        "voice.gap.intra_take_pause_noise",
    ] {
        assert!(gap_checks(&artifact, check_id).is_empty(), "{check_id}");
    }
}

#[test]
#[ignore = "requires the real headless renderer"]
fn rendered_pause_noise_is_found_inside_a_vocal_span_without_a_reading() {
    use otohane_plan::edit_v3::DropReasonV3::Noise;

    let binary = binary();
    let noise = 72_000..312_000;
    let fixture = Fixture::with_transcript(
        false,
        false,
        48_000,
        |path, _, _, _| {
            write_stereo_frames(path, FRAMES, |frame| {
                let seconds = frame as f64 / f64::from(RATE);
                let carrier =
                    (std::f64::consts::TAU * (350.0 * seconds + 108.0 * seconds * seconds)).sin();
                let amplitude = if !(48_000..336_000).contains(&frame) {
                    2_000.0
                } else if noise.contains(&frame) {
                    600.0
                } else {
                    2.0
                };
                (carrier * amplitude) as i16
            });
        },
        |work| {
            fs::write(
                work.join("script.txt"),
                "台詞です\n窓を開けます\n別の台詞です\n",
            )
            .unwrap();
            prepared(work)
        },
        ["台詞です", "別の台詞です"],
        &[],
    );
    let analyze = |segments: [(&str, i64, i64); 3]| {
        let asr = transcript_observation(
            &fixture.track,
            verified_transcript(&fixture.track, &segments),
        );
        fixture.analyze_asr(&asr, None).unwrap()
    };
    let analysis_id = analyze([
        ("台詞です", 0, 48_000),
        ("雑音", 48_000, 336_000),
        ("別の台詞です", 336_000, FRAMES),
    ]);
    let analysis = fixture.analysis.join(analysis_id.to_hex());
    let receipt = load_json(analysis.join("dialogue-gap-inputs.json"));
    assert_eq!(receipt["vocal"], json!([[0, FRAMES]]));
    let readings: Vec<_> = array(&receipt["readings"])
        .iter()
        .map(|reading| &reading["range"])
        .collect();
    assert_eq!(readings, [&json!([0, 48_000]), &json!([336_000, FRAMES])]);

    let build = |analysis_id: ContentHash, drops: &[_]| {
        let archive = fixture.archived(analysis_id);
        fixture
            .build_edit(
                analysis_id,
                &voice_edit(&archive, drops, &[]),
                fixture.options(&binary),
            )
            .unwrap()
            .artifact
            .unwrap()
    };
    let check_id = "voice.gap.intra_take_pause_noise";
    let detected = gap_checks(&build(analysis_id, &[]), check_id);
    let [check] = detected.as_slice() else {
        panic!("{detected:?}");
    };
    assert_eq!(
        check["value"]["source_range"],
        json!({"start": 48000, "end": 336000})
    );
    let peak = &check["value"]["peak_200ms_program_range"];
    assert!(noise.contains(&peak["start"].as_i64().unwrap()));
    let repaired = build(analysis_id, &[(noise.start, noise.end, Noise)]);
    assert!(gap_checks(&repaired, check_id).is_empty());

    let adjacent_id = analyze([
        ("台詞です", 0, 192_000),
        ("窓を開けます", 192_000, 240_000),
        ("別の台詞です", 336_000, FRAMES),
    ]);
    let adjacent = build(adjacent_id, &[]);
    let gaps = gap_checks(&adjacent, "voice.dialogue-gap");
    let [gap] = gaps.as_slice() else {
        panic!("{gaps:?}");
    };
    assert_eq!(gap["value"]["source_gap"], json!([240_000, 336_000]));
    assert!(gap_checks(&adjacent, check_id).is_empty());
}

#[test]
#[ignore = "requires the real headless renderer"]
fn rendered_tail_floor_is_reviewed_with_its_position_until_trimmed() {
    use otohane_plan::edit_v3::DropReasonV3::Noise;

    let binary = binary();
    let build = |tail_amplitude: f64, drops: &[(i64, i64, otohane_plan::edit_v3::DropReasonV3)]| {
        let fixture = Fixture::with_transcript(
            false,
            false,
            48_000,
            |path, _, _, _| {
                write_stereo_frames(path, FRAMES, |frame| {
                    let seconds = frame as f64 / f64::from(RATE);
                    let carrier = (std::f64::consts::TAU
                        * (350.0 * seconds + 108.0 * seconds * seconds))
                        .sin();
                    let amplitude = if frame < 240_000 {
                        2_000.0
                    } else {
                        tail_amplitude
                    };
                    (carrier * amplitude) as i16
                });
            },
            prepared,
            ["台詞です", "別の台詞です"],
            &[],
        );
        let asr = transcript_observation(
            &fixture.track,
            verified_transcript(
                &fixture.track,
                &[("台詞です", 0, 120_000), ("別の台詞です", 120_000, 240_000)],
            ),
        );
        let analysis_id = fixture.analyze_asr(&asr, None).unwrap();
        let archive = fixture.archived(analysis_id);
        let artifact = fixture
            .build_edit(
                analysis_id,
                &voice_edit(&archive, drops, &[]),
                fixture.options(&binary),
            )
            .unwrap()
            .artifact
            .unwrap();
        gap_checks(&artifact, "voice.gap.tail_noise_floor")
            .into_iter()
            .chain(gap_checks(&artifact, "voice.gap.intra_take_pause_noise"))
            .collect::<Vec<_>>()
    };
    let found = build(300.0, &[]);
    let [tail] = found.as_slice() else {
        panic!("{found:?}")
    };
    assert_eq!(tail["check_id"], "voice.gap.tail_noise_floor");
    assert_eq!(tail["findings"][0]["severity"], "review");
    assert_eq!(
        tail["value"]["source_range"],
        json!({"start": 240_000, "end": FRAMES})
    );
    assert!(tail["value"]["floor_dbfs"].as_f64().unwrap() > -50.0);

    assert!(build(4.0, &[]).is_empty());
    assert!(build(300.0, &[(240_000, FRAMES, Noise)]).is_empty());
}
