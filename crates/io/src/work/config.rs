mod load;
pub mod profile;
mod settings;
use super::paths::input;
use super::{AudioPaths, ContinuousSeOnset, ReferenceKind, Role};
use crate::{filesystem::open_source, invalid};
use otohane_foundation::config::{
    params::{
        resolve_settings, PartialAnalysisParams, PartialEditingParams, PartialQcParams,
        ProfileDocument,
    },
    CastMember, ConfigProvenance, MachineConfig, Preset, ResolvedSettings, WORK_SCHEMA_VERSION,
};
use serde::{Deserialize, Serialize};
pub(crate) use settings::hash_analysis_config_for_track;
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

    fn resolve(self, root: &Path, track: &str, speaker: Option<&str>) -> io::Result<AudioPaths> {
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
            delivery: resolve(self.delivery)?,
            processed: resolve(self.processed)?,
            marker: resolve(self.marker)?,
        })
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

pub(super) fn identifier(s: &str) -> io::Result<()> {
    let mut bytes = s.bytes();
    if !bytes.next().is_some_and(|b| b.is_ascii_alphanumeric())
        || !bytes.all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'-'))
    {
        return Err(invalid("invalid identifier"));
    }
    Ok(())
}

fn config_path(root: &Path) -> PathBuf {
    root.join("otohane.yaml")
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

pub(super) fn parse_work_document(text: &str) -> io::Result<RawWorkV1> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let syntax: serde_yaml::Value = serde_yaml::from_str(text).map_err(invalid)?;
    let mapping = syntax
        .as_mapping()
        .ok_or_else(|| invalid("expected YAML mapping"))?;
    let schema = mapping
        .get(serde_yaml::Value::String("schema".into()))
        .and_then(serde_yaml::Value::as_str)
        .ok_or_else(|| invalid(format!("missing schema: {WORK_SCHEMA_VERSION}")))?;
    if schema != WORK_SCHEMA_VERSION {
        return Err(invalid(format!("unsupported work schema: {schema}")));
    }
    parse_work_v1(syntax)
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
    let vocab = otohane_foundation::config::load_vocabulary().map_err(invalid)?;
    Ok(vocab.retake_markers.clone())
}

pub(super) fn resolve_v1_settings(
    root: &Path,
    raw: &RawWorkV1,
) -> io::Result<(ResolvedSettings, ConfigProvenance, Option<PathBuf>)> {
    let profile_path = raw
        .extends
        .as_deref()
        .map(|rel| {
            let resolved = input(root, rel, None)?;
            Ok::<_, io::Error>(std::fs::canonicalize(&resolved).unwrap_or(resolved))
        })
        .transpose()?;
    let profile_doc = profile_path
        .as_deref()
        .map(|path| ProfileDocument::load(path).map_err(invalid))
        .transpose()?;
    let profile_pair = profile_path.as_deref().zip(profile_doc.as_ref());
    let raw_work_path = config_path(root);
    let work_path = crate::filesystem::resolve_input(&raw_work_path)
        .and_then(std::fs::canonicalize)
        .unwrap_or(raw_work_path);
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
    let Some(labels_rel) = raw.se.as_ref().and_then(|se| se.labels.as_deref()) else {
        return Ok(Vec::new());
    };
    let Ok(labels_path) = input(root, labels_rel, None) else {
        return Ok(Vec::new());
    };
    let referenced_assets = referenced_label_asset_ids(&labels_path);
    if referenced_assets.is_empty() {
        return Ok(Vec::new());
    }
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
            if crate::se::library::LoadedSeLibrary::contains_any_asset_id(
                &resolved,
                &referenced_assets,
            )? {
                Ok(vec![resolved])
            } else {
                Ok(Vec::new())
            }
        }
        Ok(_) => Err(invalid(format!(
            "default_se_library is not a file: {}",
            default_lib.display()
        ))),
        Err(error) => Err(error),
    }
}

fn referenced_label_asset_ids(labels_path: &Path) -> std::collections::BTreeSet<String> {
    let mut ids = std::collections::BTreeSet::new();
    let Ok(text) = read(labels_path) else {
        return ids;
    };
    let Ok(value) = serde_yaml::from_str::<serde_yaml::Value>(&text) else {
        return ids;
    };
    let Some(root_map) = value.as_mapping() else {
        return ids;
    };
    let entries = root_map
        .get(serde_yaml::Value::String("labels".to_owned()))
        .and_then(serde_yaml::Value::as_mapping)
        .unwrap_or(root_map);
    for (_, entry) in entries {
        let Some(map) = entry.as_mapping() else {
            continue;
        };
        if let Some(id) = map
            .get(serde_yaml::Value::String("asset".to_owned()))
            .and_then(serde_yaml::Value::as_str)
        {
            ids.insert(id.to_owned());
        }
        if let Some(patterns) = map
            .get(serde_yaml::Value::String("patterns".to_owned()))
            .and_then(serde_yaml::Value::as_sequence)
        {
            for pattern in patterns {
                if let Some(layers) = pattern
                    .as_mapping()
                    .and_then(|m| m.get(serde_yaml::Value::String("layers".to_owned())))
                    .and_then(serde_yaml::Value::as_sequence)
                {
                    for layer in layers {
                        if let Some(id) = layer
                            .as_mapping()
                            .and_then(|m| m.get(serde_yaml::Value::String("asset".to_owned())))
                            .and_then(serde_yaml::Value::as_str)
                        {
                            ids.insert(id.to_owned());
                        }
                    }
                }
            }
        }
    }
    ids
}

pub(super) fn load_se_libraries(
    paths: &[PathBuf],
) -> io::Result<Vec<crate::se::library::LoadedSeLibrary>> {
    paths
        .iter()
        .map(|path| crate::se::library::LoadedSeLibrary::load_for_work(path))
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

#[cfg(test)]
mod config_regression_tests {
    use super::*;
    use crate::work::Work;

    fn write_wav(path: &Path, frames: usize) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let samples = vec![10_000_i32; frames];
        otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
    }

    #[test]
    fn load_final_excerpt_matches_load_project_hash_with_se_library_categories() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let lib_dir = root.join("se_lib");
        let wav_path = lib_dir.join("rain.wav");
        write_wav(&wav_path, 4_800);
        let sha = crate::snapshot::hash_path(&wav_path).unwrap().to_hex();
        std::fs::write(
            lib_dir.join("assets.yaml"),
            format!("- id: rain\n  path: rain.wav\n  sha256: {sha}\n  category: amb\n"),
        )
        .unwrap();
        std::fs::write(
            lib_dir.join("library.yaml"),
            "schema: otohane.se-library.v1\nid: lib1\ncategories:\n  amb: 環境音\nassets: assets.yaml\n",
        )
        .unwrap();

        let work_dir = root.join("work");
        std::fs::create_dir_all(&work_dir).unwrap();
        write_wav(&work_dir.join("Tr1.wav"), 4_800);
        write_wav(&work_dir.join("final.wav"), 4_800);
        std::fs::write(work_dir.join("Tr1.txt"), "こんにちは。\n").unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\nse:\n  libraries: [../se_lib/library.yaml]\ntracks: [Tr1]\n",
        )
        .unwrap();

        let project = profile::load_project(&work_dir).unwrap();
        let final_work =
            Work::load_final_excerpt(&work_dir, "Tr1", &work_dir.join("final.wav")).unwrap();
        assert_eq!(final_work.project.hash, project.hash);
        assert!(final_work.se_libraries.is_empty());
    }

    #[test]
    fn resolve_v1_se_libraries_returns_empty_when_no_labels_and_no_libraries() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Tr1.txt"), "こんにちは。\n").unwrap();
        std::fs::write(root.join("Tr1.wav"), b"").unwrap();
        let raw = parse_work_document(
            "schema: otohane.work.v1\nwork_id: demo\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\ntracks: [Tr1]\n",
        )
        .unwrap();
        assert!(resolve_v1_se_libraries(root, &raw).unwrap().is_empty());
    }
}
