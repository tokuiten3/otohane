use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

pub const SE_LIBRARY_SCHEMA_VERSION: &str = "otohane.se-library.v1";
pub const SE_LABELS_SCHEMA_VERSION: &str = "otohane.se-labels.v1";
pub const UNCLASSIFIED_CATEGORY: &str = "unclassified";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeReviewState {
    #[default]
    Unheard,
    Heard,
    Rejected,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SeSoundMode {
    OneShot,
    Continuous,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryAsset {
    pub id: String,
    pub path: PathBuf,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryLayer {
    pub asset: String,
    pub range_s: [f64; 2],
    pub at_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryPattern {
    pub layers: Vec<SeLibraryLayer>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibrarySound {
    pub id: String,
    pub names: Vec<String>,
    pub mode: SeSoundMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub range_s: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub patterns: Option<Vec<SeLibraryPattern>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_reference_lufs: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_voice_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_se_gap_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_post_roll_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_length_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repeat_gap_s: Option<f64>,
    #[serde(default)]
    pub allow_nonverbal_overlap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub object: Option<String>,
    #[serde(default)]
    pub review_state: SeReviewState,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum AssetsSource {
    File(PathBuf),
    Inline(Vec<SeLibraryAsset>),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SoundsSource {
    File(PathBuf),
    Inline(Vec<SeLibrarySound>),
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeLibraryManifest {
    pub schema: String,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loudness_reference_lufs: Option<f64>,
    #[serde(default)]
    pub categories: BTreeMap<String, String>,
    pub assets: AssetsSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sounds: Option<SoundsSource>,
}

pub fn resolve_gain_reference_lufs(
    label_ref: Option<f64>,
    sound_ref: Option<f64>,
    library_ref: Option<f64>,
) -> Option<f64> {
    label_ref.or(sound_ref).or(library_ref)
}
