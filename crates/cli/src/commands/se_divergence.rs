use std::{collections::BTreeMap, fmt::Display};

use otohane_render::program::{LoudnessRatio, RatioBasis};
use serde::Serialize;

use crate::pass::{PublishedSeLevel, SePlayback};

const CODE: &str = "se_cross_track_divergence";
const MIN_DIVERGENCE_LU: f64 = 6.0;

#[derive(Serialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "value")]
enum Match {
    Label(String),
    AssetId(String),
}

#[derive(Serialize)]
pub(super) struct Finding {
    code: &'static str,
    severity: &'static str,
    playback: SePlayback,
    compared_metric: &'static str,
    spread_lu: f64,
    matched_by: Vec<Match>,
    placements: Vec<PublishedSeLevel>,
}

#[cfg(test)]
fn find(levels: &[PublishedSeLevel]) -> Vec<Finding> {
    find_with_limit(levels, None)
}

pub(super) fn find_with_limit(levels: &[PublishedSeLevel], limit: Option<f64>) -> Vec<Finding> {
    let mut by_label = BTreeMap::<_, Vec<_>>::new();
    let mut by_asset = BTreeMap::<_, Vec<_>>::new();
    for (index, row) in levels.iter().enumerate() {
        if let Some(label) = &row.label {
            by_label
                .entry((row.playback, label))
                .or_default()
                .push(index);
        }
        by_asset
            .entry((row.playback, &row.asset_id))
            .or_default()
            .push(index);
    }
    let groups = by_label
        .into_iter()
        .map(|((kind, name), rows)| (kind, Match::Label(name.clone()), rows))
        .chain(
            by_asset
                .into_iter()
                .map(|((kind, name), rows)| (kind, Match::AssetId(name.clone()), rows)),
        );
    let mut findings = BTreeMap::<Vec<usize>, Finding>::new();
    for (playback, match_key, indices) in groups {
        if let Some(finding) = findings.get_mut(&indices) {
            finding.matched_by.push(match_key);
            continue;
        }
        let rows = || indices.iter().map(|&index| &levels[index]);
        // Published ratios are measured to 0.1 LU.
        let Some(spread_lu) = cross_track_spread(rows())
            .map(|lu| (10.0 * lu).round() / 10.0)
            .filter(|&lu| lu >= limit.unwrap_or(MIN_DIVERGENCE_LU))
        else {
            continue;
        };
        findings.insert(
            indices.clone(),
            Finding {
                code: CODE,
                severity: "review",
                playback,
                compared_metric: match playback {
                    SePlayback::Once => "without_voice",
                    SePlayback::Repeat => "with_voice_median",
                },
                spread_lu,
                matched_by: vec![match_key],
                placements: rows().cloned().collect(),
            },
        );
    }
    findings.into_values().collect()
}

fn cross_track_spread<'a>(rows: impl Iterator<Item = &'a PublishedSeLevel>) -> Option<f64> {
    let mut readings: Vec<_> = rows
        .filter_map(|row| {
            let ratio = match row.playback {
                SePlayback::Once => row.ratios.without_voice.as_ref(),
                SePlayback::Repeat => row
                    .ratios
                    .with_voice
                    .as_ref()
                    .filter(|ratio| ratio.basis == RatioBasis::Median),
            }?;
            Some((row.track.as_str(), ratio.lu))
        })
        .collect();
    readings.sort_by(|(_, left), (_, right)| left.total_cmp(right));
    let &(low_track, low) = readings.first()?;
    let &(high_track, high) = readings.last()?;
    // If both extremes are from one track, one end of the largest valid
    // comparison must still be an extreme from that track.
    if low_track != high_track {
        return Some(high - low);
    }
    let others = || readings.iter().filter(|&&(track, _)| track != low_track);
    let (_, first_other) = others().next()?;
    let (_, last_other) = others().next_back()?;
    Some((high - first_other).max(last_other - low))
}

impl Display for Finding {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            out,
            "{} 要確認 {} の差 {:.1} LU",
            self.code, self.compared_metric, self.spread_lu
        )?;
        for key in &self.matched_by {
            match key {
                Match::Label(label) => write!(out, " ラベル {label}")?,
                Match::AssetId(asset) => write!(out, " 素材 {asset}")?,
            }
        }
        let show = |value: Option<f64>| value.map_or("—".into(), |lu| format!("{lu:.1} LU"));
        let lu = |ratio: &Option<LoudnessRatio>| ratio.as_ref().map(|ratio| ratio.lu);
        for row in &self.placements {
            write!(
                out,
                "\n  {} {} with_voice {} / without_voice {} / local_voice_diff {}",
                row.track,
                row.placement_id,
                show(lu(&row.ratios.with_voice)),
                show(lu(&row.ratios.without_voice)),
                show(row.ratios.local_voice_diff_lu)
            )?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn level(
        track: &str,
        asset: &str,
        label: &str,
        playback: SePlayback,
        with: f64,
        without: f64,
    ) -> PublishedSeLevel {
        PublishedSeLevel {
            track: track.into(),
            placement_id: format!("{track}-{asset}"),
            playback,
            asset_id: asset.into(),
            label: Some(label.into()),
            ratios: serde_json::from_value(json!({
                "with_voice": {"basis": "median", "windows": 8, "lu": with},
                "without_voice": {"basis": "short_energy", "windows": 3, "lu": without},
            }))
            .unwrap(),
        }
    }

    #[test]
    fn oneshot_compares_solo_by_label_and_includes_both_ratios() {
        let mut rows = [
            level("A", "tap-1", "tap", SePlayback::Once, -12.0, -34.1),
            level("B", "tap-2", "tap", SePlayback::Once, -12.1, -28.1),
            level("B", "tap-1", "tap", SePlayback::Repeat, -50.0, -15.0),
        ];
        rows[0].ratios.local_voice_diff_lu = Some(-8.0);
        assert!(super::find_with_limit(&rows, Some(7.)).is_empty());
        let result = serde_json::to_value(find(&rows)).unwrap();
        assert_eq!(result.as_array().unwrap().len(), 1);
        let item = &result[0];
        assert_eq!(item["code"], CODE);
        assert_eq!(item["severity"], "review");
        assert_eq!(item["spread_lu"], 6.0);
        assert_eq!(item["compared_metric"], "without_voice");
        assert_eq!(
            item["matched_by"],
            json!([{"kind": "label", "value": "tap"}])
        );
        assert_eq!(item["placements"][0]["placement_id"], "A-tap-1");
        assert_eq!(item["placements"][0]["with_voice"]["lu"], -12.0);
        assert_eq!(item["placements"][0]["without_voice"]["lu"], -34.1);
        assert_eq!(item["placements"][0]["local_voice_diff_lu"], -8.0);
        rows[1].ratios.without_voice.as_mut().unwrap().lu = -28.2;
        assert!(find(&rows).is_empty());
    }

    #[test]
    fn repeat_compares_medians_across_tracks_even_when_assets_have_different_labels() {
        let mut rows = [
            level("A", "loop", "movement", SePlayback::Repeat, -20.0, -35.0),
            level("A", "loop", "movement", SePlayback::Repeat, -30.0, -36.0),
            level("B", "loop", "cloth", SePlayback::Repeat, -23.0, -12.0),
        ];
        assert!(find(&rows[..2]).is_empty());
        let result = find(&rows);
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].compared_metric, "with_voice_median");
        assert_eq!(result[0].spread_lu, 7.0);
        assert!(matches!(&result[0].matched_by[..], [Match::AssetId(asset)] if asset == "loop"));
        rows[2].ratios.with_voice.as_mut().unwrap().lu = -25.0;
        assert!(find(&rows).is_empty());
        rows[2].ratios.with_voice.as_mut().unwrap().lu = -5.0;
        rows[2].ratios.with_voice.as_mut().unwrap().basis = RatioBasis::ShortEnergy;
        assert!(find(&rows).is_empty());
    }
}
