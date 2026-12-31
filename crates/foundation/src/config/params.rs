use super::provenance::{ConfigProvenance, ValueOrigin};
use crate::{Error, Result};
use fancy_regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
    sync::LazyLock,
};

pub type ReadingAliases = BTreeMap<String, BTreeMap<String, String>>;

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

    fn overrides(self) -> (PartialAnalysisParams, PartialEditingParams) {
        let mut analysis = PartialAnalysisParams::default();
        let mut editing = PartialEditingParams::default();
        let pause = |min_s, max_s| {
            Some(Some(PartialPauseParams {
                min_s: Some(Some(min_s)),
                max_s: Some(Some(max_s)),
            }))
        };
        match self {
            Self::Default => {}
            Self::Narration => {
                analysis.long_wait_s = Some(3.0);
                editing.pause = pause(0.35, 0.80);
                editing.fade = Some(PartialFadeParams {
                    quiet_crossfade_ms: Some(80.0),
                    ..PartialFadeParams::default()
                });
            }
            Self::Dialogue => {
                analysis.long_wait_s = Some(3.0);
                editing.pause = pause(0.20, 0.65);
                editing.fade = Some(PartialFadeParams {
                    cut_in_ms: Some(35.0),
                    cut_out_ms: Some(50.0),
                    ..PartialFadeParams::default()
                });
            }
            Self::Asmr => {
                editing.fade = Some(PartialFadeParams {
                    nondialogue_crossfade_ms: Some(200.0),
                    ..PartialFadeParams::default()
                });
            }
        }
        (analysis, editing)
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

impl NonverbalParams {
    pub(super) fn compile_patterns(&self) -> Result<Vec<Regex>> {
        self.patterns
            .iter()
            .map(|pattern| {
                Regex::new(&format!(r"\A(?:{pattern})\z"))
                    .map_err(|error| Error::value(format!("analysis.nonverbal.patterns: {error}")))
            })
            .collect()
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Vocabulary {
    retake_markers: Vec<String>,
}

static SHIPPED_VOCABULARY: LazyLock<Vocabulary> = LazyLock::new(|| {
    toml::from_str(include_str!("../../resources/vocabulary.toml")).expect("embedded vocabulary")
});

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AnalysisParams {
    pub long_wait_s: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asr_prompt: Option<String>,
    pub retake_markers: Vec<String>,
    #[serde(default)]
    pub reading_aliases: ReadingAliases,
    #[serde(default)]
    pub nonverbal: NonverbalParams,
}

impl Default for AnalysisParams {
    fn default() -> Self {
        Self {
            long_wait_s: 5.0,
            asr_prompt: None,
            retake_markers: SHIPPED_VOCABULARY.retake_markers.clone(),
            reading_aliases: ReadingAliases::new(),
            nonverbal: NonverbalParams::default(),
        }
    }
}

impl AnalysisParams {
    pub fn reading_alias(&self, surface: &str, kana: &str) -> Option<&str> {
        let aliases = self.reading_aliases.get(surface)?;
        aliases
            .get(kana)
            .or_else(|| aliases.get("*"))
            .map(String::as_str)
            .filter(|&alias| alias != kana)
    }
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
    pub reading_aliases: Option<ReadingAliases>,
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

    pub fn layer(&self, path: &Path) -> SettingsLayer<'_> {
        SettingsLayer {
            origin: ValueOrigin::Profile(path.to_path_buf()),
            analysis: &self.analysis,
            editing: &self.editing,
            qc: &self.qc,
        }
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
        self.analysis.nonverbal.compile_patterns()?;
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

pub struct SettingsLayer<'a> {
    pub origin: ValueOrigin,
    pub analysis: &'a PartialAnalysisParams,
    pub editing: &'a PartialEditingParams,
    pub qc: &'a PartialQcParams,
}

fn default_provenance(settings: &ResolvedSettings) -> ConfigProvenance {
    let ResolvedSettings {
        analysis,
        editing,
        qc,
        ..
    } = settings;
    let mut provenance = ConfigProvenance::default();
    for (key, value) in [
        ("analysis.long_wait_s", json!(analysis.long_wait_s)),
        ("analysis.asr_prompt", json!(analysis.asr_prompt)),
        ("analysis.retake_markers", json!(analysis.retake_markers)),
        ("analysis.reading_aliases", json!(analysis.reading_aliases)),
        (
            "analysis.nonverbal.labels",
            json!(analysis.nonverbal.labels),
        ),
        ("analysis.nonverbal.cues", json!(analysis.nonverbal.cues)),
        (
            "analysis.nonverbal.tokens",
            json!(analysis.nonverbal.tokens),
        ),
        (
            "analysis.nonverbal.patterns",
            json!(analysis.nonverbal.patterns),
        ),
        ("editing.pause.min_s", json!(editing.pause.min_s)),
        ("editing.pause.max_s", json!(editing.pause.max_s)),
        ("editing.fade.cut_in_ms", json!(editing.fade.cut_in_ms)),
        ("editing.fade.cut_out_ms", json!(editing.fade.cut_out_ms)),
        (
            "editing.fade.quiet_crossfade_ms",
            json!(editing.fade.quiet_crossfade_ms),
        ),
        (
            "editing.fade.nondialogue_crossfade_ms",
            json!(editing.fade.nondialogue_crossfade_ms),
        ),
        (
            "editing.fade.sounding_crossfade_ms",
            json!(editing.fade.sounding_crossfade_ms),
        ),
        (
            "editing.voice.target_lufs",
            json!(editing.voice.target_lufs),
        ),
        (
            "editing.voice.overlay_gain_db",
            json!(editing.voice.overlay_gain_db),
        ),
        (
            "editing.se.continuous_onset",
            json!(editing.se.continuous_onset),
        ),
        ("qc.local_voice_diff_lu", json!(qc.local_voice_diff_lu)),
        ("qc.cross_track_diff_lu", json!(qc.cross_track_diff_lu)),
    ] {
        provenance.record(key, ValueOrigin::Default, value);
    }
    provenance
}

struct LayerWriter<'a> {
    origin: &'a ValueOrigin,
    provenance: &'a mut ConfigProvenance,
}

impl LayerWriter<'_> {
    fn record(&mut self, key: &str, value: &impl Serialize) {
        self.provenance
            .record(key, self.origin.clone(), json!(value));
    }

    fn set<T: Clone + Serialize>(&mut self, key: &str, slot: &mut T, value: &Option<T>) {
        if let Some(value) = value {
            slot.clone_from(value);
            self.record(key, value);
        }
    }

    fn merge_aliases(&mut self, target: &mut ReadingAliases, aliases: &ReadingAliases) {
        let mut modified = false;
        for (surface, entries) in aliases.iter().filter(|(_, entries)| !entries.is_empty()) {
            let merged = target.entry(surface.clone()).or_default();
            for (kana, replacement) in entries {
                merged.insert(kana.clone(), replacement.clone());
                self.record(
                    &format!("analysis.reading_aliases.{surface}.{kana}"),
                    replacement,
                );
            }
            modified = true;
        }
        if modified {
            self.record("analysis.reading_aliases", target);
        }
    }
}

fn apply_layer(
    settings: &mut ResolvedSettings,
    provenance: &mut ConfigProvenance,
    layer: &SettingsLayer<'_>,
) {
    let mut writer = LayerWriter {
        origin: &layer.origin,
        provenance,
    };

    let (target, source) = (&mut settings.analysis, layer.analysis);
    writer.set(
        "analysis.long_wait_s",
        &mut target.long_wait_s,
        &source.long_wait_s,
    );
    writer.set(
        "analysis.asr_prompt",
        &mut target.asr_prompt,
        &source.asr_prompt,
    );
    writer.set(
        "analysis.retake_markers",
        &mut target.retake_markers,
        &source.retake_markers,
    );
    if let Some(aliases) = &source.reading_aliases {
        writer.merge_aliases(&mut target.reading_aliases, aliases);
    }
    if let Some(source) = &source.nonverbal {
        let target = &mut target.nonverbal;
        writer.set(
            "analysis.nonverbal.labels",
            &mut target.labels,
            &source.labels,
        );
        writer.set("analysis.nonverbal.cues", &mut target.cues, &source.cues);
        writer.set(
            "analysis.nonverbal.tokens",
            &mut target.tokens,
            &source.tokens,
        );
        writer.set(
            "analysis.nonverbal.patterns",
            &mut target.patterns,
            &source.patterns,
        );
    }

    let (target, source) = (&mut settings.editing, layer.editing);
    if let Some(pause) = source.pause {
        let source = pause.unwrap_or(PartialPauseParams {
            min_s: Some(None),
            max_s: Some(None),
        });
        writer.set(
            "editing.pause.min_s",
            &mut target.pause.min_s,
            &source.min_s,
        );
        writer.set(
            "editing.pause.max_s",
            &mut target.pause.max_s,
            &source.max_s,
        );
    }
    if let Some(source) = &source.fade {
        let target = &mut target.fade;
        writer.set(
            "editing.fade.cut_in_ms",
            &mut target.cut_in_ms,
            &source.cut_in_ms,
        );
        writer.set(
            "editing.fade.cut_out_ms",
            &mut target.cut_out_ms,
            &source.cut_out_ms,
        );
        writer.set(
            "editing.fade.quiet_crossfade_ms",
            &mut target.quiet_crossfade_ms,
            &source.quiet_crossfade_ms,
        );
        writer.set(
            "editing.fade.nondialogue_crossfade_ms",
            &mut target.nondialogue_crossfade_ms,
            &source.nondialogue_crossfade_ms,
        );
        writer.set(
            "editing.fade.sounding_crossfade_ms",
            &mut target.sounding_crossfade_ms,
            &source.sounding_crossfade_ms,
        );
    }
    if let Some(source) = &source.voice {
        let target = &mut target.voice;
        writer.set(
            "editing.voice.target_lufs",
            &mut target.target_lufs,
            &source.target_lufs,
        );
        writer.set(
            "editing.voice.overlay_gain_db",
            &mut target.overlay_gain_db,
            &source.overlay_gain_db,
        );
    }
    if let Some(source) = &source.se {
        writer.set(
            "editing.se.continuous_onset",
            &mut target.se.continuous_onset,
            &source.continuous_onset,
        );
    }

    let (target, source) = (&mut settings.qc, layer.qc);
    writer.set(
        "qc.local_voice_diff_lu",
        &mut target.local_voice_diff_lu,
        &source.local_voice_diff_lu,
    );
    writer.set(
        "qc.cross_track_diff_lu",
        &mut target.cross_track_diff_lu,
        &source.cross_track_diff_lu,
    );
}

pub fn resolve_settings(
    preset: Preset,
    profile: Option<SettingsLayer<'_>>,
    work: SettingsLayer<'_>,
) -> Result<(ResolvedSettings, ConfigProvenance)> {
    let mut settings = ResolvedSettings {
        preset,
        analysis: AnalysisParams::default(),
        editing: EditingParams::default(),
        qc: QcParams::default(),
    };
    let mut provenance = default_provenance(&settings);
    let (analysis, editing) = preset.overrides();
    let preset = SettingsLayer {
        origin: ValueOrigin::Preset(preset),
        analysis: &analysis,
        editing: &editing,
        qc: &PartialQcParams::default(),
    };
    for layer in [Some(preset), profile, Some(work)].iter().flatten() {
        apply_layer(&mut settings, &mut provenance, layer);
    }
    settings.validate()?;
    Ok((settings, provenance))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work<'a>(
        analysis: &'a PartialAnalysisParams,
        editing: &'a PartialEditingParams,
        qc: &'a PartialQcParams,
    ) -> SettingsLayer<'a> {
        SettingsLayer {
            origin: ValueOrigin::Work("/work/otohane.yaml".into()),
            analysis,
            editing,
            qc,
        }
    }

    #[test]
    fn all_four_presets_resolve_exact_effective_values_and_provenance() {
        let empty = (
            PartialAnalysisParams::default(),
            PartialEditingParams::default(),
            PartialQcParams::default(),
        );

        let (def, def_prov) =
            resolve_settings(Preset::Default, None, work(&empty.0, &empty.1, &empty.2))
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

        let (nar, nar_prov) =
            resolve_settings(Preset::Narration, None, work(&empty.0, &empty.1, &empty.2))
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

        let (dlg, dlg_prov) =
            resolve_settings(Preset::Dialogue, None, work(&empty.0, &empty.1, &empty.2))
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

        let (asmr, asmr_prov) =
            resolve_settings(Preset::Asmr, None, work(&empty.0, &empty.1, &empty.2))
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

        let mut work_aliases: ReadingAliases = BTreeMap::new();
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
            Some(profile.layer(profile_path)),
            work(&work_analysis, &work_editing, &work_qc),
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
            work(
                &bad_analysis,
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            )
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
            work(
                &PartialAnalysisParams::default(),
                &bad_overlay,
                &PartialQcParams::default(),
            )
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
                work(
                    &PartialAnalysisParams::default(),
                    &bad_fade,
                    &PartialQcParams::default(),
                )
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
            work(
                &PartialAnalysisParams::default(),
                &bad_pause,
                &PartialQcParams::default(),
            )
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
            Some(profile.layer(profile_path)),
            work(&work_analysis, &work_editing, &PartialQcParams::default()),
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
            Some(profile.layer(profile_path)),
            work(
                &PartialAnalysisParams::default(),
                &half_null_pause,
                &PartialQcParams::default(),
            )
        )
        .is_err());

        // Omitting fields preserves inherited values.
        let (inherited, _) = resolve_settings(
            Preset::Narration,
            Some(profile.layer(profile_path)),
            work(
                &PartialAnalysisParams::default(),
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            ),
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
        let mut aliases: ReadingAliases = BTreeMap::new();
        aliases.insert("日本".into(), BTreeMap::new());
        let analysis = PartialAnalysisParams {
            reading_aliases: Some(aliases),
            ..PartialAnalysisParams::default()
        };
        let (resolved, prov) = resolve_settings(
            Preset::Default,
            None,
            work(
                &analysis,
                &PartialEditingParams::default(),
                &PartialQcParams::default(),
            ),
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
