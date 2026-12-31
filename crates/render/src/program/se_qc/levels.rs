use otohane_dsp::loudness::{energy_to_lufs, lufs_to_energy, LoudnessBlock};
use serde::{Deserialize, Serialize};

use super::{HOP, OUTPUT_RATE};

const MIN_MEDIAN_WINDOWS: usize = 5;
const QUIET_ALONE_MEDIAN_LU: f64 = -41.0;
const QUIET_ALONE_SHORT_LU: f64 = -44.0;
const SOURCE_ACTIVITY_LU: f64 = QUIET_ALONE_MEDIAN_LU;
const LONG_BURIED_FRAMES: i64 = OUTPUT_RATE as i64;
pub(super) const ACTIVE_FLOOR_LUFS: f64 = -65.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RatioBasis {
    Median,
    ShortEnergy,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
pub struct LoudnessRatio {
    pub basis: RatioBasis,
    pub windows: usize,
    pub lu: f64,
}

#[derive(Debug, PartialEq, Deserialize, Serialize)]
pub struct LevelMetrics {
    pub eligible_windows: usize,
    /// Older archives may lack isolated PCM for partially overlapping placements.
    pub assessed_windows: usize,
    pub active_windows: usize,
    pub activity_ratio: f64,
    pub expected_active_windows: usize,
    pub assessed_expected_windows: usize,
    pub expected_activity_ratio: Option<f64>,
    pub inactive_windows: usize,
    pub buried_windows: usize,
    pub longest_buried_ms: f64,
    pub voice_reference_lufs: Option<f64>,
    pub activity_gate_lufs: Option<f64>,
    pub with_voice_windows: usize,
    pub without_voice_windows: usize,
    pub digital_zero: Option<bool>,
    pub with_voice: Option<LoudnessRatio>,
    pub without_voice: Option<LoudnessRatio>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_voice_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_voice_diff_lu: Option<f64>,
}

pub(super) struct Assessment {
    pub metric: LevelMetrics,
    pub findings: Vec<(&'static str, String)>,
}

pub(super) struct VoiceLevels {
    pub reference: Option<f64>,
    pub local: Option<f64>,
    pub limit_lu: f64,
}
pub(super) struct Window {
    pub span: [i64; 2],
    pub source: f64,
    pub rendered: Option<f64>,
    pub speech: Option<f64>,
}

pub(super) fn active_lufs(energies: impl IntoIterator<Item = f64>) -> Option<f64> {
    let floor = lufs_to_energy(ACTIVE_FLOOR_LUFS);
    let values: Vec<_> = energies
        .into_iter()
        .filter(|&energy| energy > floor)
        .map(energy_to_lufs)
        .collect();
    (!values.is_empty()).then(|| median(values))
}

pub(super) fn voice_reference(blocks: &[LoudnessBlock]) -> Option<f64> {
    let mean_above = |threshold| {
        let (sum, count) = blocks
            .iter()
            .map(|block| block.weighted_energy)
            .filter(|&energy| energy > threshold)
            .fold((0.0, 0usize), |(sum, count), energy| {
                (sum + energy, count + 1)
            });
        (count > 0).then(|| sum / count as f64)
    };
    mean_above(mean_above(0.0)? / 10.0).map(energy_to_lufs)
}

pub(super) fn assess(
    windows: &[Window],
    span: [i64; 2],
    voice: VoiceLevels,
    digital_zero: Option<bool>,
    playback: otohane_plan::se::Playback,
    event: bool,
) -> Assessment {
    let VoiceLevels {
        reference: voice_reference,
        local,
        limit_lu: limit,
    } = voice;
    let repeat = playback == otohane_plan::se::Playback::Repeat;
    let activity_gate_lufs = voice_reference.map(|voice| {
        voice
            + if event {
                QUIET_ALONE_SHORT_LU
            } else {
                QUIET_ALONE_MEDIAN_LU
            }
    });
    let activity_gate = activity_gate_lufs.map_or(0.0, lufs_to_energy);
    let source_gate = windows
        .iter()
        .map(|window| window.source)
        .fold(0.0, f64::max)
        * 10_f64.powf(SOURCE_ACTIVITY_LU / 10.0);
    let mut expected = 0;
    let mut assessed_expected = 0;
    let mut assessed = 0;
    let mut active = 0;
    let mut buried = 0;
    let mut longest = 0;
    let mut run = 0;
    let mut last_end = None;
    let mut with = Vec::new();
    let mut without = Vec::new();
    let mut active_without = 0;
    for window in windows {
        let expect_sound = window.source > 0.0 && window.source >= source_gate;
        expected += usize::from(expect_sound);
        let Some(se) = window.rendered else {
            last_end = None;
            continue;
        };
        assessed += 1;
        assessed_expected += usize::from(expect_sound);
        let audible = digital_zero != Some(true) && se > 0.0 && se >= activity_gate;
        active += usize::from(audible);
        if expect_sound && !audible {
            buried += 1;
            let [start, end] = window.span;
            let middle = start + (end - start) / 2;
            let [from, to] = if event {
                span
            } else {
                [
                    (middle - HOP / 2).max(span[0]),
                    (middle + HOP / 2).min(span[1]),
                ]
            };
            run = if last_end == Some(from) { run } else { 0 } + (to - from);
            longest = longest.max(run);
            last_end = Some(to);
        } else {
            last_end = None;
        }
        if let Some(voice) = window.speech {
            if audible {
                with.push((se, voice));
            }
        } else {
            active_without += usize::from(audible);
            if expect_sound || audible {
                without.push(se);
            }
        }
    }
    let expected_activity_ratio = (assessed_expected > 0)
        .then(|| (assessed_expected - buried) as f64 / assessed_expected as f64);
    let mut metric = LevelMetrics {
        eligible_windows: windows.len(),
        assessed_windows: assessed,
        active_windows: active,
        activity_ratio: active as f64 / assessed as f64,
        expected_active_windows: expected,
        assessed_expected_windows: assessed_expected,
        expected_activity_ratio,
        inactive_windows: assessed - active,
        buried_windows: buried,
        longest_buried_ms: longest as f64 * 1000.0 / f64::from(OUTPUT_RATE),
        voice_reference_lufs: voice_reference,
        activity_gate_lufs,
        with_voice_windows: with.len(),
        without_voice_windows: active_without,
        digital_zero,
        with_voice: None,
        without_voice: None,
        local_voice_lufs: None,
        local_voice_diff_lu: None,
    };
    let mut findings = Vec::new();
    if digital_zero == Some(true) || active == 0 {
        let reason = if digital_zero == Some(true) {
            "全チャンネルの配置 PCM が完全に零です"
        } else {
            "配置に帰属する測定窓に相対ゲート以上の SE がありません"
        };
        findings.push(("se_silent", reason.into()));
    } else {
        let short = with.len() < MIN_MEDIAN_WINDOWS && active_without < MIN_MEDIAN_WINDOWS;
        metric.with_voice = ratio(
            with.len(),
            short,
            || {
                10.0 * (with.iter().map(|(se, _)| se).sum::<f64>()
                    / with.iter().map(|(_, voice)| voice).sum::<f64>())
                .log10()
            },
            || {
                median(
                    with.iter()
                        .map(|(se, voice)| energy_to_lufs(*se) - energy_to_lufs(*voice))
                        .collect(),
                )
            },
        );
        metric.without_voice = voice_reference.and_then(|voice| {
            let count = without.len();
            ratio(
                count,
                true,
                || finite_lufs(without.iter().sum::<f64>() / count as f64, voice) - voice,
                || {
                    median(
                        without
                            .iter()
                            .copied()
                            .map(|power| finite_lufs(power, voice))
                            .collect(),
                    ) - voice
                },
            )
        });
        let continuity_buried = repeat
            && (longest >= LONG_BURIED_FRAMES
                || (assessed_expected >= MIN_MEDIAN_WINDOWS
                    && buried >= assessed_expected - buried));
        if continuity_buried {
            findings.push((
            "se_buried",
            format!(
                "原素材が有音の測定窓 {assessed_expected} 個のうち {buried} 個で SE が相対ゲート未満です（最長 {:.1} 秒）",
                longest as f64 / f64::from(OUTPUT_RATE)
            ),
        ));
        }
        if let Some(value) = &metric.with_voice {
            let (min, max) = match value.basis {
                RatioBasis::Median => (-32.0, 2.0),
                RatioBasis::ShortEnergy => (-49.0, 6.0),
            };
            if value.lu > max {
                findings.push((
                    "se_masks_voice",
                    format!("同時刻の声より SE が {:.1} LU 大きいです", value.lu),
                ));
            } else if value.lu < min
                && !continuity_buried
                && (repeat || with.len() >= active_without)
            {
                findings.push((
                    "se_buried",
                    format!("同時刻の声より SE が {:.1} LU 小さいです", -value.lu),
                ));
            }
        }
        if let Some(value) = &metric.without_voice {
            let threshold = match value.basis {
                RatioBasis::Median => QUIET_ALONE_MEDIAN_LU,
                RatioBasis::ShortEnergy => QUIET_ALONE_SHORT_LU,
            };
            if value.lu < threshold {
                findings.push((
                    "se_quiet_alone",
                    format!(
                        "声の基準ラウドネスより SE が {:.1} LU 小さいです",
                        -value.lu
                    ),
                ));
            }
        }
    }
    metric.local_voice_lufs = local;
    if let Some(voice) = local.filter(|_| metric.digital_zero != Some(true)) {
        let energies = windows.iter().filter_map(|window| window.rendered);
        let difference = active_lufs(energies).map(|se| se - voice);
        metric.local_voice_diff_lu = difference;
        if let Some(lu) = difference.filter(|&lu| lu > limit) {
            findings.push((
                "se_too_loud_for_local_voice",
                format!("近傍の有音声（{voice:.1} LUFS）より SE が {lu:.1} LU 大きいです"),
            ));
        }
    }
    Assessment { metric, findings }
}

fn finite_lufs(energy: f64, reference: f64) -> f64 {
    energy_to_lufs(energy).max(reference - 100.0)
}

fn ratio(
    windows: usize,
    short: bool,
    short_lu: impl FnOnce() -> f64,
    median_lu: impl FnOnce() -> f64,
) -> Option<LoudnessRatio> {
    let (basis, lu) = if windows >= MIN_MEDIAN_WINDOWS {
        (RatioBasis::Median, median_lu())
    } else if windows > 0 && short {
        (RatioBasis::ShortEnergy, short_lu())
    } else {
        return None;
    };
    Some(LoudnessRatio {
        basis,
        windows,
        lu: (10.0 * lu).round() / 10.0,
    })
}

fn median(mut values: Vec<f64>) -> f64 {
    values.sort_by(f64::total_cmp);
    let midpoint = values.len() / 2;
    if values.len().is_multiple_of(2) {
        let lower = values[midpoint - 1];
        lower + (values[midpoint] - lower) * 0.5
    } else {
        values[midpoint]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows(count: i64, se_lufs: f64, voice_lufs: Option<f64>) -> Vec<Window> {
        (0..count)
            .map(|i| Window {
                span: [i * HOP, i * HOP + 4 * HOP],
                source: lufs_to_energy(-40.0),
                rendered: Some(lufs_to_energy(se_lufs)),
                speech: voice_lufs.map(lufs_to_energy),
            })
            .collect()
    }

    #[test]
    fn local_voice_check_uses_audible_se_even_without_simultaneous_voice() {
        for (se, local, expected) in [
            (-38.0, Some(-54.0), true),
            (-48.0, Some(-54.0), false),
            (-53.0, Some(-54.0), false),
            (-72.0, Some(-54.0), false),
            (-38.0, None, false),
        ] {
            let observations = windows(8, se, None);
            let assessment = assess(
                &observations,
                [0, 11 * HOP],
                VoiceLevels {
                    reference: Some(-24.0),
                    local,
                    limit_lu: otohane_foundation::config::QcParams::default().local_voice_diff_lu,
                },
                Some(false),
                otohane_plan::se::Playback::Once,
                false,
            );
            assert_eq!(assessment.metric.local_voice_lufs, local);
            assert_eq!(
                assessment.metric.local_voice_diff_lu,
                local
                    .filter(|_| se > ACTIVE_FLOOR_LUFS)
                    .map(|voice| se - voice),
            );
            assert_eq!(
                assessment
                    .findings
                    .iter()
                    .any(|&(code, _)| { code == "se_too_loud_for_local_voice" }),
                expected
            );
            assert!(assessment.metric.with_voice.is_none());
            let custom = assess(
                &observations,
                [0, 11 * HOP],
                VoiceLevels {
                    reference: Some(-24.),
                    local,
                    limit_lu: 18.0,
                },
                Some(false),
                otohane_plan::se::Playback::Once,
                false,
            );
            assert!(!custom
                .findings
                .iter()
                .any(|(code, _)| *code == "se_too_loud_for_local_voice"));
        }
    }

    #[test]
    fn calibrated_se_masks_voice_flags_overpowering_se_and_allows_balanced_se() {
        for (count, difference, basis, masks) in [
            (6, 4.2, RatioBasis::Median, true),
            (6, 2.0, RatioBasis::Median, false),
            (2, 10.3, RatioBasis::ShortEnergy, true),
            (2, 6.0, RatioBasis::ShortEnergy, false),
            (6, -3.0, RatioBasis::Median, false),
        ] {
            let observations = windows(count, -36.0 + difference, Some(-36.0));
            let res = assess(
                &observations,
                [0, 10 * HOP],
                VoiceLevels {
                    reference: Some(-36.0),
                    local: None,
                    limit_lu: otohane_foundation::config::QcParams::default().local_voice_diff_lu,
                },
                Some(false),
                otohane_plan::se::Playback::Once,
                false,
            );
            assert_eq!(res.metric.with_voice.unwrap().basis, basis);
            assert_eq!(
                res.findings
                    .iter()
                    .any(|(code, _)| *code == "se_masks_voice"),
                masks
            );
        }
    }

    #[test]
    fn continuity_counts_expected_sound_and_survives_common_gain() {
        let mut metrics = Vec::new();
        for gain in [17.7, 21.2] {
            let mut observations = windows(30, gain - 94.0, None);
            for (index, window) in observations.iter_mut().enumerate() {
                if index < 5 {
                    window.rendered = Some(lufs_to_energy(gain - 86.0));
                }
                if index == 15 {
                    window.source = 0.0;
                }
            }
            let reference = voice_reference(&[LoudnessBlock {
                start_frame: 0,
                end_frame: 19200,
                weighted_energy: lufs_to_energy(gain - 50.0),
            }]);
            let res = assess(
                &observations,
                [0, 34 * HOP],
                VoiceLevels {
                    reference,
                    local: None,
                    limit_lu: otohane_foundation::config::QcParams::default().local_voice_diff_lu,
                },
                Some(false),
                otohane_plan::se::Playback::Repeat,
                false,
            );
            assert_eq!(res.metric.active_windows, 5);
            assert_eq!(res.metric.expected_active_windows, 29);
            assert_eq!(res.metric.buried_windows, 24);
            assert_eq!(res.metric.longest_buried_ms, 1400.0);
            assert!(res.findings.iter().any(|(code, _)| *code == "se_buried"));
            assert!(res
                .findings
                .iter()
                .any(|(code, _)| *code == "se_quiet_alone"));
            metrics.push(res.metric.expected_activity_ratio);
        }
        assert_eq!(metrics[0], metrics[1]);
    }

    #[test]
    fn a_one_shot_heard_primarily_between_lines_is_not_buried_by_a_brief_overlap() {
        let mut observations = windows(26, -60.0, None);
        for window in &mut observations[..6] {
            window.speech = Some(lufs_to_energy(-25.0));
        }
        let check = |observations: &[Window]| {
            assess(
                observations,
                [0, 30 * HOP],
                VoiceLevels {
                    reference: Some(-39.0),
                    local: None,
                    limit_lu: otohane_foundation::config::QcParams::default().local_voice_diff_lu,
                },
                Some(false),
                otohane_plan::se::Playback::Once,
                false,
            )
        };
        let result = check(&observations);
        assert_eq!(result.metric.with_voice.unwrap().lu, -35.0);
        assert_eq!(result.metric.without_voice.unwrap().lu, -21.0);
        assert!(result.findings.is_empty());
        assert!(check(&observations[..6])
            .findings
            .iter()
            .any(|(code, _)| *code == "se_buried"));
    }
}
