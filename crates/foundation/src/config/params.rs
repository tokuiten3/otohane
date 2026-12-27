use super::{
    provenance::{ConfigProvenance, ValueOrigin},
    Aliases,
};
use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
};

pub const PROFILE_SCHEMA_VERSION: &str = "otohane.profile.v1";
pub const WORK_SCHEMA_VERSION: &str = "otohane.work.v1";
pub const SOLO_SPEAKER_ID: &str = "solo";
pub const DECLICK_MS: f64 = 3.0;
pub const MIN_LONG_WAIT_SECONDS: f64 = 0.5;
pub const MIN_FADE_MS: f64 = 1.0;
pub const MAX_FADE_MS: f64 = 5_000.0;
pub const MAX_PAUSE_SECONDS: f64 = 600.0;

fn deserialize_some_option<'de, T, D>(
    deserializer: D,
) -> std::result::Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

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
            if !value.is_finite() || !(MIN_FADE_MS..=MAX_FADE_MS).contains(&value) {
                return Err(Error::value(format!(
                    "{name} must be finite and within [{MIN_FADE_MS}, {MAX_FADE_MS}] ms"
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
    #[serde(
        default,
        deserialize_with = "deserialize_some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub asr_prompt: Option<Option<String>>,
    pub retake_markers: Option<Vec<String>>,
    pub reading_aliases: Option<Aliases>,
    pub nonverbal: Option<PartialNonverbalParams>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct PartialPauseParams {
    #[serde(
        default,
        deserialize_with = "deserialize_some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub min_s: Option<Option<f64>>,
    #[serde(
        default,
        deserialize_with = "deserialize_some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub max_s: Option<Option<f64>>,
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
    #[serde(
        default,
        deserialize_with = "deserialize_some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub target_lufs: Option<Option<f64>>,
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
    #[serde(
        default,
        deserialize_with = "deserialize_some_option",
        skip_serializing_if = "Option::is_none"
    )]
    pub pause: Option<Option<PartialPauseParams>>,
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

    pub fn load(path: &Path) -> Result<Self> {
        let bytes =
            std::fs::read(path).map_err(|e| Error::value(format!("{}: {e}", path.display())))?;
        let text = crate::diagnostics::decode_utf8(bytes)
            .map_err(|e| Error::value(format!("{}: {e}", path.display())))?;
        Self::parse_toml(&text)
            .map_err(|e| Error::value(format!("{}: {}", path.display(), e.message)))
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
        for (surface, entries) in &self.analysis.reading_aliases {
            if surface.trim().is_empty() {
                return Err(Error::value(
                    "analysis.reading_aliases surface key must be non-blank",
                ));
            }
            for (kana, replacement) in entries {
                if kana.trim().is_empty() || replacement.trim().is_empty() {
                    return Err(Error::value(
                        "analysis.reading_aliases kana and replacement must be non-blank",
                    ));
                }
            }
        }
        for (field, items) in [
            ("analysis.nonverbal.labels", &self.analysis.nonverbal.labels),
            ("analysis.nonverbal.cues", &self.analysis.nonverbal.cues),
            ("analysis.nonverbal.tokens", &self.analysis.nonverbal.tokens),
            (
                "analysis.nonverbal.patterns",
                &self.analysis.nonverbal.patterns,
            ),
        ] {
            if items.iter().any(|item| item.trim().is_empty()) {
                return Err(Error::value(format!("{field} entries must be non-blank")));
            }
        }
        for pattern in &self.analysis.nonverbal.patterns {
            fancy_regex::Regex::new(&format!(r"\A(?:{pattern})\z"))
                .map_err(|error| Error::value(format!("analysis.nonverbal.patterns: {error}")))?;
        }
        if let (Some(min_s), Some(max_s)) = (self.editing.pause.min_s, self.editing.pause.max_s) {
            if !min_s.is_finite()
                || !max_s.is_finite()
                || min_s < 0.0
                || max_s < min_s
                || max_s > MAX_PAUSE_SECONDS
            {
                return Err(Error::value(
                    "editing.pause requires finite 0 <= min_s <= max_s <= 600.0",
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

fn record_defaults(settings: &ResolvedSettings, provenance: &mut ConfigProvenance) {
    provenance.record(
        "analysis.long_wait_s",
        ValueOrigin::Default,
        json!(settings.analysis.long_wait_s),
    );
    provenance.record(
        "analysis.asr_prompt",
        ValueOrigin::Default,
        json!(settings.analysis.asr_prompt),
    );
    provenance.record(
        "analysis.retake_markers",
        ValueOrigin::Default,
        json!(settings.analysis.retake_markers),
    );
    provenance.record(
        "analysis.reading_aliases",
        ValueOrigin::Default,
        json!(settings.analysis.reading_aliases),
    );
    provenance.record(
        "analysis.nonverbal.labels",
        ValueOrigin::Default,
        json!(settings.analysis.nonverbal.labels),
    );
    provenance.record(
        "analysis.nonverbal.cues",
        ValueOrigin::Default,
        json!(settings.analysis.nonverbal.cues),
    );
    provenance.record(
        "analysis.nonverbal.tokens",
        ValueOrigin::Default,
        json!(settings.analysis.nonverbal.tokens),
    );
    provenance.record(
        "analysis.nonverbal.patterns",
        ValueOrigin::Default,
        json!(settings.analysis.nonverbal.patterns),
    );
    provenance.record(
        "editing.pause.min_s",
        ValueOrigin::Default,
        json!(settings.editing.pause.min_s),
    );
    provenance.record(
        "editing.pause.max_s",
        ValueOrigin::Default,
        json!(settings.editing.pause.max_s),
    );
    provenance.record(
        "editing.fade.cut_in_ms",
        ValueOrigin::Default,
        json!(settings.editing.fade.cut_in_ms),
    );
    provenance.record(
        "editing.fade.cut_out_ms",
        ValueOrigin::Default,
        json!(settings.editing.fade.cut_out_ms),
    );
    provenance.record(
        "editing.fade.quiet_crossfade_ms",
        ValueOrigin::Default,
        json!(settings.editing.fade.quiet_crossfade_ms),
    );
    provenance.record(
        "editing.fade.nondialogue_crossfade_ms",
        ValueOrigin::Default,
        json!(settings.editing.fade.nondialogue_crossfade_ms),
    );
    provenance.record(
        "editing.fade.sounding_crossfade_ms",
        ValueOrigin::Default,
        json!(settings.editing.fade.sounding_crossfade_ms),
    );
    provenance.record(
        "editing.voice.target_lufs",
        ValueOrigin::Default,
        json!(settings.editing.voice.target_lufs),
    );
    provenance.record(
        "editing.voice.overlay_gain_db",
        ValueOrigin::Default,
        json!(settings.editing.voice.overlay_gain_db),
    );
    provenance.record(
        "editing.se.continuous_onset",
        ValueOrigin::Default,
        json!(settings.editing.se.continuous_onset),
    );
    provenance.record(
        "qc.local_voice_diff_lu",
        ValueOrigin::Default,
        json!(settings.qc.local_voice_diff_lu),
    );
    provenance.record(
        "qc.cross_track_diff_lu",
        ValueOrigin::Default,
        json!(settings.qc.cross_track_diff_lu),
    );
}

fn apply_preset(
    preset: Preset,
    settings: &mut ResolvedSettings,
    provenance: &mut ConfigProvenance,
) {
    settings.preset = preset;
    let origin = ValueOrigin::Preset(preset);
    match preset {
        Preset::Default => {}
        Preset::Narration => {
            settings.analysis.long_wait_s = 3.0;
            settings.editing.pause = PauseParams {
                min_s: Some(0.35),
                max_s: Some(0.80),
            };
            settings.editing.fade.quiet_crossfade_ms = 80.0;
            provenance.record("analysis.long_wait_s", origin.clone(), json!(3.0));
            provenance.record("editing.pause.min_s", origin.clone(), json!(0.35));
            provenance.record("editing.pause.max_s", origin.clone(), json!(0.80));
            provenance.record("editing.fade.quiet_crossfade_ms", origin, json!(80.0));
        }
        Preset::Dialogue => {
            settings.analysis.long_wait_s = 3.0;
            settings.editing.pause = PauseParams {
                min_s: Some(0.20),
                max_s: Some(0.65),
            };
            settings.editing.fade.cut_in_ms = 35.0;
            settings.editing.fade.cut_out_ms = 50.0;
            provenance.record("analysis.long_wait_s", origin.clone(), json!(3.0));
            provenance.record("editing.pause.min_s", origin.clone(), json!(0.20));
            provenance.record("editing.pause.max_s", origin.clone(), json!(0.65));
            provenance.record("editing.fade.cut_in_ms", origin.clone(), json!(35.0));
            provenance.record("editing.fade.cut_out_ms", origin, json!(50.0));
        }
        Preset::Asmr => {
            settings.editing.fade.nondialogue_crossfade_ms = 200.0;
            provenance.record(
                "editing.fade.nondialogue_crossfade_ms",
                origin,
                json!(200.0),
            );
        }
    }
}

fn apply_overrides(
    settings: &mut ResolvedSettings,
    provenance: &mut ConfigProvenance,
    origin: &ValueOrigin,
    analysis: &PartialAnalysisParams,
    editing: &PartialEditingParams,
    qc: &PartialQcParams,
) {
    if let Some(long_wait_s) = analysis.long_wait_s {
        settings.analysis.long_wait_s = long_wait_s;
        provenance.record("analysis.long_wait_s", origin.clone(), json!(long_wait_s));
    }
    if let Some(asr_prompt) = &analysis.asr_prompt {
        settings.analysis.asr_prompt = asr_prompt.clone();
        provenance.record("analysis.asr_prompt", origin.clone(), json!(asr_prompt));
    }
    if let Some(retake_markers) = &analysis.retake_markers {
        settings.analysis.retake_markers = retake_markers.clone();
        provenance.record(
            "analysis.retake_markers",
            origin.clone(),
            json!(retake_markers),
        );
    }
    if let Some(aliases) = &analysis.reading_aliases {
        let mut modified = false;
        for (surface, entries) in aliases {
            if entries.is_empty() {
                continue;
            }
            let target = settings
                .analysis
                .reading_aliases
                .entry(surface.clone())
                .or_default();
            for (kana, replacement) in entries {
                target.insert(kana.clone(), replacement.clone());
                provenance.record(
                    format!("analysis.reading_aliases.{surface}.{kana}"),
                    origin.clone(),
                    json!(replacement),
                );
                modified = true;
            }
        }
        if modified {
            provenance.record(
                "analysis.reading_aliases",
                origin.clone(),
                json!(&settings.analysis.reading_aliases),
            );
        }
    }
    if let Some(nonverbal) = &analysis.nonverbal {
        if let Some(labels) = &nonverbal.labels {
            settings.analysis.nonverbal.labels = labels.clone();
            provenance.record("analysis.nonverbal.labels", origin.clone(), json!(labels));
        }
        if let Some(cues) = &nonverbal.cues {
            settings.analysis.nonverbal.cues = cues.clone();
            provenance.record("analysis.nonverbal.cues", origin.clone(), json!(cues));
        }
        if let Some(tokens) = &nonverbal.tokens {
            settings.analysis.nonverbal.tokens = tokens.clone();
            provenance.record("analysis.nonverbal.tokens", origin.clone(), json!(tokens));
        }
        if let Some(patterns) = &nonverbal.patterns {
            settings.analysis.nonverbal.patterns = patterns.clone();
            provenance.record(
                "analysis.nonverbal.patterns",
                origin.clone(),
                json!(patterns),
            );
        }
    }
    if let Some(pause_override) = editing.pause {
        match pause_override {
            None => {
                settings.editing.pause = PauseParams {
                    min_s: None,
                    max_s: None,
                };
                provenance.record("editing.pause.min_s", origin.clone(), json!(null));
                provenance.record("editing.pause.max_s", origin.clone(), json!(null));
            }
            Some(pause) => {
                if let Some(min_s) = pause.min_s {
                    settings.editing.pause.min_s = min_s;
                    provenance.record("editing.pause.min_s", origin.clone(), json!(min_s));
                }
                if let Some(max_s) = pause.max_s {
                    settings.editing.pause.max_s = max_s;
                    provenance.record("editing.pause.max_s", origin.clone(), json!(max_s));
                }
            }
        }
    }
    if let Some(fade) = editing.fade {
        if let Some(cut_in_ms) = fade.cut_in_ms {
            settings.editing.fade.cut_in_ms = cut_in_ms;
            provenance.record("editing.fade.cut_in_ms", origin.clone(), json!(cut_in_ms));
        }
        if let Some(cut_out_ms) = fade.cut_out_ms {
            settings.editing.fade.cut_out_ms = cut_out_ms;
            provenance.record("editing.fade.cut_out_ms", origin.clone(), json!(cut_out_ms));
        }
        if let Some(quiet_crossfade_ms) = fade.quiet_crossfade_ms {
            settings.editing.fade.quiet_crossfade_ms = quiet_crossfade_ms;
            provenance.record(
                "editing.fade.quiet_crossfade_ms",
                origin.clone(),
                json!(quiet_crossfade_ms),
            );
        }
        if let Some(nondialogue_crossfade_ms) = fade.nondialogue_crossfade_ms {
            settings.editing.fade.nondialogue_crossfade_ms = nondialogue_crossfade_ms;
            provenance.record(
                "editing.fade.nondialogue_crossfade_ms",
                origin.clone(),
                json!(nondialogue_crossfade_ms),
            );
        }
        if let Some(sounding_crossfade_ms) = fade.sounding_crossfade_ms {
            settings.editing.fade.sounding_crossfade_ms = sounding_crossfade_ms;
            provenance.record(
                "editing.fade.sounding_crossfade_ms",
                origin.clone(),
                json!(sounding_crossfade_ms),
            );
        }
    }
    if let Some(voice) = editing.voice {
        if let Some(target_lufs) = voice.target_lufs {
            settings.editing.voice.target_lufs = target_lufs;
            provenance.record(
                "editing.voice.target_lufs",
                origin.clone(),
                json!(target_lufs),
            );
        }
        if let Some(overlay_gain_db) = voice.overlay_gain_db {
            settings.editing.voice.overlay_gain_db = overlay_gain_db;
            provenance.record(
                "editing.voice.overlay_gain_db",
                origin.clone(),
                json!(overlay_gain_db),
            );
        }
    }
    if let Some(se) = editing.se {
        if let Some(continuous_onset) = se.continuous_onset {
            settings.editing.se.continuous_onset = continuous_onset;
            provenance.record(
                "editing.se.continuous_onset",
                origin.clone(),
                json!(continuous_onset),
            );
        }
    }
    if let Some(local_voice_diff_lu) = qc.local_voice_diff_lu {
        settings.qc.local_voice_diff_lu = local_voice_diff_lu;
        provenance.record(
            "qc.local_voice_diff_lu",
            origin.clone(),
            json!(local_voice_diff_lu),
        );
    }
    if let Some(cross_track_diff_lu) = qc.cross_track_diff_lu {
        settings.qc.cross_track_diff_lu = cross_track_diff_lu;
        provenance.record(
            "qc.cross_track_diff_lu",
            origin.clone(),
            json!(cross_track_diff_lu),
        );
    }
}

pub fn resolve_settings(
    preset: Preset,
    profile_path_and_doc: Option<(&Path, &ProfileDocument)>,
    work_path: Option<&Path>,
    work_overrides: (
        &PartialAnalysisParams,
        &PartialEditingParams,
        &PartialQcParams,
    ),
    default_retake_markers: Vec<String>,
) -> Result<(ResolvedSettings, ConfigProvenance)> {
    let mut settings = ResolvedSettings::from_preset(Preset::Default, default_retake_markers);
    let mut provenance = ConfigProvenance::default();
    record_defaults(&settings, &mut provenance);
    apply_preset(preset, &mut settings, &mut provenance);

    if let Some((profile_path, doc)) = profile_path_and_doc {
        if doc.schema != PROFILE_SCHEMA_VERSION {
            return Err(Error::value(format!(
                "unsupported profile schema: {}",
                doc.schema
            )));
        }
        let origin = ValueOrigin::Profile(profile_path.to_path_buf());
        apply_overrides(
            &mut settings,
            &mut provenance,
            &origin,
            &doc.analysis,
            &doc.editing,
            &doc.qc,
        );
    }

    let work_origin = ValueOrigin::Work(
        work_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("otohane.yaml")),
    );
    apply_overrides(
        &mut settings,
        &mut provenance,
        &work_origin,
        work_overrides.0,
        work_overrides.1,
        work_overrides.2,
    );

    settings.validate()?;
    Ok((settings, provenance))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn markers() -> Vec<String> {
        vec!["retake".into(), "again".into()]
    }

    #[test]
    fn all_four_presets_resolve_exact_effective_values_and_provenance() {
        let empty = (
            PartialAnalysisParams::default(),
            PartialEditingParams::default(),
            PartialQcParams::default(),
        );

        let (def, def_prov) = resolve_settings(
            Preset::Default,
            None,
            None,
            (&empty.0, &empty.1, &empty.2),
            markers(),
        )
        .expect("default preset");
        assert_eq!(def.analysis.long_wait_s, 5.0);
        assert_eq!(
            def.editing.pause,
            PauseParams {
                min_s: None,
                max_s: None
            }
        );
        assert_eq!(def.editing.fade.cut_in_ms, 48.0);
        assert_eq!(def.editing.fade.cut_out_ms, 68.0);
        assert_eq!(def.editing.fade.quiet_crossfade_ms, 96.0);
        assert_eq!(def.editing.fade.nondialogue_crossfade_ms, 181.0);
        assert_eq!(def.editing.fade.protection_radius_ms(), 91.0);
        assert_eq!(def.editing.fade.sounding_crossfade_ms, 7.0);
        assert_eq!(def.editing.voice.overlay_gain_db, 0.0);
        assert_eq!(
            def_prov.origin_of("analysis.long_wait_s"),
            Some(&ValueOrigin::Default)
        );

        let (nar, nar_prov) = resolve_settings(
            Preset::Narration,
            None,
            None,
            (&empty.0, &empty.1, &empty.2),
            markers(),
        )
        .expect("narration preset");
        assert_eq!(nar.analysis.long_wait_s, 3.0);
        assert_eq!(nar.editing.pause.min_s, Some(0.35));
        assert_eq!(nar.editing.pause.max_s, Some(0.80));
        assert_eq!(nar.editing.fade.quiet_crossfade_ms, 80.0);
        assert_eq!(
            nar_prov.origin_of("analysis.long_wait_s"),
            Some(&ValueOrigin::Preset(Preset::Narration))
        );
        assert_eq!(
            nar_prov.origin_of("editing.fade.quiet_crossfade_ms"),
            Some(&ValueOrigin::Preset(Preset::Narration))
        );
        assert_eq!(
            nar_prov.origin_of("editing.fade.cut_in_ms"),
            Some(&ValueOrigin::Default)
        );

        let (dlg, dlg_prov) = resolve_settings(
            Preset::Dialogue,
            None,
            None,
            (&empty.0, &empty.1, &empty.2),
            markers(),
        )
        .expect("dialogue preset");
        assert_eq!(dlg.analysis.long_wait_s, 3.0);
        assert_eq!(dlg.editing.pause.min_s, Some(0.20));
        assert_eq!(dlg.editing.pause.max_s, Some(0.65));
        assert_eq!(dlg.editing.fade.cut_in_ms, 35.0);
        assert_eq!(dlg.editing.fade.cut_out_ms, 50.0);
        assert_eq!(
            dlg_prov.origin_of("editing.fade.cut_in_ms"),
            Some(&ValueOrigin::Preset(Preset::Dialogue))
        );
        assert_eq!(
            dlg_prov.origin_of("editing.fade.quiet_crossfade_ms"),
            Some(&ValueOrigin::Default)
        );

        let (asmr, asmr_prov) = resolve_settings(
            Preset::Asmr,
            None,
            None,
            (&empty.0, &empty.1, &empty.2),
            markers(),
        )
        .expect("asmr preset");
        assert_eq!(asmr.editing.fade.nondialogue_crossfade_ms, 200.0);
        assert_eq!(asmr.editing.fade.protection_radius_ms(), 100.0);
        assert_eq!(
            asmr_prov.origin_of("editing.fade.nondialogue_crossfade_ms"),
            Some(&ValueOrigin::Preset(Preset::Asmr))
        );
        assert_eq!(
            asmr_prov.origin_of("analysis.long_wait_s"),
            Some(&ValueOrigin::Default)
        );
    }

    #[test]
    fn resolves_four_layer_precedence_map_merge_and_array_replacement() {
        let profile_toml = r#"
schema = "otohane.profile.v1"

[analysis]
asr_prompt = "studio prompt"
retake_markers = ["p1", "p2"]

[analysis.reading_aliases."日本"]
"*" = "にっぽん"
"にほん" = "にほん"

[analysis.reading_aliases."明日"]
"*" = "あした"

[analysis.nonverbal]
labels = ["breath"]
patterns = ["h+"]

[editing.voice]
overlay_gain_db = -8.0

[editing.se]
continuous_onset = "require_voice_overlap"

[qc]
local_voice_diff_lu = 4.5
"#;
        let profile = ProfileDocument::parse_toml(profile_toml).expect("parse profile");
        let profile_path = Path::new("/studio/profile.toml");
        let work_path = Path::new("/work/otohane.yaml");

        let mut work_aliases: Aliases = BTreeMap::new();
        work_aliases.insert(
            "日本".into(),
            BTreeMap::from([("*".into(), "にほんご".into())]),
        );
        work_aliases.insert(
            "今日".into(),
            BTreeMap::from([("*".into(), "きょう".into())]),
        );

        let work_analysis = PartialAnalysisParams {
            retake_markers: Some(vec!["w1".into()]),
            reading_aliases: Some(work_aliases),
            nonverbal: Some(PartialNonverbalParams {
                labels: Some(vec!["sigh".into()]),
                ..PartialNonverbalParams::default()
            }),
            ..PartialAnalysisParams::default()
        };
        let work_editing = PartialEditingParams {
            pause: Some(Some(PartialPauseParams {
                min_s: Some(Some(0.40)),
                max_s: None,
            })),
            voice: Some(PartialVoiceParams {
                target_lufs: Some(Some(-23.0)),
                overlay_gain_db: None,
            }),
            ..PartialEditingParams::default()
        };
        let work_qc = PartialQcParams {
            cross_track_diff_lu: Some(3.0),
            ..PartialQcParams::default()
        };

        let (resolved, prov) = resolve_settings(
            Preset::Narration,
            Some((profile_path, &profile)),
            Some(work_path),
            (&work_analysis, &work_editing, &work_qc),
            markers(),
        )
        .expect("resolve settings");

        assert_eq!(resolved.analysis.long_wait_s, 3.0);
        assert_eq!(
            prov.origin_of("analysis.long_wait_s"),
            Some(&ValueOrigin::Preset(Preset::Narration))
        );
        assert_eq!(
            resolved.analysis.asr_prompt.as_deref(),
            Some("studio prompt")
        );
        assert_eq!(
            prov.origin_of("analysis.asr_prompt"),
            Some(&ValueOrigin::Profile(profile_path.to_path_buf()))
        );
        assert_eq!(resolved.analysis.retake_markers, vec!["w1".to_owned()]);
        assert_eq!(
            prov.origin_of("analysis.retake_markers"),
            Some(&ValueOrigin::Work(work_path.to_path_buf()))
        );
        assert_eq!(resolved.analysis.nonverbal.labels, vec!["sigh".to_owned()]);
        assert_eq!(resolved.analysis.nonverbal.patterns, vec!["h+".to_owned()]);
        assert_eq!(
            prov.origin_of("analysis.nonverbal.labels"),
            Some(&ValueOrigin::Work(work_path.to_path_buf()))
        );
        assert_eq!(
            prov.origin_of("analysis.nonverbal.patterns"),
            Some(&ValueOrigin::Profile(profile_path.to_path_buf()))
        );

        assert_eq!(resolved.analysis.reading_aliases["日本"]["*"], "にほんご");
        assert_eq!(
            resolved.analysis.reading_aliases["日本"]["にほん"],
            "にほん"
        );
        assert_eq!(resolved.analysis.reading_aliases["明日"]["*"], "あした");
        assert_eq!(resolved.analysis.reading_aliases["今日"]["*"], "きょう");
        assert_eq!(
            prov.origin_of("analysis.reading_aliases.日本.*"),
            Some(&ValueOrigin::Work(work_path.to_path_buf()))
        );
        assert_eq!(
            prov.origin_of("analysis.reading_aliases.日本.にほん"),
            Some(&ValueOrigin::Profile(profile_path.to_path_buf()))
        );
        assert_eq!(
            prov.origin_of("analysis.reading_aliases.明日.*"),
            Some(&ValueOrigin::Profile(profile_path.to_path_buf()))
        );
        assert_eq!(
            prov.origin_of("analysis.reading_aliases.今日.*"),
            Some(&ValueOrigin::Work(work_path.to_path_buf()))
        );

        assert_eq!(resolved.editing.pause.min_s, Some(0.40));
        assert_eq!(resolved.editing.pause.max_s, Some(0.80));
        assert_eq!(
            prov.origin_of("editing.pause.min_s"),
            Some(&ValueOrigin::Work(work_path.to_path_buf()))
        );
        assert_eq!(
            prov.origin_of("editing.pause.max_s"),
            Some(&ValueOrigin::Preset(Preset::Narration))
        );
        assert_eq!(resolved.editing.voice.target_lufs, Some(-23.0));
        assert_eq!(resolved.editing.voice.overlay_gain_db, -8.0);
        assert_eq!(
            resolved.editing.se.continuous_onset,
            ContinuousSeOnset::RequireVoiceOverlap
        );
        assert_eq!(resolved.qc.local_voice_diff_lu, 4.5);
        assert_eq!(resolved.qc.cross_track_diff_lu, 3.0);
        assert_eq!(
            prov.origin_of("editing.fade.cut_out_ms"),
            Some(&ValueOrigin::Default)
        );
    }

    #[test]
    fn rejects_unknown_fields_and_invalid_values() {
        assert!(ProfileDocument::parse_toml(
            r#"schema = "otohane.profile.v1"
unknown = true"#
        )
        .is_err());
        assert!(ProfileDocument::parse_toml(r#"schema = "otohane.profile.v2""#).is_err());

        let bad_analysis = PartialAnalysisParams {
            long_wait_s: Some(0.1),
            ..PartialAnalysisParams::default()
        };
        assert!(resolve_settings(
            Preset::Default,
            None,
            None,
            (
                &bad_analysis,
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .is_err());

        let bad_overlay = PartialEditingParams {
            voice: Some(PartialVoiceParams {
                target_lufs: None,
                overlay_gain_db: Some(1.0),
            }),
            ..PartialEditingParams::default()
        };
        assert!(resolve_settings(
            Preset::Default,
            None,
            None,
            (
                &PartialAnalysisParams::default(),
                &bad_overlay,
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .is_err());

        for sub_ms in [0.0, 0.5] {
            let bad_fade = PartialEditingParams {
                fade: Some(PartialFadeParams {
                    cut_in_ms: Some(sub_ms),
                    ..PartialFadeParams::default()
                }),
                ..PartialEditingParams::default()
            };
            assert!(resolve_settings(
                Preset::Default,
                None,
                None,
                (
                    &PartialAnalysisParams::default(),
                    &bad_fade,
                    &PartialQcParams::default(),
                ),
                markers(),
            )
            .is_err());
        }

        let bad_pause = PartialEditingParams {
            pause: Some(Some(PartialPauseParams {
                min_s: Some(Some(1.0)),
                max_s: Some(Some(601.0)),
            })),
            ..PartialEditingParams::default()
        };
        assert!(resolve_settings(
            Preset::Default,
            None,
            None,
            (
                &PartialAnalysisParams::default(),
                &bad_pause,
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .is_err());
    }

    #[test]
    fn explicit_null_clears_inherited_optional_fields_and_tracks_provenance() {
        let profile = ProfileDocument::parse_toml(
            r#"
schema = "otohane.profile.v1"

[analysis]
asr_prompt = "studio prompt"

[editing.voice]
target_lufs = -23.0
"#,
        )
        .expect("parse profile");
        let profile_path = Path::new("/studio/profile.toml");
        let work_path = Path::new("/work/otohane.yaml");

        let work_analysis: PartialAnalysisParams =
            serde_json::from_value(json!({ "asr_prompt": null })).expect("parse null asr_prompt");
        let work_editing: PartialEditingParams = serde_json::from_value(json!({
            "voice": { "target_lufs": null },
            "pause": { "min_s": null, "max_s": null }
        }))
        .expect("parse null editing overrides");

        let (resolved, prov) = resolve_settings(
            Preset::Narration,
            Some((profile_path, &profile)),
            Some(work_path),
            (&work_analysis, &work_editing, &PartialQcParams::default()),
            markers(),
        )
        .expect("resolve cleared settings");

        assert_eq!(resolved.analysis.asr_prompt, None);
        assert_eq!(resolved.editing.voice.target_lufs, None);
        assert_eq!(
            resolved.editing.pause,
            PauseParams {
                min_s: None,
                max_s: None
            }
        );
        let work_origin = ValueOrigin::Work(work_path.to_path_buf());
        assert_eq!(prov.origin_of("analysis.asr_prompt"), Some(&work_origin));
        assert_eq!(
            prov.get("analysis.asr_prompt").map(|e| &e.value),
            Some(&json!(null))
        );
        assert_eq!(
            prov.origin_of("editing.voice.target_lufs"),
            Some(&work_origin)
        );
        assert_eq!(
            prov.get("editing.voice.target_lufs").map(|e| &e.value),
            Some(&json!(null))
        );
        assert_eq!(prov.origin_of("editing.pause.min_s"), Some(&work_origin));
        assert_eq!(prov.origin_of("editing.pause.max_s"), Some(&work_origin));

        // Partial null clearing on pause must fail validation instead of inheriting the other bound.
        let half_null_pause: PartialEditingParams =
            serde_json::from_value(json!({ "pause": { "min_s": null } }))
                .expect("parse half null pause");
        assert!(resolve_settings(
            Preset::Narration,
            Some((profile_path, &profile)),
            Some(work_path),
            (
                &PartialAnalysisParams::default(),
                &half_null_pause,
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .is_err());

        // Omitting fields preserves inherited values.
        let (inherited, _) = resolve_settings(
            Preset::Narration,
            Some((profile_path, &profile)),
            Some(work_path),
            (
                &PartialAnalysisParams::default(),
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .expect("resolve inherited settings");
        assert_eq!(
            inherited.analysis.asr_prompt.as_deref(),
            Some("studio prompt")
        );
        assert_eq!(inherited.editing.voice.target_lufs, Some(-23.0));
        assert_eq!(inherited.editing.pause.min_s, Some(0.35));
        assert_eq!(inherited.editing.pause.max_s, Some(0.80));
    }

    #[test]
    fn empty_reading_aliases_surface_map_does_not_diverge_from_provenance() {
        let mut aliases: Aliases = BTreeMap::new();
        aliases.insert("日本".into(), BTreeMap::new());
        let analysis = PartialAnalysisParams {
            reading_aliases: Some(aliases),
            ..PartialAnalysisParams::default()
        };
        let (resolved, prov) = resolve_settings(
            Preset::Default,
            None,
            None,
            (
                &analysis,
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            ),
            markers(),
        )
        .expect("resolve empty inner reading_aliases");
        assert!(resolved.analysis.reading_aliases.is_empty());
        assert_eq!(
            prov.get("analysis.reading_aliases").map(|e| &e.value),
            Some(&json!(resolved.analysis.reading_aliases))
        );
        assert_eq!(
            prov.origin_of("analysis.reading_aliases"),
            Some(&ValueOrigin::Default)
        );
    }
}
