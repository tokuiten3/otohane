use crate::numeric::pairwise_sum;

/// Level reported for audio without any energy.
pub const DIGITAL_SILENCE_DBFS: f64 = -200.0;

pub const WINDOW_SECONDS: f64 = 0.02;
pub const FLOOR_QUANTILE: f64 = 0.10;
pub const QUIET_MARGIN_DB: f64 = 6.0;

pub const PAUSE_WINDOW_SECONDS: f64 = 0.10;
pub const PAUSE_QUIET_MARGIN_DB: f64 = 12.0;
pub const PAUSE_SPIKE_MARGIN_DB: f64 = 18.0;

pub fn levels_db(rms: Vec<f32>) -> Vec<f32> {
    rms.into_iter()
        .map(|value| {
            if value.is_finite() && value >= 0.0 {
                20.0_f32 * value.max(1e-10_f32).log10()
            } else {
                f32::NAN
            }
        })
        .collect()
}

pub fn quiet_cutoff_db(levels: &[f32]) -> Option<(f32, f32)> {
    if levels.is_empty() || levels.iter().any(|db| !db.is_finite()) {
        return None;
    }
    let floor = quantile_f32(&mut levels.to_vec(), FLOOR_QUANTILE);
    Some((floor, (f64::from(floor) + QUIET_MARGIN_DB) as f32))
}

pub fn pause_quiet_channels_mask(channels_rms_20ms: &[&[f32]], group: usize) -> Option<Vec<bool>> {
    let (&first, rest) = channels_rms_20ms.split_first()?;
    let n = first.len();
    if n == 0
        || group == 0
        || rest.iter().any(|channel| channel.len() != n)
        || channels_rms_20ms
            .iter()
            .copied()
            .flatten()
            .any(|&rms| !rms.is_finite() || rms < 0.0)
    {
        return None;
    }
    let k = group.min(n);
    let mut covered_all = vec![true; n];
    let mut below_spike_all = vec![true; n];
    for &channel in channels_rms_20ms {
        intersect_pause_quiet_channel(channel, k, &mut covered_all, &mut below_spike_all);
    }

    let mut gap_start = 0;
    for i in 0..n {
        if covered_all[i] {
            if gap_start > 0 && (1..=group).contains(&(i - gap_start)) {
                covered_all[gap_start..i].fill(true);
            }
            gap_start = i + 1;
        }
    }
    for (covered, below_spike) in covered_all.iter_mut().zip(below_spike_all) {
        *covered &= below_spike;
    }
    Some(covered_all)
}

fn intersect_pause_quiet_channel(
    window_rms_20ms: &[f32],
    k: usize,
    covered_all: &mut [bool],
    below_spike_all: &mut [bool],
) {
    let energy: Vec<_> = window_rms_20ms
        .iter()
        .map(|&rms| {
            let rms = f64::from(rms);
            rms * rms
        })
        .collect();
    let window_db = |chunk: &[f64]| {
        let mean = chunk.iter().sum::<f64>() / k as f64;
        (10.0 * mean.max(1e-20).log10()) as f32
    };
    let mut group_levels = energy.chunks_exact(k).map(window_db).collect::<Vec<_>>();
    let floor = quantile_f32(&mut group_levels, FLOOR_QUANTILE);
    let cutoff_db = (f64::from(floor) + PAUSE_QUIET_MARGIN_DB) as f32;
    let spike_db = (f64::from(floor) + PAUSE_SPIKE_MARGIN_DB) as f32;

    let mut cover_diff = vec![0_i64; energy.len() + 1];
    for (start, chunk) in energy.windows(k).enumerate() {
        if window_db(chunk) < cutoff_db {
            cover_diff[start] += 1;
            cover_diff[start + k] -= 1;
        }
    }
    let mut covered = 0;
    for (coverage, delta) in covered_all.iter_mut().zip(cover_diff) {
        covered += delta;
        *coverage &= covered > 0;
    }
    for (below_spike, &rms) in below_spike_all.iter_mut().zip(window_rms_20ms) {
        *below_spike &= 20.0_f32 * rms.max(1e-10_f32).log10() < spike_db;
    }
}

fn quantile_f32(v: &mut [f32], q: f64) -> f32 {
    v.sort_by(f32::total_cmp);
    let p = (v.len() - 1) as f64 * q;
    let i = p.floor() as usize;
    let j = p.ceil() as usize;
    let t = p - i as f64;
    let (a, b) = (v[i], v[j]);
    if t >= 0.5 {
        b - (b - a) * ((1.0 - t) as f32)
    } else {
        a + (b - a) * (t as f32)
    }
}

pub(crate) fn window_rms(samples: &[f32], channels: usize, window: usize) -> Vec<f32> {
    let Some(window_samples) = window.checked_mul(channels).filter(|&size| size > 0) else {
        return Vec::new();
    };
    if !samples.len().is_multiple_of(channels) {
        return Vec::new();
    }
    let mut squares = Vec::with_capacity(samples.len().min(window_samples));
    samples
        .chunks(window_samples)
        .map(|samples| {
            squares.clear();
            squares.extend(samples.iter().map(|sample| sample * sample));
            (pairwise_sum(&squares) / samples.len() as f32).sqrt()
        })
        .collect()
}

pub fn window_downmix_rms(samples: &[f32], channels: usize, window: usize) -> Vec<f32> {
    if window == 0 || channels == 0 || !samples.len().is_multiple_of(channels) {
        return Vec::new();
    }
    let mono: Vec<f32> = samples
        .chunks_exact(channels)
        .map(|frame| pairwise_sum(frame) / channels as f32)
        .collect();
    window_rms(&mono, 1, window)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room_tone_with_swell(swell: std::ops::Range<usize>, db: f32) -> Vec<f32> {
        let room_rms = 0.0002;
        let raised_rms = |db| room_rms * 10.0_f32.powf(db / 20.0);
        let mut rms = vec![room_rms; 100];
        let shoulders = swell.start.saturating_sub(4)..(swell.end + 4).min(rms.len());
        rms[shoulders].fill(raised_rms(11.9));
        rms[swell].fill(raised_rms(db));
        rms
    }

    #[test]
    fn pause_quiet_bridges_only_short_interior_swells() {
        let interior = (1..=6).map(|n| (40..40 + n, 13.0, n <= 5));
        for (swell, db, quiet) in interior.chain([
            (0..2, 13.0, false),
            (98..100, 13.0, false),
            (40..41, 18.5, false),
        ]) {
            let rms = room_tone_with_swell(swell.clone(), db);
            let mut expected = vec![true; rms.len()];
            expected[swell].fill(quiet);
            assert_eq!(pause_quiet_channels_mask(&[&rms], 5), Some(expected));
        }
    }

    #[test]
    fn pause_quiet_closes_combined_channel_coverage_and_keeps_loud_stereo() {
        let mut left = room_tone_with_swell(40..41, 13.0);
        let mut right = room_tone_with_swell(41..42, 13.0);
        let tone = [0.002_f32, -0.002];
        left[70] = window_rms(&tone, 1, tone.len())[0];
        right[70] = window_rms(&tone.map(|sample| -sample), 1, tone.len())[0];
        let mut expected = vec![true; left.len()];
        expected[70] = false;
        assert_eq!(
            pause_quiet_channels_mask(&[&left, &right], 5),
            Some(expected)
        );

        let left = room_tone_with_swell(40..43, 13.0);
        let right = room_tone_with_swell(43..46, 13.0);
        let mut expected = vec![true; left.len()];
        expected[40..46].fill(false);
        assert_eq!(
            pause_quiet_channels_mask(&[&left, &right], 5),
            Some(expected)
        );
    }

    #[test]
    fn pause_quiet_stays_continuous_through_room_tone_fluctuations() {
        let rms = [0.00012, 0.00034, 0.00030, 0.00010, 0.00032].repeat(20);
        let levels = levels_db(rms.clone());
        let (_, cutoff) = quiet_cutoff_db(&levels).unwrap();
        assert!(levels.as_chunks::<5>().0.iter().all(|chunk| {
            chunk.iter().any(|level| *level < cutoff) && chunk.iter().any(|level| *level >= cutoff)
        }));
        let mask = pause_quiet_channels_mask(&[&rms], 5).unwrap();
        assert_eq!(mask, vec![true; rms.len()]);
    }

    #[test]
    fn pause_quiet_excludes_a_twenty_millisecond_spike() {
        let mut rms = vec![0.0002; 100];
        rms[47] = 0.002;
        rms[73] = 0.0002 * 10.0_f32.powf(18.5 / 20.0);
        let mask = pause_quiet_channels_mask(&[&rms], 5).unwrap();
        let mut expected = vec![true; rms.len()];
        expected[47] = false;
        expected[73] = false;
        assert_eq!(mask, expected);
    }

    #[test]
    fn pause_quiet_matches_exact_digital_silence() {
        let mut rms = vec![0.1; 53];
        rms[7..24].fill(0.0);
        rms[37..].fill(0.0);
        let mask = pause_quiet_channels_mask(&[&rms], 5).unwrap();
        let expected: Vec<_> = rms.iter().map(|&rms| rms == 0.0).collect();
        assert_eq!(mask, expected);
    }

    #[test]
    fn pause_quiet_keeps_low_energy_detail_after_a_loud_prefix() {
        let mut rms = vec![1.0; 200];
        rms.extend([1e-9; 50]);
        rms.extend([5e-9; 15]);
        rms.extend([1e-9; 50]);
        rms.extend([0.0; 10]);

        let mask = pause_quiet_channels_mask(&[&rms], 5).unwrap();
        assert!(mask[..200].iter().all(|&quiet| !quiet));
        assert!(mask[200..250].iter().all(|&quiet| quiet));
        assert!(mask[254..261].iter().all(|&quiet| !quiet));
        assert!(mask[265..].iter().all(|&quiet| quiet));
    }

    #[test]
    fn pause_quiet_accepts_short_recordings() {
        assert_eq!(pause_quiet_channels_mask(&[&[]], 5), None);
        assert_eq!(pause_quiet_channels_mask(&[&[0.0]], 0), None);
        assert_eq!(pause_quiet_channels_mask(&[], 5), None);
        assert_eq!(pause_quiet_channels_mask(&[&[], &[0.0]], 5), None);
        assert_eq!(pause_quiet_channels_mask(&[&[0.0], &[]], 5), None);
        assert_eq!(pause_quiet_channels_mask(&[&[0.0], &[0.0; 2]], 5), None);
        for n in 1..5 {
            let mask = pause_quiet_channels_mask(&[&vec![0.0; n]], 5).unwrap();
            assert_eq!(mask, vec![true; n]);
        }
    }
}
