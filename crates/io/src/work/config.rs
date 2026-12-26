mod load;
pub mod profile;
mod settings;
use super::paths::input;
use super::{AudioPaths, ContinuousSeOnset, PauseBoundsConfig, ReferenceKind, Role};
use crate::{filesystem::open_source, invalid};
use otohane_foundation::config::{
    params::{
        resolve_settings, PartialAnalysisParams, PartialEditingParams, PartialQcParams,
        ProfileDocument,
    },
    CastMember, ConfigProvenance, MachineConfig, Preset, ResolvedSettings, WORK_SCHEMA_VERSION,
};
use otohane_plan::se::GainDb;
use serde::{Deserialize, Serialize};
pub(crate) use settings::hash_analysis_config;
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
};

fn read(path: &Path) -> io::Result<String> {
    let mut s = String::new();
    open_source(path)?.read_to_string(&mut s)?;
    Ok(s)
}
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct AudioSpec {
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference_lufs: Option<f64>,
    edit: Option<String>,
    delivery: Option<String>,
    processed: Option<String>,
    marker: Option<String>,
}
#[derive(Debug, Clone, Default, PartialEq)]
enum TextOverride {
    #[default]
    Inherit,
    Clear,
    Set(String),
}

impl TextOverride {
    fn is_inherited(&self) -> bool {
        matches!(self, Self::Inherit)
    }

    fn apply(self, fallback: Option<String>) -> Option<String> {
        match self {
            Self::Inherit => fallback,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}

impl<'de> Deserialize<'de> for TextOverride {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map_or(Self::Clear, Self::Set))
    }
}

impl Serialize for TextOverride {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Set(value) => serializer.serialize_str(value),
            Self::Clear | Self::Inherit => serializer.serialize_none(),
        }
    }
}
#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct AudioOverrides {
    #[serde(skip_serializing_if = "Option::is_none")]
    recording_session: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reference_lufs: Option<f64>,
    #[serde(skip_serializing_if = "TextOverride::is_inherited")]
    edit: TextOverride,
    #[serde(skip_serializing_if = "TextOverride::is_inherited")]
    delivery: TextOverride,
    #[serde(skip_serializing_if = "TextOverride::is_inherited")]
    processed: TextOverride,
    #[serde(skip_serializing_if = "TextOverride::is_inherited")]
    marker: TextOverride,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum TrackSpec {
    Name(String),
    Detailed(Box<TrackOverrides>),
}
impl TrackSpec {
    fn name(&self) -> &str {
        match self {
            Self::Name(name) => name,
            Self::Detailed(track) => &track.track,
        }
    }

    fn into_overrides(self) -> TrackOverrides {
        match self {
            Self::Name(track) => TrackOverrides {
                track,
                ..TrackOverrides::default()
            },
            Self::Detailed(track) => *track,
        }
    }
}
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrackOverrides {
    track: String,
    #[serde(default, skip_serializing_if = "TextOverride::is_inherited")]
    script: TextOverride,
    audio: Option<AudioOverrides>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voices: Option<BTreeMap<String, AudioOverrides>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    voices_template: Option<AudioOverrides>,
    #[serde(default, skip_serializing_if = "TextOverride::is_inherited")]
    se_interpretation: TextOverride,
    #[serde(default)]
    se_gain_adjustments_db: BTreeMap<String, f64>,

    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    se_label_gain_adjustments_db: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlay_gain_db: Option<f64>,
}
impl AudioSpec {
    fn overlay(mut self, overrides: Option<&AudioOverrides>) -> Self {
        if let Some(o) = overrides {
            self.recording_session = o.recording_session.clone().or(self.recording_session);
            self.reference_lufs = o.reference_lufs.or(self.reference_lufs);
            self.edit = o.edit.clone().apply(self.edit);
            self.delivery = o.delivery.clone().apply(self.delivery);
            self.processed = o.processed.clone().apply(self.processed);
            self.marker = o.marker.clone().apply(self.marker);
        }
        self
    }

    fn resolve(
        self,
        root: &Path,
        track: &str,
        speaker: Option<&str>,
        intake: bool,
    ) -> io::Result<AudioPaths> {
        let resolve = |role: Option<String>| {
            role.map(|value| {
                let value = match speaker {
                    Some(name) => value.replace("{speaker}", name),
                    None => value,
                };
                input(root, &value, Some(track))
            })
            .transpose()
        };
        Ok(AudioPaths {
            recording_session: self.recording_session.unwrap_or_else(|| "default".into()),
            reference_lufs: self.reference_lufs,
            edit: resolve(self.edit)?.ok_or_else(|| invalid("missing audio.edit"))?,
            delivery: if intake {
                None
            } else {
                resolve(self.delivery)?
            },
            processed: if intake {
                None
            } else {
                resolve(self.processed)?
            },
            marker: if intake { None } else { resolve(self.marker)? },
        })
    }
}

fn voice_specs(
    common: &AudioSpec,
    speakers: Option<&[String]>,
    spec: &TrackSpec,
) -> BTreeMap<String, AudioSpec> {
    let default = TrackOverrides::default();
    let track = match spec {
        TrackSpec::Name(_) => &default,
        TrackSpec::Detailed(track) => track,
    };
    let base = common
        .clone()
        .overlay(track.audio.as_ref())
        .overlay(track.voices_template.as_ref());
    match &track.voices {
        Some(voices) => voices
            .iter()
            .map(|(name, overrides)| (name.clone(), base.clone().overlay(Some(overrides))))
            .collect(),
        None => speakers
            .unwrap_or_default()
            .iter()
            .map(|name| (name.clone(), base.clone()))
            .collect(),
    }
}
impl TrackOverrides {
    fn normalize_build_settings(&mut self) {
        if self.audio.as_ref() == Some(&AudioOverrides::default()) {
            self.audio = None;
        }
    }

    fn clear_foreign_build_settings(&mut self) {
        self.se_gain_adjustments_db.clear();
        self.se_label_gain_adjustments_db.clear();
        self.overlay_gain_db = None;
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct ReferenceSpec {
    id: String,
    audio: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kind: Option<ReferenceKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    track: Option<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWork {
    work_id: String,
    output: String,
    tracks: Vec<TrackSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    references: Vec<ReferenceSpec>,
    #[serde(skip_serializing_if = "Option::is_none")]
    speakers: Option<Vec<String>>,
    script: Option<String>,
    audio: Option<AudioSpec>,
    marker_detection: Option<crate::observations::MarkerSettings>,
    mute: Option<Vec<Role>>,
    se_labels: Option<String>,
    #[serde(default)]
    continuous_se_onset: ContinuousSeOnset,
    #[serde(alias = "profile")]
    editing_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    vocabulary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    se_category_labels: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonverbal_rules: Option<String>,
    se_interpretation: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlay_gain_db: Option<f64>,
    pub discontinuous_pause_s: Option<PauseBoundsConfig>,
}

fn normalize_overlay_gain(scope: &str, db: Option<f64>) -> io::Result<Option<f64>> {
    db.map(|value| {
        if !value.is_finite() || !(-144.0..=0.0).contains(&value) {
            return Err(invalid(format!(
                "{scope}: overlay_gain_db must be finite and between -144.0 and 0.0"
            )));
        }
        Ok(crate::settings_hash::normalize_zero(value))
    })
    .transpose()
}

#[cfg(test)]
fn parse_work(text: &str) -> io::Result<RawWork> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    validate_work_shape(&syntax)?;
    let mut raw: RawWork = serde_yaml::from_value(syntax).map_err(invalid)?;
    raw.overlay_gain_db = normalize_overlay_gain("work", raw.overlay_gain_db)?;
    if let Some(names) = &mut raw.speakers {
        for name in names.iter() {
            identifier(name)?;
        }
        names.sort();
        if names.is_empty() || names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid("empty or duplicate speakers"));
        }
    }
    for spec in &mut raw.tracks {
        if let TrackSpec::Detailed(track) = spec {
            if let Some(voices) = &track.voices {
                if voices.is_empty() {
                    return Err(invalid("empty voices"));
                }
                for speaker in voices.keys() {
                    identifier(speaker)?;
                    if raw
                        .speakers
                        .as_ref()
                        .is_some_and(|names| names.binary_search(speaker).is_err())
                    {
                        return Err(invalid("unknown voice speaker"));
                    }
                }
            } else if track.voices_template.is_some() && raw.speakers.is_none() {
                return Err(invalid("voices_template requires speakers or voices"));
            }
            track.se_label_gain_adjustments_db = normalize_label_gain_adjustments(
                &track.track,
                std::mem::take(&mut track.se_label_gain_adjustments_db),
            )?;
            track.overlay_gain_db =
                normalize_overlay_gain(&format!("track {}", track.track), track.overlay_gain_db)?;
        }
    }
    Ok(raw)
}

fn normalize_label_gain_adjustments(
    track_name: &str,
    raw: BTreeMap<String, f64>,
) -> io::Result<BTreeMap<String, f64>> {
    let mut normalized = BTreeMap::new();
    for (original, db) in raw {
        let name = crate::se::label(&original);
        if name.is_empty() {
            return Err(invalid(format!(
                "track {track_name}: se_label_gain_adjustments_db contains an empty SE label"
            )));
        }
        if !db.is_finite() {
            return Err(invalid(format!(
                "track {track_name}: SE label gain for {name:?} must be finite"
            )));
        }
        let db = crate::settings_hash::normalize_zero(db);
        GainDb::new(db).map_err(|error| {
            invalid(format!(
                "track {track_name}: SE label gain for {name:?}: {error}"
            ))
        })?;
        if normalized.insert(name.clone(), db).is_some() {
            return Err(invalid(format!(
                "track {track_name}: duplicate normalized SE label in se_label_gain_adjustments_db: {name:?}"
            )));
        }
    }
    Ok(normalized)
}

fn identifier(s: &str) -> io::Result<()> {
    let mut bytes = s.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(invalid("invalid identifier"));
    }
    Ok(())
}
fn validate_work_shape(value: &serde_yaml::Value) -> io::Result<()> {
    use serde_yaml::{Mapping, Value};
    fn map(v: &Value) -> io::Result<&Mapping> {
        v.as_mapping()
            .ok_or_else(|| invalid("expected YAML mapping"))
    }
    fn get<'a>(m: &'a Mapping, k: &str) -> Option<&'a Value> {
        m.get(Value::String(k.into()))
    }
    fn text(m: &Mapping, key: &str, required: bool) -> io::Result<()> {
        match get(m, key) {
            None if !required => Ok(()),
            Some(Value::String(_)) => Ok(()),
            Some(Value::Null) if !required => Ok(()),
            _ => Err(invalid(format!("{key} must be a YAML string"))),
        }
    }
    fn audio(value: &Value) -> io::Result<()> {
        if value.is_null() {
            return Ok(());
        }
        let m = map(value)?;
        for key in ["edit", "delivery", "processed", "marker"] {
            text(m, key, false)?;
        }
        Ok(())
    }
    let m = map(value)?;
    for key in ["work_id", "output"] {
        text(m, key, true)?;
    }
    for key in [
        "script",
        "se_labels",
        "editing_profile",
        "profile",
        "project_profile",
        "vocabulary",
        "nonverbal_rules",
        "se_category_labels",
        "se_interpretation",
    ] {
        text(m, key, false)?;
    }
    if let Some(v) = get(m, "overlay_gain_db").filter(|v| !v.is_null()) {
        if !v.is_number() {
            return Err(invalid("overlay_gain_db must be a YAML number"));
        }
    }
    if let Some(v) = get(m, "audio") {
        audio(v)?;
    }
    if let Some(names) = get(m, "speakers").filter(|v| !v.is_null()) {
        if !names
            .as_sequence()
            .is_some_and(|names| names.iter().all(Value::is_string))
        {
            return Err(invalid("speakers must be a sequence of strings"));
        }
    }
    if let Some(v) = get(m, "mute") {
        let items = v
            .as_sequence()
            .ok_or_else(|| invalid("mute must be a sequence"))?;
        for item in items {
            if !item.is_string() {
                return Err(invalid("mute role must be a YAML string"));
            }
        }
    }
    let tracks = get(m, "tracks")
        .and_then(Value::as_sequence)
        .ok_or_else(|| invalid("tracks must be a sequence"))?;
    for track in tracks {
        match track {
            Value::String(_) => {}
            Value::Mapping(m) => {
                text(m, "track", true)?;
                for key in ["script", "se_interpretation"] {
                    text(m, key, false)?;
                }
                for v in ["audio", "voices_template"]
                    .into_iter()
                    .filter_map(|k| get(m, k))
                {
                    audio(v)?;
                }
                if let Some(voices) = get(m, "voices").filter(|v| !v.is_null()) {
                    for (key, spec) in map(voices)? {
                        if !key.is_string() {
                            return Err(invalid("voice key must be a speaker string"));
                        }
                        audio(spec)?;
                    }
                }
                for field in ["se_gain_adjustments_db", "se_label_gain_adjustments_db"] {
                    if let Some(v) = get(m, field) {
                        validate_gain_mapping(v, field)?;
                    }
                }
                if let Some(v) = get(m, "overlay_gain_db").filter(|v| !v.is_null()) {
                    if !v.is_number() {
                        return Err(invalid("overlay_gain_db must be a YAML number"));
                    }
                }
            }
            _ => return Err(invalid("track must be a string or mapping")),
        }
    }
    Ok(())
}
fn validate_gain_mapping(value: &serde_yaml::Value, field: &str) -> io::Result<()> {
    let adjustments = value
        .as_mapping()
        .ok_or_else(|| invalid(format!("{field} must be a YAML mapping")))?;
    for (key, value) in adjustments {
        if !key.is_string() {
            return Err(invalid(format!("{field} keys must be YAML strings")));
        }
        if !value.is_number() {
            return Err(invalid(format!("{field} values must be YAML numbers")));
        }
    }
    Ok(())
}

fn config_path(root: &Path) -> std::path::PathBuf {
    root.join("otohane.yaml")
}

fn overlays(root: &Path, raw: &RawWork) -> io::Result<[Option<String>; 3]> {
    let load = |p: &Option<String>| {
        p.as_deref()
            .map(|s| read(&input(root, s, None)?))
            .transpose()
    };
    Ok([
        load(&raw.vocabulary)?,
        load(&raw.nonverbal_rules)?,
        load(&raw.se_category_labels)?,
    ])
}

fn default_v1_output() -> String {
    "build".to_owned()
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct SeSpec {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    libraries: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    labels: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct RecordingSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mute: Option<Vec<Role>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    marker_detection: Option<crate::observations::MarkerSettings>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum TrackSpecV1 {
    Name(String),
    Detailed(Box<TrackOverridesV1>),
}

impl TrackSpecV1 {
    fn name(&self) -> &str {
        match self {
            Self::Name(id) => id,
            Self::Detailed(track) => &track.id,
        }
    }

    fn into_overrides(self) -> TrackOverridesV1 {
        match self {
            Self::Name(id) => TrackOverridesV1 {
                id,
                ..TrackOverridesV1::default()
            },
            Self::Detailed(track) => *track,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct TrackOverridesV1 {
    id: String,
    #[serde(default, skip_serializing_if = "TextOverride::is_inherited")]
    script: TextOverride,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio: Option<AudioOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voices: Option<BTreeMap<String, AudioOverrides>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    voices_template: Option<AudioOverrides>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    overlay_gain_db: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RawWorkV1 {
    schema: String,
    work_id: String,
    #[serde(default = "default_v1_output")]
    output: String,
    #[serde(default)]
    preset: Preset,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    extends: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    cast: BTreeMap<String, CastMember>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    script: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    audio: Option<AudioSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    se: Option<SeSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    recording: Option<RecordingSpec>,
    #[serde(default)]
    analysis: PartialAnalysisParams,
    #[serde(default)]
    editing: PartialEditingParams,
    #[serde(default)]
    qc: PartialQcParams,
    tracks: Vec<TrackSpecV1>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    references: Vec<ReferenceSpec>,
}

#[derive(Debug, Clone)]
pub(super) enum ParsedWork {
    Legacy(Box<RawWork>),
    V1(Box<RawWorkV1>),
}

pub(super) fn parse_work_document(text: &str) -> io::Result<ParsedWork> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    let mapping = syntax
        .as_mapping()
        .ok_or_else(|| invalid("expected YAML mapping"))?;
    if let Some(schema_val) = mapping.get(serde_yaml::Value::String("schema".into())) {
        let schema = schema_val
            .as_str()
            .ok_or_else(|| invalid("schema must be a YAML string"))?;
        if schema != WORK_SCHEMA_VERSION {
            return Err(invalid(format!("unsupported work schema: {schema}")));
        }
        return parse_work_v1(syntax).map(|raw| ParsedWork::V1(Box::new(raw)));
    }
    validate_work_shape(&syntax)?;
    let mut raw: RawWork = serde_yaml::from_value(syntax).map_err(invalid)?;
    raw.overlay_gain_db = normalize_overlay_gain("work", raw.overlay_gain_db)?;
    if let Some(names) = &mut raw.speakers {
        for name in names.iter() {
            identifier(name)?;
        }
        names.sort();
        if names.is_empty() || names.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(invalid("empty or duplicate speakers"));
        }
    }
    for spec in &mut raw.tracks {
        if let TrackSpec::Detailed(track) = spec {
            if let Some(voices) = &track.voices {
                if voices.is_empty() {
                    return Err(invalid("empty voices"));
                }
                for speaker in voices.keys() {
                    identifier(speaker)?;
                    if raw
                        .speakers
                        .as_ref()
                        .is_some_and(|names| names.binary_search(speaker).is_err())
                    {
                        return Err(invalid("unknown voice speaker"));
                    }
                }
            } else if track.voices_template.is_some() && raw.speakers.is_none() {
                return Err(invalid("voices_template requires speakers or voices"));
            }
            track.se_label_gain_adjustments_db = normalize_label_gain_adjustments(
                &track.track,
                std::mem::take(&mut track.se_label_gain_adjustments_db),
            )?;
            track.overlay_gain_db =
                normalize_overlay_gain(&format!("track {}", track.track), track.overlay_gain_db)?;
        }
    }
    Ok(ParsedWork::Legacy(Box::new(raw)))
}

fn validate_finite_ref(scope: &str, reference_lufs: Option<f64>) -> io::Result<()> {
    if reference_lufs.is_some_and(|v| !v.is_finite()) {
        return Err(invalid(format!("{scope}: reference_lufs must be finite")));
    }
    Ok(())
}

fn parse_work_v1(syntax: serde_yaml::Value) -> io::Result<RawWorkV1> {
    let mut raw: RawWorkV1 = serde_yaml::from_value(syntax).map_err(invalid)?;
    if raw.schema != WORK_SCHEMA_VERSION {
        return Err(invalid(format!("unsupported work schema: {}", raw.schema)));
    }
    identifier(&raw.work_id)?;
    for (key, member) in &raw.cast {
        identifier(key)?;
        if member.name.trim().is_empty() {
            return Err(invalid(format!("cast.{key}.name must be non-empty")));
        }
        if member
            .acting
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(invalid(format!("cast.{key}.acting must be non-empty")));
        }
    }
    if let Some(audio) = &raw.audio {
        validate_finite_ref("audio", audio.reference_lufs)?;
    }
    for spec in &mut raw.tracks {
        if let TrackSpecV1::Detailed(track) = spec {
            identifier(&track.id)?;
            if let Some(audio) = &track.audio {
                validate_finite_ref(&format!("track {}.audio", track.id), audio.reference_lufs)?;
            }
            if let Some(template) = &track.voices_template {
                validate_finite_ref(
                    &format!("track {}.voices_template", track.id),
                    template.reference_lufs,
                )?;
            }
            if let Some(voices) = &track.voices {
                if voices.is_empty() {
                    return Err(invalid("empty voices"));
                }
                for (speaker, audio) in voices {
                    identifier(speaker)?;
                    if !raw.cast.is_empty() && !raw.cast.contains_key(speaker) {
                        return Err(invalid(format!(
                            "track {}: unknown voice speaker {speaker:?} not in cast",
                            track.id
                        )));
                    }
                    validate_finite_ref(
                        &format!("track {}.voices.{speaker}", track.id),
                        audio.reference_lufs,
                    )?;
                }
            } else if track.voices_template.is_some() && raw.cast.is_empty() {
                return Err(invalid("voices_template requires cast or voices"));
            }
            track.overlay_gain_db =
                normalize_overlay_gain(&format!("track {}", track.id), track.overlay_gain_db)?;
        } else {
            identifier(spec.name())?;
        }
    }
    Ok(raw)
}

fn voice_specs_v1(
    common: &AudioSpec,
    cast: &BTreeMap<String, CastMember>,
    spec: &TrackSpecV1,
) -> BTreeMap<String, AudioSpec> {
    let default = TrackOverridesV1::default();
    let track = match spec {
        TrackSpecV1::Name(_) => &default,
        TrackSpecV1::Detailed(track) => track,
    };
    let base = common
        .clone()
        .overlay(track.audio.as_ref())
        .overlay(track.voices_template.as_ref());
    match &track.voices {
        Some(voices) => voices
            .iter()
            .map(|(name, overrides)| (name.clone(), base.clone().overlay(Some(overrides))))
            .collect(),
        None if track.voices_template.is_some()
            || (!cast.is_empty()
                && base
                    .edit
                    .as_deref()
                    .is_some_and(|edit| edit.contains("{speaker}"))) =>
        {
            cast.keys()
                .map(|name| (name.clone(), base.clone()))
                .collect()
        }
        None => BTreeMap::new(),
    }
}

pub(super) fn default_retake_markers() -> io::Result<Vec<String>> {
    let source = std::str::from_utf8(otohane_foundation::config::Resource::Vocabulary.embedded())
        .map_err(invalid)?;
    let doc: toml::Value = source.parse().map_err(invalid)?;
    let json_val = serde_json::to_value(doc).map_err(invalid)?;
    let vocab = otohane_foundation::config::parse_vocabulary(&json_val).map_err(invalid)?;
    Ok(vocab.retake_markers)
}

pub(super) fn resolve_v1_settings(
    root: &Path,
    raw: &RawWorkV1,
) -> io::Result<(ResolvedSettings, ConfigProvenance, Option<PathBuf>)> {
    let profile_path = raw
        .extends
        .as_deref()
        .map(|rel| input(root, rel, None))
        .transpose()?;
    let profile_doc = profile_path
        .as_deref()
        .map(|path| ProfileDocument::load(path).map_err(invalid))
        .transpose()?;
    let profile_pair = profile_path.as_deref().zip(profile_doc.as_ref());
    let work_path = config_path(root);
    let (settings, provenance) = resolve_settings(
        raw.preset,
        profile_pair,
        Some(&work_path),
        (&raw.analysis, &raw.editing, &raw.qc),
        default_retake_markers()?,
    )
    .map_err(invalid)?;
    Ok((settings, provenance, profile_path))
}

pub(super) fn resolve_v1_se_libraries(root: &Path, raw: &RawWorkV1) -> io::Result<Vec<PathBuf>> {
    if let Some(se) = &raw.se {
        if !se.libraries.is_empty() {
            return se
                .libraries
                .iter()
                .map(|rel| input(root, rel, None))
                .collect();
        }
    }
    let has_labels = raw.se.as_ref().and_then(|se| se.labels.as_ref()).is_some();
    let Ok(home) = otohane_foundation::config::machine_home() else {
        return Ok(Vec::new());
    };
    let Some(machine) = MachineConfig::load_from_home(&home).map_err(invalid)? else {
        return Ok(Vec::new());
    };
    let Some(default_lib) = machine.resolve_se_library(&home) else {
        return Ok(Vec::new());
    };
    match crate::filesystem::resolve_input(&default_lib) {
        Ok(resolved) if resolved.is_file() => {
            open_source(&resolved)?;
            Ok(vec![resolved])
        }
        Ok(_) if has_labels => Err(invalid(format!(
            "default_se_library is not a file: {}",
            default_lib.display()
        ))),
        Err(error) if error.kind() == io::ErrorKind::NotFound && !has_labels => Ok(Vec::new()),
        Err(error) => Err(error),
        Ok(_) => Ok(Vec::new()),
    }
}

pub(super) fn load_se_libraries(
    paths: &[PathBuf],
) -> io::Result<Vec<crate::se::library::LoadedSeLibrary>> {
    paths
        .iter()
        .map(|path| crate::se::library::LoadedSeLibrary::load(path))
        .collect()
}

pub(super) fn merge_se_library_categories(
    libraries: &[crate::se::library::LoadedSeLibrary],
) -> BTreeMap<String, String> {
    let mut categories = BTreeMap::new();
    for library in libraries {
        for (key, value) in &library.manifest.categories {
            if !key.trim().is_empty() && !value.trim().is_empty() {
                categories
                    .entry(key.clone())
                    .or_insert_with(|| value.clone());
            }
        }
    }
    categories
}

pub(super) fn continuous_onset_from_foundation(
    onset: otohane_foundation::config::ContinuousSeOnset,
) -> ContinuousSeOnset {
    match onset {
        otohane_foundation::config::ContinuousSeOnset::AllowUnmasked => {
            ContinuousSeOnset::AllowUnmasked
        }
        otohane_foundation::config::ContinuousSeOnset::RequireVoiceOverlap => {
            ContinuousSeOnset::RequireVoiceOverlap
        }
    }
}

pub(super) fn continuous_onset_to_foundation(
    onset: ContinuousSeOnset,
) -> otohane_foundation::config::ContinuousSeOnset {
    match onset {
        ContinuousSeOnset::AllowUnmasked => {
            otohane_foundation::config::ContinuousSeOnset::AllowUnmasked
        }
        ContinuousSeOnset::RequireVoiceOverlap => {
            otohane_foundation::config::ContinuousSeOnset::RequireVoiceOverlap
        }
    }
}
