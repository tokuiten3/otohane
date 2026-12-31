mod cache;
mod labels;
pub mod library;
mod paths;
mod recipe;
mod time;
pub use cache::SePreparationCache;
pub(crate) use labels::referenced_asset_ids;
pub use labels::CatalogEntry;
pub(crate) use labels::{build_settings_hash, hash_analysis_labels};
pub use time::seconds_to_frame;

use crate::invalid;
use otohane_plan::{se::resampled_length, snapshot::ContentHash, time::SampleRate};
use recipe::{fit_recipe, LayerFrames};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::PathBuf};
use unicode_normalization::UnicodeNormalization;

#[derive(Debug, Clone)]
pub struct Asset {
    pub id: String,
    pub category_id: Option<String>,
    pub path: PathBuf,
    pub sha256: ContentHash,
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
impl Layer {
    pub fn program_frames(&self, rate: SampleRate) -> io::Result<i64> {
        let source_rate = SampleRate::new(self.asset.rate).map_err(invalid)?;
        let frames = i64::try_from(self.end - self.start).map_err(invalid)?;
        resampled_length(frames, source_rate, rate).map_err(invalid)
    }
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
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(untagged)]
pub enum SpatialRole {
    Named(SpatialName),
    Fixed { fixed: f64 },
}
impl Default for SpatialRole {
    fn default() -> Self {
        Self::Named(SpatialName::Center)
    }
}
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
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
            Self::Named(SpatialName::Center) => 0.0,
        }
    }
}
#[derive(Debug, Clone)]
pub struct Binding {
    pub physical: BTreeMap<String, String>,
    pub spatial_role: SpatialRole,
    pub material: Material,
    pub gain_db: Option<f64>,
    pub gain_reference_lufs: Option<f64>,
    pub after_voice_gap_s: Option<Seconds>,
    pub after_se_gap_s: Option<Seconds>,
    pub end_post_roll_s: Option<Seconds>,
    pub default_length_s: Option<Seconds>,
    pub repeat_gap_s: Option<Seconds>,
    pub allow_nonverbal_overlap: bool,
}
impl Binding {
    pub fn word_gain_db(&self, voice_median_lufs: f64) -> io::Result<Option<f64>> {
        let Some(db) = self.gain_db else {
            return Ok(None);
        };
        let resolved = self
            .gain_reference_lufs
            .map_or(db, |reference| db + (voice_median_lufs - reference));
        if !resolved.is_finite() {
            return Err(invalid("non-finite SE gain_db"));
        }
        Ok(Some(resolved))
    }

    pub fn fitted_layers(&self, rate: SampleRate, cue_id: &str) -> io::Result<Vec<(&Layer, i64)>> {
        let patterns = match &self.material {
            Material::Asset(layer) => return Ok(vec![(layer, 0)]),
            Material::Patterns(patterns) => patterns,
        };
        let candidates = patterns
            .iter()
            .map(|pattern| {
                pattern
                    .iter()
                    .map(|layer| LayerFrames::new(layer, rate))
                    .collect()
            })
            .collect::<io::Result<Vec<_>>>()?;
        let frames = |seconds: &Option<Seconds>| {
            seconds
                .as_ref()
                .map(|seconds| i64::try_from(seconds.to_frame(rate.hz())?).map_err(invalid))
                .transpose()
        };
        let target = frames(&self.default_length_s)?;
        let repeat_gap = frames(&self.repeat_gap_s)?;
        fit_recipe(&candidates, target, repeat_gap, rate, cue_id)
    }
}
#[derive(Debug, Clone)]
pub struct Labels {
    pub sha256: ContentHash,
    pub bindings: BTreeMap<String, Binding>,
    build_binding_hashes: BTreeMap<String, ContentHash>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seconds {
    spelling: String,
    value: time::DecimalSeconds,
}

impl Seconds {
    fn parse(spelling: &str) -> io::Result<Self> {
        Ok(Self {
            spelling: spelling.to_owned(),
            value: time::DecimalSeconds::parse(spelling)?,
        })
    }

    fn parse_nonzero(spelling: &str) -> io::Result<Self> {
        let seconds = Self::parse(spelling)?;
        if seconds.value.is_zero() {
            return Err(invalid("invalid SE duration"));
        }
        Ok(seconds)
    }

    pub fn as_str(&self) -> &str {
        &self.spelling
    }

    pub fn to_frame(&self, rate: u32) -> io::Result<u64> {
        self.value.rounded_frame(rate, None)
    }
}

pub fn label(s: &str) -> String {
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

pub fn se_category_display<'a>(
    category: &'a str,
    library_categories: &'a BTreeMap<String, String>,
) -> &'a str {
    let trimmed = category.trim();
    let id = if trimmed.is_empty() {
        library::UNCLASSIFIED_CATEGORY
    } else {
        trimmed
    };
    library_categories
        .get(id)
        .map(String::as_str)
        .filter(|label| !label.trim().is_empty())
        .unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::se::library::LoadedSeLibrary;
    use otohane_audio::media::wave::write_pcm24;
    use std::{fs, path::Path};

    pub(super) fn write_library(
        root: &Path,
        name: &str,
        asset_id: &str,
        frames: usize,
    ) -> LoadedSeLibrary {
        let dir = root.join(name);
        fs::create_dir_all(&dir).expect("mkdir library");
        let wav = dir.join("asset.wav");
        write_pcm24(&wav, &vec![0i32; frames], 48_000, 1).expect("write asset");
        let sha = crate::snapshot::hash_path(&wav)
            .expect("hash asset")
            .to_hex();
        let library = dir.join("library.yaml");
        fs::write(
            &library,
            format!(
                "schema: otohane.se-library.v1\nid: {name}\nassets:\n  - id: {asset_id}\n    path: asset.wav\n    sha256: {sha}\n"
            ),
        )
        .expect("write library");
        LoadedSeLibrary::load_for_work(&library).expect("load library")
    }

    #[test]
    fn se_category_display_uses_library_map_and_unclassified_fallback() {
        let categories = BTreeMap::from([("ambient".to_owned(), "環境音".to_owned())]);
        assert_eq!(se_category_display("ambient", &categories), "環境音");
        assert_eq!(se_category_display("foley", &categories), "foley");
        assert_eq!(
            se_category_display("", &categories),
            library::UNCLASSIFIED_CATEGORY
        );
        assert_eq!(
            se_category_display("   ", &categories),
            library::UNCLASSIFIED_CATEGORY
        );
        assert_eq!(
            se_category_display(library::UNCLASSIFIED_CATEGORY, &categories),
            library::UNCLASSIFIED_CATEGORY
        );

        let with_unclassified = BTreeMap::from([(
            library::UNCLASSIFIED_CATEGORY.to_owned(),
            "未分類".to_owned(),
        )]);
        assert_eq!(se_category_display("", &with_unclassified), "未分類");
        assert_eq!(
            se_category_display(library::UNCLASSIFIED_CATEGORY, &with_unclassified),
            "未分類"
        );
    }

    fn binding_without_patterns(gain_db: Option<f64>, gain_reference_lufs: Option<f64>) -> Binding {
        Binding {
            physical: BTreeMap::new(),
            spatial_role: SpatialRole::default(),
            material: Material::Patterns(Vec::new()),
            gain_db,
            gain_reference_lufs,
            after_voice_gap_s: None,
            after_se_gap_s: None,
            end_post_roll_s: None,
            default_length_s: None,
            repeat_gap_s: None,
            allow_nonverbal_overlap: false,
        }
    }

    #[test]
    fn fitting_reports_missing_patterns() {
        let rate = SampleRate::new(48_000).unwrap();
        let error = binding_without_patterns(None, None)
            .fitted_layers(rate, "seed")
            .unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
        assert_eq!(error.to_string(), "SE recipe has no patterns");
    }

    #[test]
    fn word_gain_db_applies_reference_lufs_only_when_specified() {
        let word_gain_db = |gain_db, gain_reference_lufs, voice_median_lufs| {
            binding_without_patterns(gain_db, gain_reference_lufs).word_gain_db(voice_median_lufs)
        };
        assert_eq!(
            word_gain_db(Some(-6.0), None, -24.0).expect("unadjusted"),
            Some(-6.0)
        );
        let adjusted = word_gain_db(Some(-6.0), Some(-34.46), -24.46)
            .expect("adjusted")
            .expect("some adjusted");
        assert!((adjusted - 4.0).abs() < 1e-12);
        assert_eq!(
            word_gain_db(None, Some(-34.46), -24.46).expect("none"),
            None
        );
        assert!(word_gain_db(Some(f64::NAN), None, -24.0).is_err());
        assert!(word_gain_db(Some(-6.0), Some(f64::INFINITY), -24.0).is_err());
    }
}
