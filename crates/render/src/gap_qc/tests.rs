use super::*;

fn identified(pcm: &[[f64; 2]]) -> IdentifiedPcm<'_> {
    IdentifiedPcm::new(crate::physical_qc::RenderedPcm {
        sample_rate: OUTPUT_RATE,
        channels: 2,
        encoding: crate::physical_qc::PcmEncoding::Float,
        samples: pcm.as_flattened(),
    })
    .unwrap()
}

fn pause_levels(pcm: &[[f64; 2]]) -> (usize, f64, f64) {
    let stats = range_levels(&identified(pcm), 0..pcm.len(), true).unwrap();
    (stats.offset, stats.peak, stats.floor)
}
use crate::types::qc_support::{gap_timeline, ramp, timeline};
#[test]
fn protected_short_fade_uses_active_pcm_or_a_long_gap() {
    let ir = timeline(
        0,
        Some(ramp(SHORT_FADE as i64, FadeFallback::ProtectedAudio)),
    );
    let mut pcm = vec![[0.005; 2]; ir.length() as usize];
    let seam = ir.seams()[1];
    let center = seam.at.value() as usize;
    assert!(protected_short_fade(&ir, &identified(&pcm), seam)
        .unwrap()
        .is_none());

    pcm[center - QUIET_WINDOW..center].fill([0.03, -0.03]);
    assert!(matches!(
        protected_short_fade(&ir, &identified(&pcm), seam).unwrap(),
        Some(VoiceGapMetric::ProtectedShortFade {
            fallback_fade_ms: 5.0,
            ..
        })
    ));
    let longer = timeline(
        0,
        Some(ramp(SHORT_FADE as i64 + 1, FadeFallback::ProtectedAudio)),
    );
    assert!(
        protected_short_fade(&longer, &identified(&pcm), longer.seams()[1])
            .unwrap()
            .is_none()
    );

    let pause = timeline(
        MIN_SEAM_GAP as i64,
        Some(ramp(144, FadeFallback::ProtectedAudio)),
    );
    let pcm = vec![[0.005; 2]; pause.length() as usize];
    assert!(matches!(
        protected_short_fade(&pause, &identified(&pcm), pause.seams()[1]).unwrap(),
        Some(VoiceGapMetric::ProtectedShortFade {
            fallback_fade_ms: 3.0,
            gap_ms: 500.0,
            ..
        })
    ));
}

#[test]
fn digital_hole_requires_exact_zero_in_both_channels_and_ignores_padding() {
    let ir = timeline(MIN_ZERO_RUN as i64, None);
    let start = ir.items()[2].program().start().value() as usize;
    let end = start + MIN_ZERO_RUN;
    let mut pcm = vec![[0.01, -0.01]; ir.length() as usize];
    pcm[..RATE / 2].fill([0.0; 2]);
    pcm[ir.items()[4].program().start().value() as usize..].fill([0.0; 2]);
    pcm[start..end].fill([0.0; 2]);
    assert_eq!(
        digital_zero_holes(&ir, &identified(&pcm)).unwrap(),
        vec![start..end]
    );
    pcm[start][0] = f64::EPSILON;
    assert!(digital_zero_holes(&ir, &identified(&pcm))
        .unwrap()
        .is_empty());
}

#[test]
fn brief_voice_prevents_a_quiet_retake_neighbor_from_being_called_silent() {
    let mut pcm = vec![[0.0001; 2]; 8 * RATE];
    let range = 0..pcm.len();
    assert!(
        silent_use_levels(&identified(&pcm), std::slice::from_ref(&range))
            .unwrap()
            .is_some()
    );

    pcm[RATE..RATE + ACTIVE_WINDOW].fill([0.01, -0.01]);
    assert!(rms_db(block_energy(&pcm), pcm.len()) < SILENT_USE_DB);
    assert!(
        silent_use_levels(&identified(&pcm), std::slice::from_ref(&range))
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_rustle_crossing_the_rms_grid_exceeds_the_local_floor() {
    let mut pcm = vec![[0.0005; 2]; MIN_INTRA_TAKE_PAUSE];
    let start = ACTIVE_WINDOW * 3 + ACTIVE_WINDOW / 2;
    pcm[start..start + ACTIVE_WINDOW].fill([0.0051, -0.0051]);
    let (offset, peak, floor) = pause_levels(&pcm);
    assert_eq!(offset, start);
    assert!(peak >= NOISE_MIN_DB);
    assert!(peak - floor >= NOISE_ABOVE_FLOOR_DB);

    pcm.fill([0.0051; 2]);
    let (_, peak, floor) = pause_levels(&pcm);
    assert!(peak >= NOISE_MIN_DB);
    assert!(peak - floor < NOISE_ABOVE_FLOOR_DB);
}

#[test]
fn inactive_speaker_exempts_only_the_other_voices_portion_of_a_zero_run() {
    let n = MIN_ZERO_RUN;
    let ir = gap_timeline(n as i64, n as i64, None);
    let start = ir.items()[2].program().start().value() as usize;
    let mut pcm = vec![[0.01; 2]; ir.length() as usize];
    pcm[start..start + 2 * n].fill([0.; 2]);
    assert_eq!(
        digital_zero_holes(&ir, &identified(&pcm)).unwrap(),
        vec![start + n..start + 2 * n]
    );
}
