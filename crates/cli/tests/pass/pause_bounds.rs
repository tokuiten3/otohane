use std::{fs, path::Path};

use crate::pass::test_support::{write_wave, CueAnchor};
use otohane_io::{
    audio::Pcm24File,
    envelope_levels::read_verified_levels_with_window,
    observation_cache::ObservationCache,
    observations::{observe_edit_envelope, pause_quiet_from_levels, pause_window_frames},
    work::{PrepareOptions, Work},
};
use otohane_plan::{
    edit_v3::{DropReasonV3, SeAnchorRole},
    interval::{DisjointSpans, SourceRange},
    observation::{AcousticEnvelope, AsrPositionEvidence, ChannelEnvelope, ObservationValue},
    snapshot::AudioRole,
    time::Source,
    timeline::{FadeBranch, GapPurpose, SeamTransition, TimelineIr, TimelineItem},
};
use otohane_render::voice_build::render_and_measure;

use super::*;
use crate::pass::test_support::{analyze_recorded, recorded};

const RATE: u32 = 48_000;
const UNIT: i64 = 4_800;

fn tone(frame: i64, amplitude: f32) -> f32 {
    amplitude * (std::f32::consts::TAU * (frame % 120) as f32 / 120.0).sin()
}

struct RenderedPauses {
    ir: TimelineIr,
    receipt: GainReceipt,
    channels: usize,
    samples: Vec<f64>,
    quiet: DisjointSpans<Source>,
}

impl RenderedPauses {
    fn peak(&self, start: i64, end: i64) -> f64 {
        let channels = self.channels;
        self.samples[start as usize * channels..end as usize * channels]
            .iter()
            .map(|sample| sample.abs())
            .fold(0.0, f64::max)
    }
}

enum PauseFixture {
    Authored,
    Basic,
    FragmentedRoomTone,
    ShortContinuousJoin,
}

fn render_pauses(fixture: PauseFixture) -> RenderedPauses {
    let fragmented_room_tone = matches!(fixture, PauseFixture::FragmentedRoomTone);
    let short_continuous_join = matches!(fixture, PauseFixture::ShortContinuousJoin);
    let binary = std::env::var_os("SOUNDCRAFT_TEST_BINARY").expect("SoundCraft executable");
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let config = "schema: otohane.work.v1\nwork_id: synthetic\ntracks: [Tr1]\nscript: script.txt\noutput: output\nse: {labels: labels.yaml}\naudio: {edit: edit.wav}\n";
    let authored = matches!(fixture, PauseFixture::Authored);
    let config = if authored {
        config.replace("script.txt", "script.yaml")
    } else {
        config.to_owned()
    };
    fs::write(root.join("otohane.yaml"), &config).unwrap();
    let text = [
        "朝のことばです",
        "夕方のしらせです",
        "夜のおはなしです",
        "外を歩きます",
        "この行の途中をつなぎます",
    ];
    if authored {
        let mut rows: Vec<_> = text.iter().enumerate().map(|(i, text)| {
            serde_json::json!({"kind":"utterance","id":format!("b{:04}", i + 1),"speaker":"a","text":text})
        }).collect();
        rows[1]["gap_override_s"] = 0.8.into();
        rows[2]["transition"] = "tight".into();
        rows[3]["transition"] = "overlap".into();
        let script = serde_json::json!({"schema":"otohane.script.v1","variant":"recording","cast":{"a":{}},"timeline":rows});
        fs::write(root.join("script.yaml"), script.to_string()).unwrap();
    } else {
        fs::write(
            root.join("script.txt"),
            format!(
                "{}\n{}\n{}\n{}\n[SE: room tone 以降]\n[SE: room tone 停止]\n{}\n",
                text[0], text[1], text[2], text[3], text[4]
            ),
        )
        .unwrap();
    }
    fs::write(root.join("catalog.json"), "{}").unwrap();
    fs::write(
        root.join("labels.yaml"),
        "room tone: {asset: room, source_start_s: 0, source_end_s: 0.5, gain_db: -12}\n",
    )
    .unwrap();
    let audible = [
        (0, 11),
        if fragmented_room_tone {
            (16, 32)
        } else {
            (13, 27)
        },
        (42, 50),
        (54, 55),
        if short_continuous_join {
            (63, 79)
        } else if fragmented_room_tone {
            (67, 72)
        } else {
            (63, 72)
        },
        (if short_continuous_join { 85 } else { 87 }, 100),
        (104, 120),
    ];
    let edit_wav = root.join("edit.wav");
    let room_rms = [-82.0_f32, -71.0, -74.0, -81.0, -72.0].map(|db| 10.0_f32.powf(db / 20.0));
    let [near_cutoff_rms, swell_rms] = [-62.25_f32, -61.1].map(|db| 10.0_f32.powf(db / 20.0));
    let swell_start = 61 * 5 + 2;
    let swell_end = swell_start + 2;
    let mut noise_state = 1_u32;
    write_wave(&edit_wav, RATE, 120 * UNIT, |frame| {
        let unit = frame / UNIT;
        if audible
            .iter()
            .any(|&(start, end)| (start..end).contains(&unit))
        {
            let sample = tone(
                frame,
                if fragmented_room_tone && unit == 54 {
                    0.0006
                } else {
                    0.12
                },
            );
            if !fragmented_room_tone && (13..16).contains(&unit) {
                return [sample, -sample];
            }
            return [sample; 2];
        }
        if !fragmented_room_tone {
            return [0.0; 2];
        }
        noise_state = noise_state
            .wrapping_mul(1_664_525)
            .wrapping_add(1_013_904_223);
        let noise = 2.0 * (noise_state >> 8) as f32 / 16_777_216.0 - 1.0;
        let window = frame / (UNIT / 5);
        let rms = if (swell_start..swell_end).contains(&window) {
            swell_rms
        } else if (swell_start - 4..swell_end + 4).contains(&window) {
            near_cutoff_rms
        } else {
            room_rms[(window % 5) as usize]
        };
        [3.0_f32.sqrt() * rms * noise; 2]
    });
    let effect = root.join("room.wav");
    write_wave(&effect, RATE, 5 * UNIT, |frame| [tone(frame, 0.035); 2]);
    let catalog = [crate::pass::test_support::wave_asset(
        "room",
        effect,
        RATE,
        5 * UNIT,
    )];
    let prepare = |work: &Work| {
        work.prepare_lane(
            &work.tracks[0],
            PrepareOptions {
                clock_id: 7,
                catalog_path: Some(root.join("catalog.json")),
                catalog: &catalog,
                sync_profile: None,
            },
            &otohane_io::work::PreparationContext::discover(),
        )
        .unwrap()
    };
    let baseline = prepare(&Work::load(root).unwrap());
    let clock = baseline.snapshot.bundle().clock();
    let range = |start, end| SourceRange::from_values(clock, start * UNIT, end * UNIT).unwrap();
    if !fragmented_room_tone {
        let audio = baseline
            .snapshot
            .audio(otohane_plan::snapshot::AudioRole::Edit)
            .unwrap();
        let window = pause_window_frames(audio.clock().rate().hz()).unwrap();
        let levels = read_verified_levels_with_window(
            &edit_wav,
            audio.sha256(),
            &ObservationCache::discover(),
            |_| Ok(window),
        )
        .unwrap();
        let pause_quiet =
            pause_quiet_from_levels(audio, baseline.snapshot.bundle().extent(), &levels).unwrap();
        assert!(!pause_quiet.intersects(range(13, 16)).unwrap());
    }
    let spans = |pairs: &[(i64, i64)]| {
        DisjointSpans::new(clock, pairs.iter().map(|&(a, b)| range(a, b)).collect()).unwrap()
    };
    let asr = recorded(
        &baseline.snapshot,
        "asr",
        AudioRole::Edit,
        crate::pass::test_support::asr(
            &baseline.snapshot,
            [
                audible[0],
                (16, audible[1].1),
                audible[2],
                audible[4],
                (if short_continuous_join { 85 } else { 97 }, 107),
            ]
            .into_iter()
            .zip(text)
            .map(|((a, b), text)| {
                (
                    a * UNIT,
                    b * UNIT,
                    AsrPositionEvidence::ProviderVerified,
                    text,
                )
            }),
        ),
        BTreeMap::new(),
    );
    let (envelope, audible_spans, window_frames) = if fragmented_room_tone {
        let (envelope, audible) = observe_edit_envelope(&baseline.snapshot, &edit_wav).unwrap();
        let Some(envelope) = envelope.envelope() else {
            panic!("expected an observed envelope");
        };
        let mut windows = envelope.windows.clone();
        for window in &mut windows {
            if !audible.contains(window.range).unwrap() {
                window.channels.fill(ChannelEnvelope {
                    rms: 0.0,
                    peak: 0.0,
                });
            }
        }
        (
            ObservationValue::Envelope(AcousticEnvelope { windows }),
            audible,
            UNIT / 5,
        )
    } else {
        let audible = spans(&audible);
        (
            crate::pass::test_support::envelope(120 * UNIT, UNIT as usize, &audible, 0.08),
            audible,
            UNIT,
        )
    };
    let envelope = recorded(
        &baseline.snapshot,
        "envelope",
        AudioRole::Edit,
        envelope,
        ["window_samples", "hop_samples"]
            .map(|key| (key.into(), window_frames.to_string()))
            .into(),
    );
    let analysis = root.join("analysis");
    let id = analyze_recorded(
        &baseline,
        &asr,
        &envelope,
        &audible_spans,
        &spans(if authored { &[] } else { &[(54, 55)] }),
        Some(&spans(&[])),
        &analysis,
    )
    .unwrap();
    fs::write(
        root.join("otohane.yaml"),
        format!("{config}editing: {{pause: {{min_s: 0.3, max_s: 0.6}}}}\n"),
    )
    .unwrap();
    let work = Work::load(root).unwrap();
    let track = prepare(&work);
    let archive = load_analysis(&analysis, &track.snapshot, id).unwrap();
    let stops = [0, 12, 16, 36, 40, 56, 60, 80, 84, 100, 104, 120];
    let mut lines = track.script.dialogue().map(|(line, _)| line);
    let parts = stops
        .windows(2)
        .enumerate()
        .map(|(i, pair)| {
            let reason = match i {
                1 => Some(DropReasonV3::Wait),
                i if i % 2 == 1 => Some(DropReasonV3::Staff),
                _ => None,
            };
            let line = if reason.is_none() {
                lines.next().map(|line| line.id.as_str())
            } else {
                None
            };
            (pair[0] * UNIT, pair[1] * UNIT, reason, line)
        })
        .collect::<Vec<_>>();
    let anchors = [
        CueAnchor {
            key: "se:1:room%20tone",
            frame: 70 * UNIT,
            role: SeAnchorRole::Start,
            pan: None,
        },
        CueAnchor {
            key: "se:2:room%20tone",
            frame: 89 * UNIT,
            role: SeAnchorRole::Stop,
            pan: None,
        },
    ];
    let edit = crate::pass::test_support::edit_with_cues(
        &track.snapshot,
        &parts,
        if authored { &[] } else { &anchors },
    );
    let output = root.join("output");
    let options = VoicePassOptions {
        work_root: root,
        soundcraft_binary: Path::new(&binary),
        output: &output,
        program_clock: crate::pass::test_support::voice_plan(clock).program_clock,
        work_gain_tracks: &[],
        script_match: None,
    };
    let (program, receipt, _) = resolve(
        VoicePlanner {
            track: &track,
            work: &work,
            archive: &archive,
            ready: &edit,
            program_clock: options.program_clock,
            cache: &PassCache::default(),
            context: None,
        },
        &options,
        GainReferencePolicy::FreezeIfMissing,
    )
    .unwrap();
    let ir = program.ir;
    let rendered = root.join("rendered");
    let built = render_and_measure(
        &track,
        &ir,
        &work,
        Path::new(&binary),
        &rendered,
        None,
        Default::default(),
        None,
    )
    .unwrap();
    let mix = rendered.join("soundcraft/mix.wav");
    let hash = ContentHash::parse_hex(&built.soundcraft.wavs["mix"].wav_sha256).unwrap();
    let mix = Pcm24File::open(&mix, hash).unwrap();
    assert_eq!(mix.info.frames as i64, ir.length());
    RenderedPauses {
        ir,
        receipt,
        channels: mix.info.channels as usize,
        samples: mix.read(0..mix.info.frames as usize).unwrap(),
        quiet: archive.acoustics.unwrap().quiet,
    }
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn compiled_utterance_pause_overrides_reach_rendered_timeline() {
    let rendered = render_pauses(PauseFixture::Authored);
    let at = |unit| {
        rendered
            .ir
            .map_source_point(rendered.quiet.clock().at(unit * UNIT).unwrap())
            .unwrap()
            .unwrap()
            .value()
    };
    assert_eq!(at(16) - at(10), 9 * UNIT);
    assert_eq!(at(42) - at(26), UNIT);
    let overlap_seam = rendered.ir.seams()[3];
    assert_eq!(
        overlap_seam.choice.map(|choice| choice.branch),
        Some(FadeBranch::SoundingHandle)
    );
    assert!(matches!(
        overlap_seam.transition,
        SeamTransition::Crossfade(cf)
            if !cf.program.is_empty() && cf.left_handle.is_none() && cf.right_handle.is_some()
    ));
}
#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn pause_bounds_render_wait_fill_trim_and_protected_joins() {
    let rendered = render_pauses(PauseFixture::Basic);
    let ir = &rendered.ir;
    let clock = rendered.quiet.clock();
    let range = |start, end| SourceRange::from_values(clock, start * UNIT, end * UNIT).unwrap();
    let voices: Vec<_> = ir.items().iter().filter_map(TimelineItem::voice).collect();
    let ranges: Vec<_> = voices.iter().map(|voice| voice.source()).collect();
    assert_eq!(
        ranges,
        [(0, 13), (16, 31), (40, 56), (60, 80), (84, 100), (104, 120)].map(|(a, b)| range(a, b))
    );
    let gap = &ir.items()[1];
    assert!(matches!(gap, TimelineItem::Silence { gap, .. }
        if gap.length() == UNIT && gap.purpose() == GapPurpose::DeclaredPause));
    assert!(matches!(
        ir.seams()[0].transition,
        SeamTransition::Ramps {
            left: Some(_),
            right: None
        }
    ));
    assert!(matches!(
        ir.seams()[1].transition,
        SeamTransition::Ramps {
            left: None,
            right: Some(_)
        }
    ));
    assert_eq!(ir.length(), 97 * UNIT);
    assert_eq!(ir.se().len(), 1);
    assert_eq!(ir.se()[0].program().len(), 15 * UNIT);
    assert_eq!(
        rendered.receipt.tracks["Tr1"]
            .kept_pauses
            .iter()
            .map(|pause| pause.reason.as_str())
            .collect::<Vec<_>>(),
        [
            "kept_non_quiet_breath",
            "kept_continuous_se",
            "kept_mid_line"
        ]
    );
    assert!(rendered.peak(gap.program().start().value(), gap.program().end().value()) < 1e-6);
    let breath = ir
        .map_source_point(clock.at(54 * UNIT).unwrap())
        .unwrap()
        .unwrap()
        .value();
    assert!(rendered.peak(breath, breath + UNIT) > 0.01);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn pause_bounds_fragmented_room_tone_avoids_misfire_borrows_wait_and_trims_excess() {
    let rendered = render_pauses(PauseFixture::FragmentedRoomTone);
    let ir = &rendered.ir;
    let clock = rendered.quiet.clock();
    assert!(rendered.quiet.spans().len() >= 90);
    assert!(rendered
        .quiet
        .spans()
        .iter()
        .all(|span| span.len() <= 2 * (UNIT / 5)));
    assert!(!ir
        .items()
        .iter()
        .any(|item| matches!(item, TimelineItem::Silence { gap, .. }
        if gap.purpose() == GapPurpose::DeclaredPause)));

    let program_at = |unit| {
        ir.map_source_point(clock.at(unit * UNIT).unwrap())
            .unwrap()
            .map(|at| at.value())
    };
    let pause = |left, right| program_at(left).unwrap()..program_at(right).unwrap();
    let assert_room_tone = |paused: std::ops::Range<i64>| {
        let channels = rendered.channels;
        let mut silent_frames = 0;
        for frame in rendered.samples
            [paused.start as usize * channels..paused.end as usize * channels]
            .chunks_exact(channels)
        {
            if frame.iter().all(|&sample| sample.abs() <= 1e-6) {
                silent_frames += 1;
                assert!(
                    silent_frames < i64::from(RATE) / 1000,
                    "digital-silence dropout in {paused:?}"
                );
            } else {
                silent_frames = 0;
            }
        }
    };

    let borrowed = pause(11, 16);
    assert_eq!(borrowed.end - borrowed.start, 3 * UNIT);
    assert!(program_at(12).is_some() && program_at(13).is_some());
    assert!(program_at(14).is_none());
    assert_room_tone(borrowed);

    let in_bounds = pause(32, 42);
    assert_eq!(in_bounds.end - in_bounds.start, 6 * UNIT);
    assert_room_tone(in_bounds);

    let breath = program_at(54).unwrap();
    assert!(rendered.peak(breath, breath + UNIT) > 1e-4);
    assert!(program_at(55).is_none() && program_at(60).is_none());
    let trimmed = breath + UNIT..program_at(67).unwrap();
    assert_eq!(trimmed.end - trimmed.start, 6 * UNIT);
    assert_room_tone(trimmed);

    let continuous = pause(72, 87);
    assert_eq!(continuous.end - continuous.start, 11 * UNIT);
    let [se] = ir.se() else {
        panic!("expected one continuous SE")
    };
    assert_eq!(se.program().start().value(), program_at(70).unwrap());
    assert!(se.program().end().value() >= continuous.end);
    assert_room_tone(continuous);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn pause_bounds_render_preserves_a_short_join_under_continuous_se() {
    let rendered = render_pauses(PauseFixture::ShortContinuousJoin);
    let ir = &rendered.ir;
    let clock = rendered.quiet.clock();
    let program_at = |unit| {
        ir.map_source_point(clock.at(unit * UNIT).unwrap())
            .unwrap()
            .unwrap()
            .value()
    };
    assert_eq!(program_at(85) - program_at(79), 2 * UNIT);
    let [se] = ir.se() else {
        panic!("expected one continuous SE")
    };
    assert_eq!(se.program().len(), 15 * UNIT);
    assert!(rendered.receipt.tracks["Tr1"]
        .kept_pauses
        .iter()
        .any(|pause| pause.reason.as_str() == "kept_continuous_se"));
}
