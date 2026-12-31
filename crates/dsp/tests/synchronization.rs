use otohane_dsp::synchronization::{
    measure_windows, ChannelLag, SyncPreprocessing, SyncProfile, SyncReadError, SyncReport,
    SyncStatus, Unmeasured,
};

fn fixture_profile() -> SyncProfile {
    SyncProfile {
        window_frames: 256,
        search_lag_frames: 12,
        min_ac_rms: 0.01,
        min_correlation: 0.8,
        min_phat_peak_margin: 0.05,
        min_correlation_margin: 0.05,
    }
}

fn measure(
    original: &[f64],
    processed: &[f64],
    channels: usize,
    profile: SyncProfile,
) -> Result<SyncReport, SyncReadError<std::convert::Infallible>> {
    measure_windows(
        original.len() / channels,
        channels,
        profile,
        |start, a, b| {
            let begin = start * channels;
            a.copy_from_slice(&original[begin..begin + a.len()]);
            b.copy_from_slice(&processed[begin..begin + b.len()]);
            Ok(())
        },
    )
}

fn broadband(mut seed: u32, frames: usize) -> Vec<f64> {
    (0..frames)
        .map(|_| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            f64::from(seed >> 16) / 32_768.0 - 1.0
        })
        .collect()
}

fn stereo(frames: usize, mut at: impl FnMut(usize) -> [f64; 2]) -> Vec<f64> {
    (0..frames).flat_map(&mut at).collect()
}

fn measured(ch: ChannelLag) -> Option<i64> {
    match ch {
        ChannelLag::Measured { lag, .. } => Some(lag),
        _ => None,
    }
}

fn shifted(channel: &[f64], i: usize, lag: isize) -> f64 {
    i.checked_add_signed(-lag)
        .and_then(|j| channel.get(j))
        .copied()
        .unwrap_or_default()
}

#[test]
fn stereo_lags_and_coverage() {
    let frames = 1025;
    let (l, r) = (broadband(2, frames), broadband(17, frames));
    let input = stereo(frames, |i| [l[i], r[i]]);
    let run = |pcm: &[f64]| measure(&input, pcm, 2, fixture_profile()).unwrap();
    let lags = |report: &SyncReport| {
        report
            .windows
            .iter()
            .map(|w| (measured(w.left), w.right.and_then(measured)))
            .collect::<Vec<_>>()
    };
    let result = run(&input.iter().map(|v| 0.6 * v + 0.1).collect::<Vec<_>>());
    assert_eq!(result.status, SyncStatus::Synchronized);
    assert_eq!(lags(&result), [(Some(0), Some(0)); 7]);
    let intervals: Vec<_> = result
        .windows
        .iter()
        .map(|w| (w.start_frame, w.end_frame))
        .collect();
    assert_eq!(
        intervals,
        [
            (0, 256),
            (85, 341),
            (341, 597),
            (384, 640),
            (428, 684),
            (684, 940),
            (769, 1025)
        ]
    );
    let result = run(&stereo(frames, |i| [shifted(&l, i, 4), shifted(&r, i, -3)]));
    assert_eq!(result.status, SyncStatus::Misaligned);
    assert_eq!(lags(&result), [(Some(4), Some(-3)); 7]);
    let result = run(&stereo(frames, |i| {
        [l[i], shifted(&r, i, if i >= 769 { 6 } else { 0 })]
    }));
    assert_eq!(result.status, SyncStatus::Misaligned);
    assert_eq!(lags(&result)[..5], [(Some(0), Some(0)); 5]);
    assert_eq!(lags(&result)[6], (Some(0), Some(6)));
}

#[test]
fn mono_uncertainty_preserves_rms_and_candidate() {
    let profile = fixture_profile();
    let noise = broadband(7, 1024);
    let tone = [0.0, 1.0, 0.0, -1.0].repeat(256);
    let quiet = [0.007, 0.005].repeat(512);
    for (a, b, expected, rms) in [
        (&noise, &vec![0.; 1024], Unmeasured::LowAcEnergy, 0.0),
        (&noise, &quiet, Unmeasured::LowAcEnergy, 0.001),
        (&tone, &tone, Unmeasured::AmbiguousLag, 0.0),
        (
            &noise,
            &broadband(81, 1024),
            Unmeasured::WeakCorrelation,
            0.0,
        ),
    ] {
        let report = measure(a, b, 1, profile).unwrap();
        assert_eq!(report.status, SyncStatus::Unmeasured);
        assert_eq!(
            report.preprocessing,
            SyncPreprocessing::PeakNormalizeThenRemoveMean
        );
        for w in report.windows {
            assert!(w.right.is_none());
            let ChannelLag::Unmeasured {
                reason,
                ac_rms,
                candidate,
            } = w.left
            else {
                panic!("expected unmeasured")
            };
            assert_eq!(reason, expected);
            assert!(ac_rms.original >= profile.min_ac_rms);
            if reason == Unmeasured::LowAcEnergy {
                assert!((ac_rms.processed - rms).abs() < 1e-14 && candidate.is_none());
                continue;
            }
            let c = candidate.unwrap();
            assert!(c.lag.unsigned_abs() <= profile.search_lag_frames as u64);
            assert!(c.peaks.phat_peak.is_finite() && c.peaks.phat_peak > 0.0);
            assert!(c.peaks.correlation.is_finite());
            if reason == Unmeasured::AmbiguousLag {
                assert_eq!(c.lag, 0);
                assert!(c.peaks.other_correlation_magnitude > 0.99);
            } else {
                assert!(c.peaks.correlation.abs() < profile.min_correlation);
            }
        }
    }
    let short = &noise[..3 * profile.window_frames - 1];
    let report = measure(short, short, 1, profile).unwrap();
    assert_eq!(report.status, SyncStatus::Unmeasured);
    assert!(report.windows.is_empty());
    let mut nonfinite = noise.clone();
    nonfinite[1000] = f64::NAN;
    assert!(measure(&nonfinite, &noise, 1, profile).is_err());
    assert!(measure(&noise, &nonfinite, 1, profile).is_err());
    assert!(measure(&noise, &noise, 3, profile).is_err());
}

#[test]
fn distributed_stereo_evidence() {
    use SyncStatus::{Misaligned, Synchronized, Unmeasured};
    let profile = fixture_profile();
    let width = profile.window_frames;
    let frames = 12 * width;
    let (l, r) = (broadband(2, frames), broadband(17, frames));
    let other = broadband(81, frames);
    let at = |i: usize| [l[i], r[i]];
    let input = stereo(frames, at);
    let run = |pcm: &[f64]| measure(&input, pcm, 2, profile).unwrap();
    for invert_left in [false, true] {
        let result = run(&stereo(frames, |i| {
            [if invert_left { -l[i] } else { l[i] }, -r[i]]
        }));
        assert_eq!(result.status, Misaligned);
        let inverted = |c| matches!(c, ChannelLag::PolarityInverted {lag:0, peaks} if peaks.correlation < -0.99);
        for w in result.windows {
            assert!(inverted(w.right.unwrap()));
            if invert_left {
                assert!(inverted(w.left))
            } else {
                assert_eq!(measured(w.left), Some(0))
            }
        }
    }
    let delayed = |i, a, b| [shifted(&l, i, a), shifted(&r, i, b)];
    for (a, b) in [(4, 4), (-4, -4), (4, 0), (0, -4)] {
        assert_eq!(
            run(&stereo(frames, |i| delayed(i, a, b))).status,
            Misaligned
        );
    }
    let mid = width..2 * width;
    for (pcm, expected) in [
        (
            stereo(frames, |i| {
                if i < frames / 2 {
                    at(i)
                } else {
                    delayed(i, 4, 4)
                }
            }),
            Misaligned,
        ),
        (
            stereo(frames, |i| {
                if mid.contains(&i) {
                    delayed(i, 0, 4)
                } else {
                    at(i)
                }
            }),
            Misaligned,
        ),
        (vec![0.; 2 * frames], Unmeasured),
        (
            stereo(frames, |i| [l[i], if i < 8 * width { r[i] } else { 0. }]),
            Unmeasured,
        ),
        (stereo(frames, |i| [other[i]; 2]), Unmeasured),
        (
            stereo(frames, |i| {
                if mid.contains(&i) {
                    [other[i]; 2]
                } else {
                    at(i)
                }
            }),
            Unmeasured,
        ),
    ] {
        assert_eq!(run(&pcm).status, expected);
    }
    let short = &input[..2 * (3 * width - 1)];
    assert_eq!(
        measure(short, short, 2, profile).unwrap().status,
        Unmeasured
    );

    let frames = 4096;
    let (l, r) = (broadband(2, frames), broadband(17, frames));
    let input = stereo(frames, |i| [l[i], r[i]]);
    for (first, last, status) in [(0, 0, Synchronized), (3, 3, Misaligned), (0, 3, Misaligned)] {
        let pcm = stereo(frames, |i| {
            let lag = if first == last {
                first
            } else {
                (i / 1200) as i64
            };
            [shifted(&l, i, lag as isize), shifted(&r, i, lag as isize)]
        });
        let report = measure(&input, &pcm, 2, profile).unwrap();
        let lags: Vec<_> = report
            .windows
            .iter()
            .map(|w| (measured(w.left), w.right.and_then(measured)))
            .collect();
        assert_eq!(report.status, status);
        assert_eq!(lags.first(), Some(&(Some(first), Some(first))));
        assert_eq!(lags.last(), Some(&(Some(last), Some(last))));
        if first != last {
            assert!(lags.contains(&(Some(1), Some(1))));
        }
    }
}

#[test]
fn a_midpoint_on_the_regular_grid_is_measured_once() {
    let profile = fixture_profile();
    let signal = broadband(5, 5 * 3 * profile.window_frames);
    let report = measure(&signal, &signal, 1, profile).unwrap();
    let starts: Vec<_> = report.windows.iter().map(|w| w.start_frame).collect();
    assert_eq!(
        starts,
        (0..15)
            .map(|index| index * profile.window_frames)
            .collect::<Vec<_>>()
    );
}
