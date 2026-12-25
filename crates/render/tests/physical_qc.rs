#![cfg(test)]

pub mod qc_support;
use otohane_plan::{
    interval::DisjointSpans,
    measurement::{MeasurementScope, MeasurementState, RenderScope},
    snapshot::InputSnapshot,
    time::Clock,
    timeline::{GapPurpose, ItemRequest, SilentGap, TimelineIr},
};
use otohane_render::physical_qc::{
    check_physical, IdentifiedPcm, PcmEncoding, PhysicalMetric, PhysicalResult, RenderedPcm,
};
use qc_support::{hash, material, measured_value, pcm, snapshot, voice};

const RETAINED: i64 = 4800;
const GAP: i64 = 2432;
const FRAMES: usize = (RETAINED + GAP) as usize;

fn fixture() -> (InputSnapshot, TimelineIr) {
    fixture_with_spans(
        RETAINED,
        &[(0, RETAINED / 2), (RETAINED / 2, RETAINED)],
        GAP,
    )
}

fn fixture_with_spans(
    source_frames: i64,
    spans: &[(i64, i64)],
    tail_frames: i64,
) -> (InputSnapshot, TimelineIr) {
    let snapshot = snapshot(2, source_frames);
    let clock = snapshot.bundle().clock();
    let material = material(&snapshot, DisjointSpans::empty(clock));
    let mut items: Vec<_> = spans
        .iter()
        .enumerate()
        .map(|(index, &(start, end))| voice(&material, index.to_string(), start, end))
        .collect();
    if tail_frames > 0 {
        let gap = SilentGap::new(tail_frames, GapPurpose::Tail, "tail").unwrap();
        items.push(ItemRequest::Silence(gap));
    }
    let ir = TimelineIr::new(Clock::new(1, clock.rate()).unwrap(), items, vec![], vec![]).unwrap();
    (snapshot, ir)
}

fn measure(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    mix: &[f64],
    voice: &[f64],
) -> Vec<PhysicalResult> {
    check_physical(
        snapshot,
        ir,
        hash(6),
        &pcm(mix, PcmEncoding::Pcm24),
        &pcm(voice, PcmEncoding::Float),
    )
    .unwrap()
}

fn result<'a>(results: &'a [PhysicalResult], key: &str) -> &'a PhysicalResult {
    results
        .iter()
        .find(|r| r.context().check_id().as_str() == key)
        .unwrap()
}

#[test]
fn exact_zero_is_allowed_in_voice_and_mix() {
    let (snapshot, ir) = fixture_with_spans(9_600, &[(0, 4_800), (4_800, 9_600)], GAP);
    let frames = (9_600 + GAP) as usize;
    let mut samples = vec![0.125; frames * 2];
    for range in [600..3_000, 3_600..6_000, 9_600..frames] {
        samples[range.start * 2..range.end * 2].fill(0.0);
    }
    let checks = measure(&snapshot, &ir, &samples, &samples);
    assert_eq!(checks.len(), 4);
    for check in &checks {
        assert!(
            check.findings().is_empty(),
            "{}: {:?}",
            check.context().id().as_str(),
            check.findings()
        );
        assert!(!check.blocks_completion());
    }
    for (check, scope) in [
        ("mix.geometry", RenderScope::Mix),
        ("voice.geometry", RenderScope::Voice),
    ] {
        let target = result(&checks, check).context().target();
        assert_eq!(target.scope(), &MeasurementScope::Rendered(scope));
        assert_eq!(target.ir_hash(), Some(hash(6)));
        assert_eq!(target.snapshot_id(), snapshot.identity());
    }
    println!("exact zero inside a clip, across contiguous clips, and in the explicit gap is allowed on both buses");
}

#[test]
fn pcm24_endpoints_and_inter_sample_peak_stop_independently() {
    let (snapshot, ir) = fixture();
    let voice = vec![0.125; FRAMES * 2];
    let mut mix = vec![0.0; FRAMES * 2];
    mix[FRAMES] = -1.0;
    mix[FRAMES + 1] = 8_388_607.0 / 8_388_608.0;
    let measure = |mix: &[f64]| measure(&snapshot, &ir, mix, &voice);
    let endpoints = measure(&mix);
    let saturation = result(&endpoints, "mix.saturation");
    assert!(saturation.blocks_completion());
    assert!(matches!(
        saturation.state(),
        MeasurementState::Measured(PhysicalMetric::Saturation { samples: 2, .. })
    ));
    let equality = result(&endpoints, "mix.true_peak");
    assert!(!equality.blocks_completion());
    let PhysicalMetric::TruePeak {
        linear_by_channel, ..
    } = measured_value(equality)
    else {
        panic!("expected measured peak");
    };
    assert_eq!(linear_by_channel[0].value(), 1.0);
    let quarter_rate = [5_931_642.0, 5_931_642.0, -5_931_642.0, -5_931_642.0];
    for (i, frame) in mix.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        frame.fill(quarter_rate[i % 4] / 8_388_608.0);
    }
    let overshoot = measure(&mix);
    assert!(!result(&overshoot, "mix.saturation").blocks_completion());
    assert!(result(&overshoot, "mix.true_peak").blocks_completion());
    println!("CAL-11/12: both PCM24 endpoints stopped, exactly 0 dBTP passed, inter-sample overshoot stopped");
}

#[test]
fn malformed_pcm_blocks_geometry_and_required_unmeasured_checks() {
    let (snapshot, ir) = fixture();
    let mut samples = vec![0.125; FRAMES * 2];
    let malformed = IdentifiedPcm::new(RenderedPcm {
        sample_rate: 44_100,
        channels: 2,
        encoding: PcmEncoding::Pcm24,
        samples: &samples[..samples.len() - 1],
    })
    .unwrap();
    let wrong_geometry = check_physical(
        &snapshot,
        &ir,
        hash(6),
        &malformed,
        &pcm(&samples, PcmEncoding::Float),
    )
    .unwrap();
    assert!(result(&wrong_geometry, "mix.geometry").blocks_completion());
    let dependent = result(&wrong_geometry, "mix.true_peak");
    assert!(matches!(
        dependent.state(),
        MeasurementState::Unmeasured { .. }
    ));
    assert!(dependent.blocks_completion());

    samples[0] = f64::NAN;
    let nonfinite = measure(&snapshot, &ir, &samples, &samples);
    let voice_geometry = result(&nonfinite, "voice.geometry");
    assert!(voice_geometry.blocks_completion());
    assert!(matches!(
        voice_geometry.state(),
        MeasurementState::Measured(PhysicalMetric::Geometry {
            nonfinite_samples: 1,
            ..
        })
    ));
    println!("CAL-01: wrong geometry and nonfinite PCM stopped with required dependent checks unmeasured");
}

#[test]
fn pcm24_encoding_requires_exact_in_range_samples() {
    let (snapshot, ir) = fixture();
    let mut samples = vec![0.125; FRAMES * 2];
    samples[0] = 0.1;
    samples[1] = 1.0;
    let checks = measure(&snapshot, &ir, &samples, &samples);
    let geometry = result(&checks, "mix.geometry");
    assert!(geometry.blocks_completion());
    assert!(matches!(
        geometry.state(),
        MeasurementState::Measured(PhysicalMetric::Geometry {
            invalid_pcm24_samples: 2,
            nonfinite_samples: 0,
            ..
        })
    ));
    assert!(geometry.findings()[0].reason().contains("integer grid"));
    assert!(!result(&checks, "voice.geometry").blocks_completion());
    println!("CAL-01: off-grid 0.1 and out-of-range 1.0 rejected as PCM24");
}

#[test]
fn clipping_reports_grouped_frame_ranges_and_peak_values() {
    let (snapshot, ir) = fixture();
    let mut mix = vec![0.0; FRAMES * 2];
    let positive_limit = 8_388_607.0 / 8_388_608.0;
    mix[100 * 2] = positive_limit;
    mix[190 * 2 + 1] = -1.0;
    mix[6300 * 2] = positive_limit;
    let tone = [5_931_642.0, 5_931_642.0, -5_931_642.0, -5_931_642.0];
    for (start, end) in [(400, 560), (600, 760), (6700, 7080)] {
        for (i, frame) in mix[start * 2..end * 2]
            .as_chunks_mut::<2>()
            .0
            .iter_mut()
            .enumerate()
        {
            frame[1] = tone[i % 4] / 8_388_608.0;
        }
    }
    let checks = measure(&snapshot, &ir, &mix, &mix);
    let saturation = result(&checks, "mix.saturation");
    let PhysicalMetric::Saturation {
        samples: 3,
        sample_peak_dbfs: Some(peak),
        events,
    } = measured_value(saturation)
    else {
        panic!("expected saturation evidence")
    };
    assert_eq!(peak.value(), 0.0);
    let [first, last] = events.as_slice() else {
        panic!("expected two saturation events")
    };
    assert_eq!(
        (
            first.start_frame,
            first.end_frame,
            first.peak_frame,
            first.peak_channel
        ),
        (100, 191, 190, 1)
    );
    assert_eq!(
        (last.start_frame, last.end_frame, last.peak_frame),
        (6300, 6301, 6300)
    );
    assert_eq!(last.peak_linear, positive_limit);
    assert!(saturation.findings()[0].reason().contains("100..191"));

    let true_peak = result(&checks, "mix.true_peak");
    let PhysicalMetric::TruePeak {
        linear_by_channel,
        events,
    } = measured_value(true_peak)
    else {
        panic!("expected true-peak evidence")
    };
    let [first, last] = events.as_slice() else {
        panic!("expected two FIR events: {events:?}")
    };
    assert!(first.start_frame < 430 && first.end_frame > 730);
    assert!(last.start_frame <= 6710 && last.end_frame > 7070);
    for event in events {
        assert!((event.start_frame..event.end_frame).contains(&event.peak_frame));
        assert_eq!(event.peak_channel, 1);
        assert!(event.peak_db() > 0.0);
    }
    assert_eq!(
        linear_by_channel[1].value(),
        first.peak_linear.max(last.peak_linear)
    );
    assert!(true_peak.findings()[0].reason().contains("dBTP at frame"));
    println!(
        "0.1 s incident grouping: PCM {:?}, FIR {:?}",
        saturation.findings()[0].reason(),
        true_peak.findings()[0].reason()
    );
}

#[test]
fn seam_step_compares_rounded_level_and_floor_differences() {
    use otohane_render::seam_qc::check_voice_seams_with_identity;
    let (snapshot, ir) = fixture_with_spans(96_001, &[(0, 48_000), (48_001, 96_001)], 0);
    let boundary = 48_000;
    let window = 960;
    for (kind, threshold) in [("level-step", 24.0), ("floor-step", 30.0)] {
        for (difference, expected_review) in [(threshold + 0.04, false), (threshold + 0.06, true)] {
            let mut samples = vec![0.001; 2 * 96_000];
            let multiplier = 10.0_f64.powf(difference / 20.0);
            if kind == "level-step" {
                samples[2 * (boundary - window)..2 * boundary].fill(0.01);
                samples[2 * boundary..2 * (boundary + window)].fill(0.01 * multiplier);
            } else {
                samples[2 * boundary..].fill(0.001 * multiplier);
            }
            let results = check_voice_seams_with_identity(
                &snapshot,
                &ir,
                hash(6),
                &pcm(&samples, PcmEncoding::Float),
                None,
            )
            .unwrap();
            let check = format!("voice.seam.{kind}");
            let result = results
                .iter()
                .find(|result| result.context().check_id().as_str() == check)
                .unwrap();
            let step = measured_value(result);
            assert_eq!(step.program_frame, boundary as i64);
            assert_eq!(
                step.step_db.value(),
                threshold + if expected_review { 0.1 } else { 0.0 }
            );
            assert_eq!(result.findings().len(), usize::from(expected_review));
            assert!(!result.blocks_completion());
            assert_eq!(
                result.context().target().scope(),
                &MeasurementScope::Rendered(RenderScope::Seam(0))
            );
            println!(
                "{kind} {difference:.2} → {:.1} dB, review={expected_review}",
                step.step_db.value()
            );
        }
    }
}
