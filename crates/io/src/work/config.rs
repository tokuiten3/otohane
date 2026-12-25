mod load;
pub mod profile;
mod settings;
use super::paths::input;
use super::{AudioPaths, ContinuousSeOnset, PauseBoundsConfig, ReferenceKind, Role};
use crate::{filesystem::open_source, invalid};
use otohane_plan::se::GainDb;
use serde::{Deserialize, Serialize};
pub(crate) use settings::hash_analysis_config;
use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::Path,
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
