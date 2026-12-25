#![cfg(test)]

use otohane_dsp::{excerpt::LevelMeter, loop_seam};
use proptest::prelude::*;

const RATE: u32 = 1_000;

fn levels(frames: &[[f64; 2]]) -> otohane_dsp::excerpt::Levels {
    let mut meter = LevelMeter::new(RATE, 2);
    meter.push(&frames.concat());
    meter.finish().unwrap()
}

proptest! {
    #[test]
    fn stereo_levels_ignore_channel_polarity(
        frames in prop::collection::vec(prop::array::uniform2(-1.0_f64..1.0), 1..400),
        flip in prop::array::uniform2(any::<bool>()),
    ) {
        let flipped: Vec<[f64; 2]> = frames
            .iter()
            .map(|frame| std::array::from_fn(|channel| if flip[channel] { -frame[channel] } else { frame[channel] }))
            .collect();
        prop_assert_eq!(levels(&flipped), levels(&frames));
    }

    #[test]
    fn sound_that_cancels_in_the_downmix_is_never_the_quietest_window(
        amplitude in 0.01_f64..1.0,
        loud in 0_usize..8,
    ) {
        let window = otohane_dsp::excerpt::window_frames(RATE);
        let frames: Vec<[f64; 2]> = (0..8 * window)
            .map(|frame| if frame / window == loud { [amplitude, -amplitude] } else { [1e-4, 1e-4] })
            .collect();
        let levels = levels(&frames);
        let expected = (20.0 * amplitude.log10()) as f32;
        prop_assert!((levels.db[loud] - expected).abs() < 1e-3);
        prop_assert!(levels.db[loud] >= levels.quiet_below_db);
    }

    #[test]
    fn loop_seam_findings_ignore_channel_polarity(
        envelope in prop::collection::vec(prop::sample::select(vec![1.0_f64, 0.3, 0.005]), 60),
        right_gain in prop::sample::select(vec![1.0_f64, 0.5, 0.0]),
        start_block in 0_usize..8,
        end_block in 52_usize..=60,
    ) {
        const LOOP_RATE: u32 = 8_000;
        let block = LOOP_RATE as usize / 40;
        let stereo = |polarity: f64| -> Vec<f64> {
            (0..envelope.len() * block)
                .flat_map(|frame| {
                    let phase = std::f64::consts::TAU * 250.0 * frame as f64 / f64::from(LOOP_RATE);
                    let sample = 0.15 * envelope[frame / block] * phase.sin();
                    [sample, polarity * right_gain * sample]
                })
                .collect()
        };
        let inspect = |samples: &[f64]| {
            loop_seam::inspect_samples(samples, 2, LOOP_RATE, start_block * block, end_block * block)
                .unwrap()
                .findings
        };
        prop_assert_eq!(inspect(&stereo(-1.0)), inspect(&stereo(1.0)));
    }
}
