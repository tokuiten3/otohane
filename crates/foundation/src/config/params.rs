use super::Aliases;
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};

pub const PROFILE_SCHEMA_VERSION: &str = "otohane.profile.v1";
pub const WORK_SCHEMA_VERSION: &str = "otohane.work.v1";
pub const SOLO_SPEAKER_ID: &str = "solo";
pub const DECLICK_MS: f64 = 3.0;
pub const MIN_LONG_WAIT_SECONDS: f64 = 0.5;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    #[default]
    Default,
    Narration,
    Dialogue,
    Asmr,
}

impl Preset {
    pub const ALL: [Self; 4] = [Self::Default, Self::Narration, Self::Dialogue, Self::Asmr];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Narration => "narration",
            Self::Dialogue => "dialogue",
            Self::Asmr => "asmr",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "default" => Ok(Self::Default),
            "narration" => Ok(Self::Narration),
            "dialogue" => Ok(Self::Dialogue),
            "asmr" => Ok(Self::Asmr),
            _ => Err(Error::value(format!("unknown preset: {name}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuousSeOnset {
    #[default]
    AllowUnmasked,
    RequireVoiceOverlap,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct NonverbalParams {
    pub labels: Vec<String>,
    pub cues: Vec<String>,
    pub tokens: Vec<String>,
    pub patterns: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisParams {
    pub long_wait_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_prompt: Option<String>,
    pub retake_markers: Vec<String>,
    #[serde(default)]
    pub reading_aliases: Aliases,
    #[serde(default)]
    pub nonverbal: NonverbalParams,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PauseParams {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_s: Option<f64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FadeParams {
    pub cut_in_ms: f64,
    pub cut_out_ms: f64,
    pub quiet_crossfade_ms: f64,
    pub nondialogue_crossfade_ms: f64,
    pub sounding_crossfade_ms: f64,
}

impl Default for FadeParams {
    fn default() -> Self {
        Self {
            cut_in_ms: 48.0,
            cut_out_ms: 68.0,
            quiet_crossfade_ms: 96.0,
            nondialogue_crossfade_ms: 181.0,
            sounding_crossfade_ms: 7.0,
        }
    }
}

impl FadeParams {
    pub fn protection_radius_ms(&self) -> f64 {
        (self.nondialogue_crossfade_ms / 2.0).ceil()
    }

    pub fn validate(&self) -> Result<()> {
        for (name, value) in [
            ("editing.fade.cut_in_ms", self.cut_in_ms),
            ("editing.fade.cut_out_ms", self.cut_out_ms),
            ("editing.fade.quiet_crossfade_ms", self.quiet_crossfade_ms),
            (
                "editing.fade.nondialogue_crossfade_ms",
                self.nondialogue_crossfade_ms,
            ),
            (
                "editing.fade.sounding_crossfade_ms",
                self.sounding_crossfade_ms,
            ),
        ] {
            if !value.is_finite() || !(0.0..=5_000.0).contains(&value) {
                return Err(Error::value(format!(
                    "{name} must be finite and within [0, 5000] ms"
                )));
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct VoiceParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_lufs: Option<f64>,
    pub overlay_gain_db: f64,
}

impl Default for VoiceParams {
    fn default() -> Self {
        Self {
            target_lufs: None,
            overlay_gain_db: 0.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeEditingParams {
    pub continuous_onset: ContinuousSeOnset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EditingParams {
    pub pause: PauseParams,
    pub fade: FadeParams,
    pub voice: VoiceParams,
    pub se: SeEditingParams,
}

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct QcParams {
    pub local_voice_diff_lu: f64,
    pub cross_track_diff_lu: f64,
}

impl Default for QcParams {
    fn default() -> Self {
        Self {
            local_voice_diff_lu: 6.0,
            cross_track_diff_lu: 6.0,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CastMember {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialNonverbalParams {
    pub labels: Option<Vec<String>>,
    pub cues: Option<Vec<String>>,
    pub tokens: Option<Vec<String>>,
    pub patterns: Option<Vec<String>>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialAnalysisParams {
    pub long_wait_s: Option<f64>,
    pub asr_prompt: Option<String>,
    pub retake_markers: Option<Vec<String>>,
    pub reading_aliases: Option<Aliases>,
    pub nonverbal: Option<PartialNonverbalParams>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialFadeParams {
    pub cut_in_ms: Option<f64>,
    pub cut_out_ms: Option<f64>,
    pub quiet_crossfade_ms: Option<f64>,
    pub nondialogue_crossfade_ms: Option<f64>,
    pub sounding_crossfade_ms: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialVoiceParams {
    pub target_lufs: Option<f64>,
    pub overlay_gain_db: Option<f64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialSeEditingParams {
    pub continuous_onset: Option<ContinuousSeOnset>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialEditingParams {
    pub pause: Option<PauseParams>,
    pub fade: Option<PartialFadeParams>,
    pub voice: Option<PartialVoiceParams>,
    pub se: Option<PartialSeEditingParams>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialQcParams {
    pub local_voice_diff_lu: Option<f64>,
    pub cross_track_diff_lu: Option<f64>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileDocument {
    pub schema: String,
    #[serde(default)]
    pub analysis: PartialAnalysisParams,
    #[serde(default)]
    pub editing: PartialEditingParams,
    #[serde(default)]
    pub qc: PartialQcParams,
}

impl ProfileDocument {
    pub fn parse_toml(source: &str) -> Result<Self> {
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let doc: Self = toml::from_str(source)
            .map_err(|error| Error::value(format!("invalid profile: {error}")))?;
        if doc.schema != PROFILE_SCHEMA_VERSION {
            return Err(Error::value(format!(
                "unsupported profile schema: {}",
                doc.schema
            )));
        }
        Ok(doc)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct StageHashes {
    pub analysis: String,
    pub edit: String,
    pub build: String,
    pub qc: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ResolvedSettings {
    pub preset: Preset,
    pub analysis: AnalysisParams,
    pub editing: EditingParams,
    pub qc: QcParams,
}

impl ResolvedSettings {
    pub fn from_preset(preset: Preset, default_retake_markers: Vec<String>) -> Self {
        let mut settings = Self {
            preset,
            analysis: AnalysisParams {
                long_wait_s: 5.0,
                asr_prompt: None,
                retake_markers: default_retake_markers,
                reading_aliases: BTreeMap::new(),
                nonverbal: NonverbalParams::default(),
            },
            editing: EditingParams::default(),
            qc: QcParams::default(),
        };
        match preset {
            Preset::Default => {}
            Preset::Narration => {
                settings.analysis.long_wait_s = 3.0;
                settings.editing.pause = PauseParams {
                    min_s: Some(0.35),
                    max_s: Some(0.80),
                };
                settings.editing.fade.quiet_crossfade_ms = 80.0;
            }
            Preset::Dialogue => {
                settings.analysis.long_wait_s = 3.0;
                settings.editing.pause = PauseParams {
                    min_s: Some(0.20),
                    max_s: Some(0.65),
                };
                settings.editing.fade.cut_in_ms = 35.0;
                settings.editing.fade.cut_out_ms = 50.0;
            }
            Preset::Asmr => {
                settings.editing.fade.nondialogue_crossfade_ms = 200.0;
            }
        }
        settings
    }

    pub fn validate(&self) -> Result<()> {
        if !self.analysis.long_wait_s.is_finite()
            || self.analysis.long_wait_s < MIN_LONG_WAIT_SECONDS
            || self.analysis.long_wait_s > 600.0
        {
            return Err(Error::value(
                "analysis.long_wait_s must be finite and within [0.5, 600.0] s",
            ));
        }
        if self
            .analysis
            .asr_prompt
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(Error::value("analysis.asr_prompt must not be empty"));
        }
        if self.analysis.retake_markers.is_empty()
            || self
                .analysis
                .retake_markers
                .iter()
                .any(|item| item.trim().is_empty())
            || self
                .analysis
                .retake_markers
                .iter()
                .collect::<HashSet<_>>()
                .len()
                != self.analysis.retake_markers.len()
        {
            return Err(Error::value(
                "analysis.retake_markers must be non-empty, unique, non-blank strings",
            ));
        }
        for pattern in &self.analysis.nonverbal.patterns {
            fancy_regex::Regex::new(&format!(r"\A(?:{pattern})\z"))
                .map_err(|error| Error::value(format!("analysis.nonverbal.patterns: {error}")))?;
        }
        if let (Some(min_s), Some(max_s)) = (self.editing.pause.min_s, self.editing.pause.max_s) {
            if !min_s.is_finite() || !max_s.is_finite() || min_s < 0.0 || max_s < min_s {
                return Err(Error::value(
                    "editing.pause requires finite 0 <= min_s <= max_s",
                ));
            }
        } else if self.editing.pause.min_s.is_some() != self.editing.pause.max_s.is_some() {
            return Err(Error::value(
                "editing.pause requires both min_s and max_s or neither",
            ));
        }
        self.editing.fade.validate()?;
        if let Some(target) = self.editing.voice.target_lufs {
            if !target.is_finite() || !(-60.0..=-6.0).contains(&target) {
                return Err(Error::value(
                    "editing.voice.target_lufs must be finite and within [-60.0, -6.0] LUFS",
                ));
            }
        }
        if !self.editing.voice.overlay_gain_db.is_finite()
            || !(-144.0..=0.0).contains(&self.editing.voice.overlay_gain_db)
        {
            return Err(Error::value(
                "editing.voice.overlay_gain_db must be finite and within [-144.0, 0.0] dB",
            ));
        }
        if !self.qc.local_voice_diff_lu.is_finite()
            || !(-60.0..=60.0).contains(&self.qc.local_voice_diff_lu)
        {
            return Err(Error::value(
                "qc.local_voice_diff_lu must be finite and within [-60.0, 60.0] LU",
            ));
        }
        if !self.qc.cross_track_diff_lu.is_finite()
            || !(0.0..=60.0).contains(&self.qc.cross_track_diff_lu)
        {
            return Err(Error::value(
                "qc.cross_track_diff_lu must be finite and within [0.0, 60.0] LU",
            ));
        }
        Ok(())
    }
}
