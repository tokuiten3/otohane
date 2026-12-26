mod cache;
mod labels;
pub mod library;
mod time;
pub(crate) use cache::inspect_loop_cached;
pub use cache::SePreparationCache;
pub(crate) use labels::{build_settings_hash, hash_analysis_labels};
pub use labels::{load_catalog, CatalogEntry};
pub use time::seconds_to_frame;

use crate::{
    audio::{AudioInfo, VerifiedFileStamp},
    invalid,
};
use otohane_plan::{
    gain_plan::{vocabulary_word_gain, VOCABULARY_REFERENCE_LUFS},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone)]
pub(crate) struct VerifiedSeAsset {
    pub(crate) asset: Asset,
    pub(crate) info: AudioInfo,
    pub(crate) stamp: VerifiedFileStamp,
}

#[derive(Debug, Clone)]
pub struct Asset {
    pub id: String,
    pub category_id: Option<String>,
    pub path: PathBuf,
    pub sha256: String,
    pub rate: u32,
    pub channels: u32,
    pub frames: u64,
}
#[derive(Debug, Clone)]
pub struct Layer {
    pub asset: Asset,
    pub start: u64,
    pub end: u64,
    pub at_s: Seconds,
    pub gain_db: Option<f64>,
}

#[derive(Debug, Clone)]
pub enum Material {
    Asset(Layer),
    Patterns(Vec<Vec<Layer>>),
}
impl Material {
    fn layers(&self) -> impl Iterator<Item = &Layer> {
        let (asset, patterns) = match self {
            Self::Asset(layer) => (Some(layer), &[][..]),
            Self::Patterns(patterns) => (None, patterns.as_slice()),
        };
        asset.into_iter().chain(patterns.iter().flatten())
    }
}
#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(untagged)]
pub enum SpatialRole {
    Named(SpatialName),
    Fixed {
        fixed: f64,
    },
    #[default]
    Center,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpatialName {
    Center,
    FollowActor,
}
impl SpatialRole {
    pub fn pan(&self, angle: Option<f64>) -> f64 {
        match self {
            Self::Fixed { fixed } => *fixed,
            Self::Named(SpatialName::FollowActor) => {
                let value = angle.unwrap_or(0.0).to_radians().sin();
                [-0.75_f64, -0.35, 0.0, 0.35, 0.75]
                    .into_iter()
                    .min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()))
                    .unwrap_or(0.0)
            }
            _ => 0.0,
        }
    }
}
#[derive(Debug, Clone)]
pub struct Binding {
    pub physical: BTreeMap<String, String>,
    pub spatial_role: SpatialRole,
    pub material: Material,
    pub gain_db: Option<f64>,
    pub vocabulary_gain_db: Option<f64>,
    pub vocabulary_reference_lufs: Option<f64>,
    pub after_voice_gap_s: Option<Seconds>,
    pub after_se_gap_s: Option<Seconds>,
    pub end_post_roll_s: Option<Seconds>,
    pub default_length_s: Option<Seconds>,
    pub repeat_gap_s: Option<Seconds>,
    pub spans_performed_sound: bool,
}
impl Binding {
    pub fn word_gain_db(&self, voice_median_lufs: f64) -> io::Result<Option<f64>> {
        match self.vocabulary_gain_db {
            Some(db) => vocabulary_word_gain(
                db,
                voice_median_lufs,
                self.vocabulary_reference_lufs
                    .unwrap_or(VOCABULARY_REFERENCE_LUFS),
            )
            .map(Some)
            .map_err(invalid),
            None => Ok(self.gain_db),
        }
    }
}
#[derive(Debug, Clone)]
pub struct Labels {
    pub sha256: String,
    pub bindings: BTreeMap<String, Binding>,
    build_binding_hashes: BTreeMap<String, ContentHash>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seconds {
    spelling: String,
    value: time::DecimalSeconds,
}

impl Seconds {
    fn parse(spelling: String) -> io::Result<Self> {
        let value = time::DecimalSeconds::parse(&spelling)?;
        Ok(Self { spelling, value })
    }

    pub fn as_str(&self) -> &str {
        &self.spelling
    }

    pub fn to_frame(&self, rate: u32) -> io::Result<u64> {
        self.value.rounded_frame(rate, None)
    }
}

pub(crate) fn label(s: &str) -> String {
    s.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
impl Labels {
    pub(crate) fn assets(&self) -> impl Iterator<Item = &Asset> {
        self.bindings
            .values()
            .flat_map(|binding| binding.material.layers())
            .map(|layer| &layer.asset)
    }
}

pub fn se_track_use_name<'a>(
    category: &'a str,
    config: &'a otohane_foundation::config::ProjectConfig,
) -> &'a str {
    if let Some(label) = config.settings.se_category_labels.get(category) {
        return label;
    }
    match category {
        "ambiguous.generic_sound" => "用途未確定",
        "ambient.environment_or_crowd" => "環境音・ざわめき",
        "body_contact.hug_or_close_contact" => "ハグ・密着",
        "device.phone_or_notification" => "スマホ・通知",
        "movement_object.bed_or_surface" => "ベッド・寝具",
        "movement_object.body_movement" => "体の動き",
        "movement_object.clothes_rustle_or_dress" => "衣擦れ・着替え",
        "movement_object.door_or_entry" => "ドア・出入り",
        "movement_object.furniture_or_tool" => "家具・小物",
        _ => category,
    }
}
