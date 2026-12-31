#![cfg(test)]

use std::slice;

use otohane_dsp::{ctc, fade, loudness, marker, ncc, resample::FilterDesign, true_peak};

fn align(input: &[f32], star: f32) -> ctc::Aligned {
    let n = input.len() / 3;
    let emission = ctc::Emission {
        log_probs: input,
        classes: 3,
        frames: n,
        blank: 0,
        star: 2,
        star_logp: star,
    };
    let ctc::WindowOutcome::Aligned(result) = ctc::forced_align(&emission, &[1]).unwrap() else {
        panic!("expected alignment")
    };
    result
}

#[test]
fn synthetic_signal_observations() {
    let tone: Vec<f64> = (0..1024)
        .flat_map(|i| {
            let x = (std::f64::consts::FRAC_PI_2 * i as f64 + std::f64::consts::FRAC_PI_4).sin();
            [x, x * 0.5]
        })
        .collect();
    let peaks = true_peak::true_peak_8x_with(&tone, 2, f64::INFINITY, |_, _, _| {}).unwrap();
    let sample_peak = tone.iter().step_by(2).fold(0.0_f64, |a, b| a.max(b.abs()));
    assert!(peaks[0] > 0.99 && peaks[0] > sample_peak && (peaks[0] / peaks[1] - 2.0).abs() < 1e-12);
    let original: Vec<f64> = (0..128)
        .map(|i| ((i * i * 17 % 113) as f64 - 56.0) / 56.0)
        .collect();
    for (offset, tail) in [(23, 20), (19, 0)] {
        let delayed = [vec![0.0; offset], original.clone(), vec![0.0; tail]].concat();
        let (lag, score) = ncc::Workspace::default()
            .search(&mut delayed.as_slice(), &original, 0..delayed.len(), None)
            .unwrap();
        assert_eq!(lag, offset);
        assert!(score > 0.999999);
    }
    let mut pulses = marker::PulseDetector::new(2);
    for frame in [20, 21, 80] {
        pulses.observe_active(frame);
    }
    let hits: Vec<_> = pulses
        .finish()
        .into_iter()
        .map(|(start, _)| start)
        .collect();
    assert_eq!(hits, vec![20, 80]);
    assert!(marker::PulseDetector::new(2).finish().is_empty());
}

#[test]
fn kernels_connect_inputs_to_outputs() {
    assert_eq!(
        fade::envelope(6, 3, 3, 0, 6, fade::FadeLaw::Linear).unwrap(),
        vec![0.0, 0.5, 1.0, 1.0, 0.5, 0.0]
    );
    let result = align(&[-3.0, -0.1, -9.0, -0.1, -3.0, -9.0], -9.0);
    assert_eq!(result.spans, slice::from_ref(&(0..1)));
    let lufs = loudness::integrated_lufs(&[0.01, 0.01, 0.0])
        .unwrap()
        .unwrap();
    assert!((lufs + 20.691).abs() < 1e-10);
}

#[test]
fn rate_conversion_filter_preserves_phase_and_rejects_stopband_tone() {
    let design = FilterDesign::new(44_100, 48_000).unwrap();
    assert_eq!((design.up, design.down), (160, 147));
    assert_eq!((design.pass_hz, design.stop_hz), (20_000.0, 22_050.0));
    assert_eq!(design.taps.len() % 2, 1);
    let mut impulse = vec![0.0; 223];
    impulse[147] = 1.0;
    let converted = design.resample(&impulse).unwrap();
    assert_eq!(converted.len(), 243);
    let (peak_frame, _) = converted
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .unwrap();
    assert_eq!(peak_frame, 160);

    let downsample = FilterDesign::new(96_000, 48_000).unwrap();
    let tone: Vec<_> = (0..8192)
        .map(|i| (std::f64::consts::TAU * f64::from(i) * 30_000.0 / 96_000.0).sin())
        .collect();
    let converted = downsample.resample(&tone).unwrap();
    let peak = converted[512..converted.len() - 512]
        .iter()
        .map(|x| x.abs())
        .fold(0.0_f64, f64::max);
    assert!(peak <= 1e-5);
    assert!(FilterDesign::new(0, 48_000).is_err());
    assert!(FilterDesign::new(48_000, 0).is_err());
}

#[test]
fn fade_curves_and_geometry() {
    use fade::{envelope, FadeLaw};
    assert!(envelope(6, 1, 0, 0, 6, FadeLaw::Linear).is_err());
    assert!(envelope(6, 4, 3, 0, 6, FadeLaw::Linear).is_err());
    let gains = envelope(6, 3, 3, 0, 6, FadeLaw::EqualPower).unwrap();
    assert_eq!([gains[0], gains[2], gains[3]], [0.0, 1.0, 1.0]);
    assert!((gains[1] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-15);
    assert!((gains[4] - std::f64::consts::FRAC_1_SQRT_2).abs() < 1e-15);
}

#[test]
fn reject_nonfinite_loop() {
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let mut signal = vec![0.0; 48000];
        signal[100] = value;
        assert!(otohane_dsp::loop_seam::inspect_samples(&signal, 1, 48000, 0, 48000).is_err());
    }
}

#[test]
fn strict_bs1770_gates() {
    let abs_boundary = 10_f64.powf((-70.0_f64 + 0.691) / 10.0);
    assert_eq!(-0.691 + 10.0 * abs_boundary.log10(), -70.0);
    assert_eq!(loudness::integrated_lufs(&[abs_boundary]).unwrap(), None);
    let low = 0.001_f64;
    let high = 19.0 * low;
    let measured = loudness::integrated_lufs(&[low, high]).unwrap().unwrap();
    assert!((measured - (-0.691 + 10.0 * high.log10())).abs() < 1e-12);
}

#[test]
fn true_peak_reports_each_eighth_frame_around_an_impulse() {
    let mut eighth_frames = Vec::new();
    let impulse = true_peak::true_peak_8x_with(
        &[1.0],
        1,
        f64::NEG_INFINITY,
        |eighth_frame, channel, magnitude| {
            assert_eq!(channel, 0);
            eighth_frames.push(eighth_frame);
            if eighth_frame == 0 {
                assert_eq!(magnitude, 1.0);
            }
        },
    )
    .unwrap();
    assert_eq!(impulse, vec![1.0]);
    assert!(eighth_frames.into_iter().eq(-80..=80));
}

#[test]
fn lufs_blocks_cross_input_chunks_and_exclude_incomplete_tail() {
    let rate = 48_000;
    let pcm: Vec<f64> = (0..28_799)
        .flat_map(|i| {
            let v = (std::f64::consts::TAU * f64::from(i) * 1000.0 / f64::from(rate)).sin() * 0.1;
            [v, -v]
        })
        .collect();
    let mono = loudness::measure_blocks([pcm.as_slice()], &[1.0, 0.0], rate).unwrap();
    let stereo =
        loudness::measure_blocks([&pcm[..23_000], &pcm[23_000..]], &[1.0, 1.0], rate).unwrap();
    assert_eq!(
        stereo
            .blocks
            .iter()
            .map(|b| (b.start_frame, b.end_frame))
            .collect::<Vec<_>>(),
        vec![(0, 19_200), (4_800, 24_000)],
    );
    let extra = stereo.integrated_lufs.unwrap() - mono.integrated_lufs.unwrap();
    assert!((extra - 10.0 * 2.0_f64.log10()).abs() < 1e-10);
    let unsplit = loudness::measure_blocks([pcm.as_slice()], &[1.0, 1.0], rate).unwrap();
    assert_eq!(stereo, unsplit);
    let too_short = loudness::measure_blocks([&pcm[..2 * 19_199]], &[1.0, 1.0], rate).unwrap();
    assert!(too_short.blocks.is_empty() && too_short.integrated_lufs.is_none());
}

#[test]
fn ctc_confidence_matches_worker_probability_and_reduction() {
    let logp = [
        -0.125, -0.204, -1.234, -0.402, -0.01, -0.21, -0.3, -0.05, -0.02, -0.7, -0.926, -0.021,
        -1.4, -0.31, -0.41, -0.51, -0.61, -0.72, -0.83, -0.94, -1.05,
    ];
    let emissions: Vec<_> = logp
        .iter()
        .flat_map(|&score| [-10.0, score, -9.0])
        .collect();
    let aligned = align(&emissions, -2.0);
    assert_eq!(aligned.spans, slice::from_ref(&(0..21)));
    let bits: Vec<_> = aligned.scores.iter().map(|x| x.to_bits()).collect();
    assert_eq!(
        bits,
        [
            1063381841, 1062257188, 1049955951, 1059799634, 1065186280, 1062175347, 1061004867,
            1064534982, 1065021005, 1056850030, 1053479480, 1065004568, 1048347627, 1060881198,
            1059710204, 1058650644, 1057691915, 1056520087, 1054818778, 1053294687, 1051929355,
        ]
    );
    let mean = ctc::torch_mean_ranges(&aligned.scores, &[0..8, 11..21]).unwrap();
    assert_eq!(mean.to_bits(), 0x3fe4_9695_8000_0000);
    for (n, expected) in [
        (1, 0x3fec_3d6a_2000_0000_u64),
        (2, 0x3feb_2ad7_4000_0000),
        (3, 0x3fe5_3787_2000_0000),
    ] {
        let mean = ctc::torch_mean_ranges(&aligned.scores[..n], slice::from_ref(&(0..n)));
        assert_eq!(mean.unwrap().to_bits(), expected, "{n}");
    }
    assert!(ctc::torch_mean_ranges(&aligned.scores, slice::from_ref(&(21..22))).is_err());
}

#[test]
fn ctc_rejects_invalid_evidence_without_changing_valid_alignment() {
    use otohane_dsp::ctc::{forced_align, Emission, WindowOutcome};

    let run = |log_probs: &[f32], targets: &[usize]| {
        let emission = Emission {
            log_probs,
            classes: 2,
            frames: 2,
            blank: 0,
            star: 2,
            star_logp: 0.0,
        };
        forced_align(&emission, targets)
    };
    let infeasible = |outcome| match outcome {
        Ok(WindowOutcome::Infeasible(reason)) => reason,
        other => panic!("expected an infeasible window, got {other:?}"),
    };
    let finite = [-8.0, 0.0, 0.0, -8.0];
    let valid = run(&finite, &[1]).unwrap();
    assert!(matches!(valid, WindowOutcome::Aligned(a) if a.spans == slice::from_ref(&(0..1))));
    for targets in [&[][..], &[0], &[3]] {
        assert_eq!(
            run(&finite, targets).unwrap_err(),
            "invalid CTC target labels"
        );
    }
    assert_eq!(
        run(&[f32::NAN, 0.0, 0.0, -8.0], &[1]).unwrap_err(),
        "invalid CTC emission log probability"
    );
    assert_eq!(
        run(&finite[..2], &[1]).unwrap_err(),
        "emission length differs from frames x classes"
    );
    assert_eq!(
        infeasible(run(&[0.0, f32::NEG_INFINITY, 0.0, f32::NEG_INFINITY], &[1])),
        "no feasible CTC path covers the requested target"
    );
    assert_eq!(
        infeasible(run(&finite, &[1, 1])),
        "targets length is too long for CTC. Found log_probs length: 2, targets length: 2, and number of repeats: 1"
    );
}

#[test]
fn numeric_failure_invalidates_loudness() {
    use otohane_dsp::loudness::{integrated_lufs, LoudnessMeter};
    let samples = [f64::MAX, -f64::MAX];
    let mut loudness = LoudnessMeter::new(&[1.0], 48_000).unwrap();
    assert!(loudness.consume(&samples).is_err());
    assert!(loudness.consume(&[0.0]).is_err());
    assert!(loudness.finish().is_err());
    assert!(integrated_lufs(&[f64::MAX, f64::MAX]).is_err());
}
