use crate::commands::util::InvalidResultExt;
use crate::pass::invalid;
use otohane_io::se_recipe_length as recipes;
use otohane_io::{
    script::{CueMode, Line},
    se::{Asset, Binding, Layer as InputLayer, Material, Seconds},
    se_vocabulary::Vocabulary,
    work::PreparedTrack,
};
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId},
    interval::AssetRange,
    se::{resampled_length, GainDb, Pan, SeAsset, SePlacementId},
    se_plan::Layer,
    snapshot::ContentHash,
    time::{Clock, SampleRate},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub(super) struct GainAdjustments<'a> {
    pub(super) track_name: String,
    pub(super) placements: BTreeMap<SePlacementId, GainDb>,
    pub(super) by_label: &'a BTreeMap<String, GainDb>,
    pub(super) unused_labels: BTreeSet<String>,
}

impl<'a> GainAdjustments<'a> {
    pub(super) fn new(track: &'a PreparedTrack) -> Self {
        Self {
            track_name: track
                .snapshot
                .source_binding()
                .track_id()
                .as_str()
                .to_owned(),
            placements: track.se_gain_adjustments.clone(),
            by_label: &track.se_label_gain_adjustments,
            unused_labels: track.se_label_gain_adjustments.keys().cloned().collect(),
        }
    }

    pub(super) fn needs_layer_validation(&self, label: &str) -> bool {
        !self.placements.is_empty() || self.by_label.contains_key(label)
    }

    pub(super) fn apply_to_layers(&mut self, label: &str, layers: &mut [Layer]) -> io::Result<()> {
        let label_gain = self.by_label.get(label).copied();
        for layer in layers.iter_mut() {
            let adjustment = self.placements.remove(&layer.id).or(label_gain);
            if let Some(adjustment) = adjustment {
                layer.gain = GainDb::new(layer.gain.db() + adjustment.db()).map_err(|error| {
                    invalid(format!(
                        "track {}: SE gain adjustment for {} ({label:?}): {error}",
                        self.track_name,
                        layer.id.as_str()
                    ))
                })?;
            }
        }
        if !layers.is_empty() {
            self.unused_labels.remove(label);
        }
        Ok(())
    }

    pub(super) fn finish(&self) -> io::Result<()> {
        validate_gain_adjustments(&self.placements)?;
        if let Some(label) = self.unused_labels.first() {
            use otohane_io::work::{SeLabelGainError, SeLabelGainErrorKind};

            return Err(SeLabelGainError {
                track: self.track_name.clone(),
                label: label.clone(),
                kind: SeLabelGainErrorKind::UnusedLabel,
            }
            .into_io_error());
        }
        Ok(())
    }
}

fn verify_se_asset<'a>(
    verified: &mut std::collections::BTreeSet<&'a str>,
    label: &str,
    continuous: bool,
    asset: &'a Asset,
) -> io::Result<()> {
    if verified.insert(asset.id.as_str())
        && otohane_io::snapshot::hash_path(&asset.path)?.to_hex() != asset.sha256
    {
        let kind = if continuous { "継続SE" } else { "SE" };
        return Err(invalid(format!(
            "{kind}「{label}」: 検査後に素材が変わりました"
        )));
    }
    Ok(())
}

pub(super) fn validated_binding<'a>(
    labels: &'a otohane_io::se::Labels,
    label: &str,
    mode: &CueMode,
    verified_assets: &mut std::collections::BTreeSet<&'a str>,
) -> io::Result<&'a Binding> {
    let binding = labels
        .bindings
        .get(label)
        .ok_or_else(|| invalid(format!("unbound SE label {label}")))?;
    match &binding.material {
        Material::Asset(input) => {
            verify_se_asset(
                verified_assets,
                label,
                *mode == CueMode::Start,
                &input.asset,
            )?;
        }
        Material::Patterns(patterns) => {
            if *mode == CueMode::Start {
                return Err(invalid("continuous SE requires a single source asset"));
            }
            for input in patterns.iter().flatten() {
                verify_se_asset(verified_assets, label, false, &input.asset)?;
            }
        }
    }
    Ok(binding)
}

pub(super) fn frames(seconds: Option<&Seconds>, rate: SampleRate) -> io::Result<i64> {
    i64::try_from(
        seconds
            .map(|seconds| seconds.to_frame(rate.hz()))
            .transpose()?
            .unwrap_or(0),
    )
    .or_invalid()
}

pub(super) fn select_layers(
    line: &Line,
    label: &str,
    binding: &Binding,
    rate: SampleRate,
    assets: &mut BTreeMap<String, SeAsset>,
    vocabulary: &Vocabulary,
    adjustments: &mut GainAdjustments<'_>,
) -> io::Result<Vec<Layer>> {
    let mut layers = match &binding.material {
        Material::Asset(input) => Ok(vec![layer(line, 0, input, 0, assets, vocabulary)?]),
        Material::Patterns(patterns) => {
            let candidates = patterns
                .iter()
                .map(|pattern| program_layers(pattern, rate))
                .collect::<io::Result<Vec<_>>>()?;
            let duration =
                |seconds: Option<&Seconds>| seconds.map(|s| frames(Some(s), rate)).transpose();
            let target = duration(binding.default_length_s.as_ref())?;
            let gap = duration(binding.repeat_gap_s.as_ref())?;
            let (chosen, fitted) =
                recipes::fit_recipe(&candidates, target, gap, rate.hz(), &line.id)?;
            let pattern = patterns
                .get(chosen)
                .ok_or_else(|| invalid("selected SE pattern is missing"))?;
            fitted
                .iter()
                .enumerate()
                .map(|(index, &(source, offset))| {
                    let source = pattern
                        .get(source)
                        .ok_or_else(|| invalid("SE pattern layer is missing"))?;
                    layer(line, index, source, offset, assets, vocabulary)
                })
                .collect::<io::Result<Vec<_>>>()
        }
    }?;
    adjustments.apply_to_layers(label, &mut layers)?;
    Ok(layers)
}

fn validate_gain_adjustments(adjustments: &BTreeMap<SePlacementId, GainDb>) -> io::Result<()> {
    if let Some((placement, _)) = adjustments.first_key_value() {
        return Err(invalid(format!(
            "SE gain adjustment names an unknown placement: {}",
            placement.as_str()
        )));
    }
    Ok(())
}

fn program_layers(
    layers: &[InputLayer],
    rate: SampleRate,
) -> io::Result<Vec<recipes::LayerFrames>> {
    layers
        .iter()
        .enumerate()
        .map(|(index, input)| {
            let length = asset_program_frames(input, rate)?;
            Ok(recipes::LayerFrames::new(
                input.at_s.to_frame(rate.hz())?,
                length,
                index,
            ))
        })
        .collect()
}

fn layer(
    line: &Line,
    index: usize,
    input: &InputLayer,
    offset: i64,
    assets: &mut BTreeMap<String, SeAsset>,
    vocabulary: &Vocabulary,
) -> io::Result<Layer> {
    let bound = &input.asset;
    let asset = if let Some(asset) = assets.get(&bound.id) {
        asset.clone()
    } else {
        let asset = se_asset(bound, assets.len() as u64 + 1)?;
        assets.insert(bound.id.clone(), asset.clone());
        asset
    };
    let from = i64::try_from(input.start).or_invalid()?;
    let to = i64::try_from(input.end).or_invalid()?;
    let hash = ContentHash::parse_hex(&bound.sha256).or_invalid()?;
    Ok(Layer {
        id: SePlacementId::new(format!("se:{}:{index}", line.id)).or_invalid()?,
        source: AssetRange::from_values(asset.clock(), from, to).or_invalid()?,
        vocabulary: vocabulary.entries(&asset, hash)?,
        asset,
        semantic_offset: 0,
        layer_offset: offset,
        gain: GainDb::new(input.gain_db.unwrap_or(0.0)).or_invalid()?,
        pan: Pan::center(),
        content_hash: Some(hash),
    })
}

fn se_asset(asset: &Asset, id: u64) -> io::Result<SeAsset> {
    let rate = SampleRate::new(asset.rate).or_invalid()?;
    let clock = Clock::new(id, rate).or_invalid()?;
    let channels = match asset.channels {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        _ => return Err(invalid("SE requires mono or stereo audio")),
    };
    let media = MediaAsset::new(
        MediaId::new(asset.id.clone()).or_invalid()?,
        rate,
        i64::try_from(asset.frames).or_invalid()?,
        channels,
    )
    .or_invalid()?;
    SeAsset::new(clock, media).or_invalid()
}

pub(super) fn override_frames(seconds: f64, rate: SampleRate) -> io::Result<i64> {
    let count = (seconds * f64::from(rate.hz())).round();
    if !count.is_finite() || count < 0.0 || count >= i64::MAX as f64 {
        return Err(invalid("gap_override_s exceeds the timeline frame range"));
    }
    Ok(count as i64)
}

pub(super) fn asset_program_frames(input: &InputLayer, rate: SampleRate) -> io::Result<i64> {
    let source_rate = SampleRate::new(input.asset.rate).or_invalid()?;
    let frames = input
        .end
        .checked_sub(input.start)
        .ok_or_else(|| invalid("inverted SE layer source range"))?;
    resampled_length(i64::try_from(frames).or_invalid()?, source_rate, rate).or_invalid()
}
