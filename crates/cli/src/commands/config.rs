use super::cli_args::{validate_identifier, ConfigCommand, SchemaKind};
use crate::util::{invalid, sha256_hex, InvalidResultExt};
use otohane_foundation::config::{
    params::{
        resolve_settings, PartialAnalysisParams, PartialEditingParams, PartialQcParams,
        ResolvedSettings, SettingsLayer, OVERLAY_GAIN_DB,
    },
    schema::{machine_schema, profile_schema, se_labels_schema, se_library_schema, work_schema},
    CastMember, ConfigProvenance, Preset, ProfileDocument, ProjectConfig, ValueOrigin,
    WORK_SCHEMA_VERSION,
};
use otohane_io::{
    filesystem::resolve_input,
    work::{expand_track_path, profile::load_project, ReferenceKind, Role},
    yaml::parse_yaml_to_json,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, HashSet},
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(super) fn load(root: &Path) -> io::Result<Arc<ProjectConfig>> {
    Ok(load_project(root)?.into())
}

pub(super) const HELP: &str = r"config: 設定スキーマ・実効値・由来・検証を扱います。
  otohane config schema [--kind work|profile|machine|se-library|se-labels] [--json]
  otohane config show <WORK> [--json]
  otohane config explain <WORK> [KEY] [--json]
  otohane config validate <WORK> --json [--expect-hash SHA256]";

#[derive(Clone, Debug)]
pub(super) struct WorkTrackEntry {
    pub(super) id: String,
    pub(super) script: Option<String>,
}

#[derive(Clone, Debug)]
pub(super) struct WorkV1 {
    pub(super) root: PathBuf,
    pub(super) yaml_path: PathBuf,
    pub(super) work_id: String,
    pub(super) output: String,
    pub(super) preset: Preset,
    pub(super) extends: Option<String>,
    pub(super) cast: BTreeMap<String, CastMember>,
    pub(super) script: Option<String>,
    pub(super) se_libraries: Vec<String>,
    pub(super) se_labels: Option<String>,
    pub(super) analysis: PartialAnalysisParams,
    pub(super) editing: PartialEditingParams,
    pub(super) qc: PartialQcParams,
    pub(super) tracks: Vec<WorkTrackEntry>,
}

#[derive(Clone, Debug)]
pub(super) struct ResolvedWorkConfig {
    pub(super) settings: ResolvedSettings,
    pub(super) provenance: ConfigProvenance,
    pub(super) extends_path: Option<PathBuf>,
    pub(super) config_sha256: String,
}

#[derive(Clone, Debug)]
pub(super) struct WorkSeInfo {
    pub(super) root: PathBuf,
    pub(super) work_id: String,
    pub(super) output: PathBuf,
    pub(super) cast: BTreeMap<String, CastMember>,
    pub(super) script_template: Option<String>,
    pub(super) tracks: Vec<WorkTrackEntry>,
    pub(super) se_libraries: Vec<PathBuf>,
    pub(super) se_labels: Option<PathBuf>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct SeSection {
    libraries: Vec<String>,
    labels: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
enum TextOverride {
    #[default]
    Inherit,
    Clear,
    Set(String),
}

impl TextOverride {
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

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AudioSpec {
    recording_session: Option<String>,
    reference_lufs: Option<f64>,
    edit: Option<String>,
    delivery: Option<String>,
    processed: Option<String>,
    marker: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct AudioOverrides {
    recording_session: Option<String>,
    reference_lufs: Option<f64>,
    edit: TextOverride,
    delivery: TextOverride,
    processed: TextOverride,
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

    fn validate_paths(&self, scope: &str, track_id: &str, speaker: Option<&str>) -> io::Result<()> {
        for (role, value) in [
            ("edit", self.edit.as_deref()),
            ("delivery", self.delivery.as_deref()),
            ("processed", self.processed.as_deref()),
            ("marker", self.marker.as_deref()),
        ] {
            if let Some(raw) = value {
                if raw.trim().is_empty() {
                    return Err(invalid(format!("{scope}.{role} must not be empty")));
                }
                let expanded = match speaker {
                    Some(name) => raw.replace("{speaker}", name),
                    None => raw.to_owned(),
                };
                expand_track_path(&expanded, track_id)?;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MarkerDetectionSpec {
    threshold: f64,
    #[expect(
        dead_code,
        reason = "Validated structurally via serde deny_unknown_fields to match Work::load"
    )]
    min_gap_frames: usize,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RecordingSpec {
    mute: Option<Vec<Role>>,
    marker_detection: Option<MarkerDetectionSpec>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ReferenceSpec {
    id: String,
    audio: String,
    #[expect(
        dead_code,
        reason = "Validated structurally via serde deny_unknown_fields to match Work::load"
    )]
    #[serde(default)]
    note: Option<String>,
    #[serde(default)]
    kind: Option<ReferenceKind>,
    #[serde(default)]
    track: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TrackOverrides {
    id: String,
    #[serde(default)]
    script: TextOverride,
    #[serde(default)]
    audio: Option<AudioOverrides>,
    #[serde(default)]
    voices: Option<BTreeMap<String, AudioOverrides>>,
    #[serde(default)]
    voices_template: Option<AudioOverrides>,
    #[serde(default)]
    overlay_gain_db: Option<f64>,
}

const WORK_V1_ALLOWED_KEYS: &[&str] = &[
    "schema",
    "work_id",
    "output",
    "preset",
    "extends",
    "cast",
    "script",
    "audio",
    "se",
    "recording",
    "analysis",
    "editing",
    "qc",
    "tracks",
    "references",
];

fn validate_finite_ref(scope: &str, reference_lufs: Option<f64>) -> io::Result<()> {
    if reference_lufs.is_some_and(|v| !v.is_finite()) {
        return Err(invalid(format!("{scope}: reference_lufs must be finite")));
    }
    Ok(())
}

fn validate_no_placeholders(field: &str, text: &str) -> io::Result<()> {
    if text.contains(['{', '}']) {
        return Err(invalid(format!(
            "otohane.yaml {field} must not contain placeholders"
        )));
    }
    Ok(())
}

pub(super) fn read_work_yaml(work_dir: &Path) -> io::Result<(PathBuf, PathBuf, Value)> {
    let resolved_dir = resolve_input(work_dir)?;
    let meta = fs::symlink_metadata(&resolved_dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(invalid(format!(
            "work directory must be a non-symlink directory: {}",
            work_dir.display()
        )));
    }
    let root = fs::canonicalize(&resolved_dir)?;
    let yaml_path = resolve_input(&root.join("otohane.yaml"))
        .map_err(|_| invalid(format!("missing otohane.yaml in {}", root.display())))?;
    let yaml_meta = fs::symlink_metadata(&yaml_path)?;
    if yaml_meta.file_type().is_symlink() || !yaml_meta.is_file() {
        return Err(invalid(format!(
            "otohane.yaml must be a regular non-symlink file: {}",
            yaml_path.display()
        )));
    }
    let source = fs::read_to_string(&yaml_path)?;
    let source = source.strip_prefix('\u{feff}').unwrap_or(&source);
    let doc = parse_yaml_to_json(source)?;
    Ok((root, yaml_path, doc))
}

pub(super) fn load_work_v1(work_dir: &Path) -> io::Result<WorkV1> {
    let (root, yaml_path, doc) = read_work_yaml(work_dir)?;
    parse_work_v1(root, yaml_path, &doc)
}

fn parse_work_v1(root: PathBuf, yaml_path: PathBuf, doc: &Value) -> io::Result<WorkV1> {
    let map = doc
        .as_object()
        .ok_or_else(|| invalid("otohane.yaml must be a YAML mapping"))?;
    let schema = map
        .get("schema")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("otohane.yaml is missing schema: otohane.work.v1"))?;
    if schema != WORK_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported work schema {schema:?}, expected {WORK_SCHEMA_VERSION:?}"
        )));
    }
    for key in map.keys() {
        if !WORK_V1_ALLOWED_KEYS.contains(&key.as_str()) {
            return Err(invalid(format!(
                "unknown top-level key in otohane.yaml: {key:?}"
            )));
        }
    }

    let work_id = map
        .get("work_id")
        .and_then(Value::as_str)
        .ok_or_else(|| invalid("otohane.yaml requires string work_id"))?
        .to_owned();
    validate_identifier(&work_id)?;

    let output = match map.get("output") {
        None => "build".to_owned(),
        Some(Value::String(text)) if !text.trim().is_empty() => {
            validate_no_placeholders("output", text)?;
            text.clone()
        }
        _ => return Err(invalid("otohane.yaml output must be a non-empty string")),
    };

    let preset = match map.get("preset") {
        None => Preset::Default,
        Some(Value::String(name)) => Preset::parse(name).or_invalid()?,
        _ => return Err(invalid("otohane.yaml preset must be a string")),
    };

    let extends = match map.get("extends") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.trim().is_empty() => {
            validate_no_placeholders("extends", path)?;
            Some(path.clone())
        }
        _ => return Err(invalid("otohane.yaml extends must be a non-empty string")),
    };

    let cast: BTreeMap<String, CastMember> = match map.get("cast") {
        None => BTreeMap::new(),
        Some(value) => parse_cast_value(value)?,
    };

    let script = match map.get("script") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.trim().is_empty() => Some(path.clone()),
        _ => return Err(invalid("otohane.yaml script must be a non-empty string")),
    };

    let audio: AudioSpec = match map.get("audio") {
        None | Some(Value::Null) => AudioSpec::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    validate_finite_ref("audio", audio.reference_lufs)?;

    let recording: RecordingSpec = match map.get("recording") {
        None | Some(Value::Null) => RecordingSpec::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    if let Some(marker) = recording.marker_detection {
        if !marker.threshold.is_finite() || marker.threshold <= 0.0 {
            return Err(invalid("invalid Marker pulse threshold"));
        }
    }
    if let Some(roles) = &recording.mute {
        if roles.iter().copied().collect::<HashSet<_>>().len() != roles.len() {
            return Err(invalid("duplicate mute role"));
        }
    }

    let se: SeSection = match map.get("se") {
        None | Some(Value::Null) => SeSection::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    for lib in &se.libraries {
        if lib.trim().is_empty() {
            return Err(invalid(
                "otohane.yaml se.libraries entries must be non-empty",
            ));
        }
        validate_no_placeholders("se.libraries", lib)?;
    }
    if let Some(labels) = se.labels.as_deref() {
        if labels.trim().is_empty() {
            return Err(invalid("otohane.yaml se.labels must be non-empty"));
        }
        validate_no_placeholders("se.labels", labels)?;
    }

    let analysis: PartialAnalysisParams = match map.get("analysis") {
        None => PartialAnalysisParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    let editing: PartialEditingParams = match map.get("editing") {
        None => PartialEditingParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    let qc: PartialQcParams = match map.get("qc") {
        None => PartialQcParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };

    let (tracks, track_ids) = parse_tracks_array(
        map.get("tracks"),
        &cast,
        script.as_deref(),
        &audio,
        &recording,
    )?;

    let references: Vec<ReferenceSpec> = match map.get("references") {
        None => Vec::new(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    validate_references(&references, &track_ids)?;

    Ok(WorkV1 {
        root,
        yaml_path,
        work_id,
        output,
        preset,
        extends,
        cast,
        script,
        se_libraries: se.libraries,
        se_labels: se.labels,
        analysis,
        editing,
        qc,
        tracks,
    })
}

fn validate_references(specs: &[ReferenceSpec], track_ids: &HashSet<String>) -> io::Result<()> {
    let mut ids = track_ids.clone();
    for spec in specs {
        validate_identifier(&spec.id)?;
        if !ids.insert(spec.id.clone()) {
            return Err(invalid(format!(
                "reference {} repeats a track or reference id",
                spec.id
            )));
        }
        if spec.audio.trim().is_empty() {
            return Err(invalid(format!(
                "reference {}: audio must not be empty",
                spec.id
            )));
        }
        validate_no_placeholders("references.audio", &spec.audio)?;
        match (spec.kind, spec.track.as_deref()) {
            (Some(ReferenceKind::AlternateTake), Some(track)) if track_ids.contains(track) => {}
            (Some(ReferenceKind::AlternateTake), _) => {
                return Err(invalid(format!(
                    "reference {}: alternate_take requires a declared track",
                    spec.id
                )))
            }
            (_, Some(_)) => {
                return Err(invalid(format!(
                    "reference {}: track is only allowed for alternate_take",
                    spec.id
                )))
            }
            _ => {}
        }
    }
    Ok(())
}

fn voice_specs(
    common: &AudioSpec,
    cast: &BTreeMap<String, CastMember>,
    track: &TrackOverrides,
) -> BTreeMap<String, AudioSpec> {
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

fn parse_tracks_array(
    value: Option<&Value>,
    cast: &BTreeMap<String, CastMember>,
    work_script: Option<&str>,
    common_audio: &AudioSpec,
    recording: &RecordingSpec,
) -> io::Result<(Vec<WorkTrackEntry>, HashSet<String>)> {
    let items = value
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("otohane.yaml tracks must be a non-empty list"))?;
    if items.is_empty() {
        return Err(invalid("otohane.yaml tracks must not be empty"));
    }
    let mute_delivery = recording
        .mute
        .as_ref()
        .is_some_and(|roles| roles.contains(&Role::Delivery));
    let mut tracks = Vec::with_capacity(items.len());
    let mut seen_ids = HashSet::with_capacity(items.len());
    for item in items {
        let track: TrackOverrides = match item {
            Value::String(id) => TrackOverrides {
                id: id.clone(),
                ..TrackOverrides::default()
            },
            Value::Object(_) => serde_json::from_value(item.clone()).or_invalid()?,
            _ => return Err(invalid("track entry must be a string or mapping")),
        };
        validate_identifier(&track.id)?;
        if !seen_ids.insert(track.id.clone()) {
            return Err(invalid(format!("duplicate track: {}", track.id)));
        }
        if let TextOverride::Set(path) = &track.script {
            if path.trim().is_empty() {
                return Err(invalid("track script must be a non-empty string"));
            }
        }
        if let Some(effective_script) = track.script.clone().apply(work_script.map(str::to_owned)) {
            expand_track_path(&effective_script, &track.id)?;
        }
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
                validate_identifier(speaker)?;
                if !cast.is_empty() && !cast.contains_key(speaker) {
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
        } else if track.voices_template.is_some() && cast.is_empty() {
            return Err(invalid("voices_template requires cast or voices"));
        }
        if let Some(db) = track.overlay_gain_db {
            if !OVERLAY_GAIN_DB.contains(&db) {
                return Err(invalid(format!(
                    "track {}: overlay_gain_db must be finite and between -144.0 and 0.0",
                    track.id
                )));
            }
        }

        let voices_map = voice_specs(common_audio, cast, &track);
        if voices_map.is_empty() {
            let effective = common_audio.clone().overlay(track.audio.as_ref());
            effective.validate_paths(&format!("track {}.audio", track.id), &track.id, None)?;
            if mute_delivery && effective.delivery.is_none() {
                return Err(invalid("mute delivery requires audio.delivery"));
            }
            if effective.marker.is_some() && recording.marker_detection.is_none() {
                return Err(invalid(format!(
                    "track {}: audio.marker requires explicit recording.marker_detection settings in otohane.yaml",
                    track.id
                )));
            }
        } else {
            for (speaker, effective) in &voices_map {
                effective.validate_paths(
                    &format!("track {}.voices.{speaker}", track.id),
                    &track.id,
                    Some(speaker),
                )?;
                if mute_delivery && effective.delivery.is_none() {
                    return Err(invalid("mute delivery requires audio.delivery"));
                }
                if effective.marker.is_some() && recording.marker_detection.is_none() {
                    return Err(invalid(format!(
                        "track {}: audio.marker requires explicit recording.marker_detection settings in otohane.yaml",
                        track.id
                    )));
                }
            }
        }

        let script = match track.script {
            TextOverride::Set(path) => Some(path),
            TextOverride::Inherit | TextOverride::Clear => None,
        };
        tracks.push(WorkTrackEntry {
            id: track.id,
            script,
        });
    }
    Ok((tracks, seen_ids))
}

pub(super) fn parse_cast_value(value: &Value) -> io::Result<BTreeMap<String, CastMember>> {
    let map = value
        .as_object()
        .ok_or_else(|| invalid("cast must be an object mapping speaker IDs to cast entries"))?;
    let mut cast = BTreeMap::new();
    for (id, entry) in map {
        validate_identifier(id)?;
        let member: CastMember = serde_json::from_value(entry.clone()).or_invalid()?;
        if member.name.trim().is_empty() {
            return Err(invalid(format!("cast.{id}.name must not be empty")));
        }
        if member
            .acting
            .as_deref()
            .is_some_and(|text| text.trim().is_empty())
        {
            return Err(invalid(format!("cast.{id}.acting must not be empty")));
        }
        cast.insert(id.clone(), member);
    }
    Ok(cast)
}

pub(super) fn extract_work_cast(
    work_dir: &Path,
) -> io::Result<Option<BTreeMap<String, CastMember>>> {
    let (_, _, doc) = read_work_yaml(work_dir)?;
    let map = doc
        .as_object()
        .ok_or_else(|| invalid("otohane.yaml must be a YAML mapping"))?;
    let Some(cast_value) = map.get("cast") else {
        return Ok(None);
    };
    let cast = parse_cast_value(cast_value)?;
    Ok((!cast.is_empty()).then_some(cast))
}

pub(super) fn extract_work_se_info(
    work_dir: &Path,
    require_labels: bool,
) -> io::Result<WorkSeInfo> {
    let work = load_work_v1(work_dir)?;
    let se_libraries = work
        .se_libraries
        .iter()
        .map(|raw| resolve_work_path(&work.root, raw))
        .collect::<io::Result<Vec<_>>>()?;
    let se_labels = match work.se_labels.as_deref() {
        Some(raw) => match resolve_work_path(&work.root, raw) {
            Ok(path) => Some(path),
            Err(error) if !require_labels && error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        },
        None => None,
    };
    let output = work.root.join(&work.output);
    Ok(WorkSeInfo {
        root: work.root,
        work_id: work.work_id,
        output,
        cast: work.cast,
        script_template: work.script,
        tracks: work.tracks,
        se_libraries,
        se_labels,
    })
}

fn resolve_work_path(root: &Path, raw: &str) -> io::Result<PathBuf> {
    let resolved = resolve_input(&root.join(raw))?;
    let meta = fs::symlink_metadata(&resolved)?;
    if meta.file_type().is_symlink() {
        return Err(invalid(format!(
            "symlink is not allowed: {}",
            resolved.display()
        )));
    }
    fs::canonicalize(&resolved)
}

pub(super) fn resolve_work_v1(work: &WorkV1) -> io::Result<ResolvedWorkConfig> {
    let profile_loaded = match &work.extends {
        Some(rel) => {
            let path = resolve_work_path(&work.root, rel)?;
            let doc = ProfileDocument::load(&path).or_invalid()?;
            Some((path, doc))
        }
        None => None,
    };

    let (settings, provenance) = resolve_settings(
        work.preset,
        profile_loaded.as_ref().map(|(path, doc)| doc.layer(path)),
        SettingsLayer {
            origin: ValueOrigin::Work(work.yaml_path.clone()),
            analysis: &work.analysis,
            editing: &work.editing,
            qc: &work.qc,
        },
    )
    .or_invalid()?;

    let hash_payload = serde_json::to_vec(&json!({
        "schema": WORK_SCHEMA_VERSION,
        "effective": &settings,
    }))
    .or_invalid()?;
    let config_sha256 = sha256_hex(hash_payload);

    Ok(ResolvedWorkConfig {
        settings,
        provenance,
        extends_path: profile_loaded.map(|(path, _)| path),
        config_sha256,
    })
}

fn schema_for_kind(kind: SchemaKind) -> Value {
    match kind {
        SchemaKind::Work => work_schema(),
        SchemaKind::Profile => profile_schema(),
        SchemaKind::Machine => machine_schema(),
        SchemaKind::SeLibrary => se_library_schema(),
        SchemaKind::SeLabels => se_labels_schema(),
    }
}

fn show_payload(work_dir: &Path) -> io::Result<Value> {
    let work = load_work_v1(work_dir)?;
    let resolved = resolve_work_v1(&work)?;
    Ok(json!({
        "schema": "otohane.config-show.v1",
        "work_id": work.work_id,
        "work_yaml": work.yaml_path,
        "preset": work.preset.as_str(),
        "extends": resolved.extends_path,
        "config_sha256": resolved.config_sha256,
        "settings": resolved.settings,
        "provenance": resolved.provenance,
    }))
}

fn explain_payload(work_dir: &Path, key: Option<&str>) -> io::Result<Value> {
    let work = load_work_v1(work_dir)?;
    let resolved = resolve_work_v1(&work)?;
    match key {
        Some(target) => {
            if let Some(entry) = resolved.provenance.get(target) {
                return Ok(json!({
                    "schema": "otohane.config-explain.v1",
                    "work_id": work.work_id,
                    "work_yaml": work.yaml_path,
                    "key": target,
                    "value": entry.value,
                    "origin": entry.origin,
                }));
            }
            let prefix = format!("{target}.");
            let matched: BTreeMap<_, _> = resolved
                .provenance
                .entries
                .iter()
                .filter(|(k, _)| k.starts_with(&prefix))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            if matched.is_empty() {
                return Err(invalid(format!("unknown config key: {target}")));
            }
            Ok(json!({
                "schema": "otohane.config-explain.v1",
                "work_id": work.work_id,
                "work_yaml": work.yaml_path,
                "prefix": target,
                "entries": matched,
            }))
        }
        None => Ok(json!({
            "schema": "otohane.config-explain.v1",
            "work_id": work.work_id,
            "work_yaml": work.yaml_path,
            "preset": work.preset.as_str(),
            "extends": resolved.extends_path,
            "entries": resolved.provenance.entries,
        })),
    }
}

fn validate_explicit_se_libraries(work: &WorkV1) -> io::Result<()> {
    for raw in &work.se_libraries {
        let path = resolve_work_path(&work.root, raw)?;
        if !fs::metadata(&path)?.is_file() {
            return Err(invalid(format!(
                "SE library must be a regular non-symlink file: {}",
                path.display()
            )));
        }
        otohane_io::se::library::LoadedSeLibrary::load_for_work(&path)?;
    }
    Ok(())
}

pub(super) fn run(args: &[String], json: bool) -> io::Result<Value> {
    match ConfigCommand::parse(args, json)? {
        ConfigCommand::Schema { kind } => Ok(schema_for_kind(kind)),
        ConfigCommand::Show { work } => show_payload(&work),
        ConfigCommand::Explain { work, key } => explain_payload(&work, key.as_deref()),
        ConfigCommand::Validate { work, expect_hash } => {
            validate_payload(&work, expect_hash.as_deref())
        }
    }
}

fn validate_payload(work: &Path, expect_hash: Option<&str>) -> io::Result<Value> {
    let parsed = load_work_v1(work)?;
    let resolved = resolve_work_v1(&parsed)?;
    validate_explicit_se_libraries(&parsed)?;
    if expect_hash.is_some_and(|expected| expected != resolved.config_sha256) {
        return Err(invalid(format!(
            "config hash mismatch: {}",
            resolved.config_sha256
        )));
    }
    Ok(json!({
        "valid": true,
        "schema": WORK_SCHEMA_VERSION,
        "config_sha256": resolved.config_sha256,
        "effective": resolved.settings,
        "provenance": resolved.provenance,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_foundation::config::{
        schema::{SE_LABELS_SCHEMA_VERSION, SE_LIBRARY_SCHEMA_VERSION},
        MACHINE_SCHEMA_VERSION, PROFILE_SCHEMA_VERSION,
    };

    #[test]
    fn schema_kinds_return_rust_generated_schemas() {
        assert_eq!(
            schema_for_kind(SchemaKind::Work)["properties"]["schema"]["const"],
            WORK_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(SchemaKind::Profile)["properties"]["schema"]["const"],
            PROFILE_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(SchemaKind::Machine)["properties"]["schema"]["const"],
            MACHINE_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(SchemaKind::SeLibrary)["properties"]["schema"]["const"],
            SE_LIBRARY_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(SchemaKind::SeLabels)["properties"]["schema"]["const"],
            SE_LABELS_SCHEMA_VERSION
        );
    }

    #[test]
    fn show_and_explain_trace_four_layer_precedence_and_reject_unknown_keys() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let work = root.join("work");
        fs::create_dir_all(&work).expect("mkdir work");
        let profile = root.join("studio.profile.toml");
        fs::write(
            &profile,
            r#"
schema = "otohane.profile.v1"

[analysis]
asr_prompt = "studio prompt"

[editing.voice]
overlay_gain_db = -8.0

[qc]
local_voice_diff_lu = 4.5
"#,
        )
        .expect("write profile");

        fs::write(
            work.join("otohane.yaml"),
            r#"
schema: otohane.work.v1
work_id: demo
output: build
preset: narration
extends: ../studio.profile.toml
qc:
  cross_track_diff_lu: 3.0
tracks:
  - id: Tr1
    script: script/Tr1.txt
    audio:
      edit: recording/Tr1.wav
"#,
        )
        .expect("write otohane.yaml");

        let shown = show_payload(&work).expect("show");
        assert_eq!(shown["schema"], "otohane.config-show.v1");
        assert_eq!(shown["preset"], "narration");
        assert_eq!(shown["settings"]["analysis"]["long_wait_s"], 3.0);
        assert_eq!(shown["settings"]["analysis"]["asr_prompt"], "studio prompt");
        assert_eq!(
            shown["settings"]["editing"]["voice"]["overlay_gain_db"],
            -8.0
        );
        assert_eq!(shown["settings"]["qc"]["local_voice_diff_lu"], 4.5);
        assert_eq!(shown["settings"]["qc"]["cross_track_diff_lu"], 3.0);

        let by_preset =
            explain_payload(&work, Some("editing.fade.quiet_crossfade_ms")).expect("preset key");
        assert_eq!(by_preset["value"], 80.0);
        assert_eq!(by_preset["origin"]["kind"], "preset");
        assert_eq!(by_preset["origin"]["source"], "narration");

        let by_profile =
            explain_payload(&work, Some("editing.voice.overlay_gain_db")).expect("profile key");
        assert_eq!(by_profile["value"], -8.0);
        assert_eq!(by_profile["origin"]["kind"], "profile");

        let by_work = explain_payload(&work, Some("qc.cross_track_diff_lu")).expect("work key");
        assert_eq!(by_work["value"], 3.0);
        assert_eq!(by_work["origin"]["kind"], "work");

        let by_default =
            explain_payload(&work, Some("editing.fade.cut_in_ms")).expect("default key");
        assert_eq!(by_default["value"], 48.0);
        assert_eq!(by_default["origin"]["kind"], "default");

        let section = explain_payload(&work, Some("editing.fade")).expect("section prefix");
        assert!(section["entries"]["editing.fade.cut_in_ms"].is_object());

        assert!(explain_payload(&work, Some("editing.nonexistent")).is_err());

        let bad_work = root.join("bad_work");
        fs::create_dir_all(&bad_work).expect("mkdir bad_work");
        fs::write(
            bad_work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: bad\nunknown_field: 1\ntracks: [Tr1]\n",
        )
        .expect("write bad yaml");
        assert!(show_payload(&bad_work).is_err());

        let hash = shown["config_sha256"].as_str().expect("config sha");
        assert_eq!(
            validate_payload(&work, Some(hash)).expect("validate v1 matching hash")["valid"],
            true
        );
        assert!(validate_payload(&work, Some(&"0".repeat(64))).is_err());
    }

    #[test]
    fn config_supports_yaml_block_scalars_anchors_and_location_independent_hash() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let work_a = root.join("dir_a/work");
        let work_b = root.join("dir_b/moved_work");
        fs::create_dir_all(&work_a).expect("mkdir work_a");
        fs::create_dir_all(&work_b).expect("mkdir work_b");

        let profile_toml = "schema = \"otohane.profile.v1\"\n[analysis]\nasr_prompt = \"base\"\n";
        fs::write(root.join("dir_a/profile.toml"), profile_toml).expect("write profile a");
        fs::write(root.join("dir_b/profile.toml"), profile_toml).expect("write profile b");

        let yaml = r#"
schema: otohane.work.v1
work_id: anchor_demo
preset: narration
extends: ../profile.toml
analysis:
  asr_prompt: |
    first line
    second line
audio: &base_audio
  edit: recording/{track}.wav
tracks:
  - id: Tr1
    audio: *base_audio
"#;
        fs::write(work_a.join("otohane.yaml"), yaml).expect("write yaml a");
        fs::write(work_b.join("otohane.yaml"), yaml).expect("write yaml b");

        let shown_a = show_payload(&work_a).expect("show a");
        let shown_b = show_payload(&work_b).expect("show b");
        assert_eq!(
            shown_a["settings"]["analysis"]["asr_prompt"],
            "first line\nsecond line\n"
        );
        assert_eq!(shown_a["config_sha256"], shown_b["config_sha256"]);
    }

    #[test]
    fn config_validation_reports_each_rejected_field() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_fields = "expected one of `recording_session`, `reference_lufs`, `edit`, `delivery`, `processed`, `marker`";
        let marker = "track Tr1: audio.marker requires explicit recording.marker_detection settings in otohane.yaml";
        for (yaml, message) in [
            (
                "audio: { bogus: x }\ntracks: [Tr1]",
                format!("unknown field `bogus`, {audio_fields}"),
            ),
            (
                "audio: x\ntracks: [Tr1]",
                "invalid type: string \"x\", expected struct AudioSpec".into(),
            ),
            (
                "recording: x\ntracks: [Tr1]",
                "invalid type: string \"x\", expected struct RecordingSpec".into(),
            ),
            (
                "se: x\ntracks: [Tr1]",
                "invalid type: string \"x\", expected struct SeSection".into(),
            ),
            (
                "cast: { a: { name: A, acting: ' ' } }\ntracks: [Tr1]",
                "cast.a.acting must not be empty".into(),
            ),
            (
                "output: 'build/{track}'\ntracks: [Tr1]",
                "otohane.yaml output must not contain placeholders".into(),
            ),
            (
                "extends: '{track}.toml'\ntracks: [Tr1]",
                "otohane.yaml extends must not contain placeholders".into(),
            ),
            ("tracks: [Tr1, Tr1]", "duplicate track: Tr1".into()),
            (
                "tracks: [{ id: Tr1, bogus: 1 }]",
                "unknown field `bogus`, expected one of `id`, `script`, `audio`, `voices`, `voices_template`, `overlay_gain_db`".into(),
            ),
            ("tracks: [{ audio: {} }]", "missing field `id`".into()),
            (
                "tracks: [{ id: Tr1, audio: { bogus: 1 } }]",
                format!("unknown field `bogus`, {audio_fields}"),
            ),
            (
                "tracks: [{ id: Tr1, audio: x }]",
                "invalid type: string \"x\", expected struct AudioOverrides".into(),
            ),
            (
                "tracks: [{ id: Tr1, voices: {}, overlay_gain_db: 2.0 }]",
                "empty voices".into(),
            ),
            (
                "cast: { a: { name: A } }\ntracks: [{ id: Tr1, voices: { b: {} } }]",
                "track Tr1: unknown voice speaker \"b\" not in cast".into(),
            ),
            (
                "tracks: [{ id: Tr1, voices: { 'b c': {} } }]",
                "invalid identifier: \"b c\"".into(),
            ),
            (
                "tracks: [{ id: Tr1, voices_template: {} }]",
                "voices_template requires cast or voices".into(),
            ),
            (
                "tracks: [{ id: Tr1, overlay_gain_db: 2.0 }]",
                "track Tr1: overlay_gain_db must be finite and between -144.0 and 0.0".into(),
            ),
            (
                "tracks: [{ id: Tr1, audio: { edit: ' ' } }]",
                "track Tr1.audio.edit must not be empty".into(),
            ),
            (
                "tracks: [{ id: Tr1, voices: { a: { edit: ' ' } } }]",
                "track Tr1.voices.a.edit must not be empty".into(),
            ),
            (
                "recording: { mute: [delivery] }\naudio: { edit: a.wav }\ntracks: [Tr1]",
                "mute delivery requires audio.delivery".into(),
            ),
            (
                "cast: { a: { name: A } }\nrecording: { mute: [delivery] }\naudio: { edit: '{speaker}.wav' }\ntracks: [Tr1]",
                "mute delivery requires audio.delivery".into(),
            ),
            (
                "audio: { edit: a.wav, marker: m.wav }\ntracks: [Tr1]",
                marker.into(),
            ),
            (
                "cast: { a: { name: A } }\naudio: { edit: '{speaker}.wav', marker: m.wav }\ntracks: [Tr1]",
                marker.into(),
            ),
            (
                "tracks: [Tr1]\nreferences: [x]",
                "invalid type: string \"x\", expected struct ReferenceSpec".into(),
            ),
            (
                "tracks: [Tr1]\nreferences: [{ id: r, audio: r.wav, bogus: 1 }]",
                "unknown field `bogus`, expected one of `id`, `audio`, `note`, `kind`, `track`".into(),
            ),
            (
                "tracks: [Tr1]\nreferences: [{ id: r, audio: r.wav, kind: alternate_take, track: No }]",
                "reference r: alternate_take requires a declared track".into(),
            ),
            (
                "tracks: [Tr1]\nreferences: [{ id: r, audio: r.wav, track: Tr1 }]",
                "reference r: track is only allowed for alternate_take".into(),
            ),
        ] {
            fs::write(
                dir.path().join("otohane.yaml"),
                format!("schema: otohane.work.v1\nwork_id: d\n{yaml}\n"),
            )
            .expect("write yaml");
            assert_eq!(
                load_work_v1(dir.path()).expect_err(yaml).to_string(),
                message,
                "{yaml}"
            );
        }
        fs::write(
            dir.path().join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: d\naudio: { edit: a.wav, marker: m.wav }\ntracks: [{ id: Tr1, audio: { marker: null } }]\n",
        )
        .expect("write yaml");
        load_work_v1(dir.path()).expect("a null override clears the common marker");
    }

    #[test]
    fn resolve_work_path_normalizes_nfc_nfd_and_rejects_symlinks() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");
        let nfc_name = "プロファイル.toml";
        let nfd_name = "フ\u{309a}ロファイル.toml";
        let target = root.join(nfc_name);
        fs::write(&target, "schema = \"otohane.profile.v1\"\n").expect("write profile");

        let resolved = resolve_work_path(&root, nfd_name).expect("resolve nfd against nfc");
        assert_eq!(resolved, fs::canonicalize(&target).expect("canonicalize"));

        #[cfg(unix)]
        {
            let link = root.join("link.toml");
            #[expect(clippy::disallowed_methods, reason = "exercise symlink rejection")]
            std::os::unix::fs::symlink(&target, &link).expect("create symlink");
            assert!(resolve_work_path(&root, "link.toml").is_err());
        }
    }

    #[test]
    fn config_validate_rejects_top_level_nulls_matching_work_load_and_preserves_tristate_and_se_null(
    ) {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");

        for field in [
            "output",
            "preset",
            "cast",
            "analysis",
            "editing",
            "qc",
            "references",
        ] {
            let work = root.join(format!("null_{field}"));
            fs::create_dir_all(&work).expect("mkdir");
            fs::write(
                work.join("otohane.yaml"),
                format!("schema: otohane.work.v1\nwork_id: demo\n{field}: null\ntracks: [Tr1]\n"),
            )
            .expect("write yaml");
            assert!(
                validate_payload(&work, None).is_err(),
                "expected config validate to reject top-level `{field}: null`"
            );
        }

        let valid_nulls = root.join("valid_nulls");
        fs::create_dir_all(&valid_nulls).expect("mkdir valid_nulls");
        fs::write(
            valid_nulls.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "se: null\n",
                "analysis:\n",
                "  asr_prompt: null\n",
                "editing:\n",
                "  pause:\n",
                "    min_s: null\n",
                "    max_s: null\n",
                "  voice:\n",
                "    target_lufs: null\n",
                "tracks: [Tr1]\n",
            ),
        )
        .expect("write valid_nulls yaml");
        assert_eq!(
            validate_payload(&valid_nulls, None)
                .expect("tri-state child nulls and se: null remain valid")["valid"],
            true
        );
    }

    #[test]
    fn config_validate_rejects_non_finite_yaml_numbers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");

        for (name, snippet) in [
            ("nan_ref", "audio:\n  reference_lufs: .nan\n"),
            ("inf_target", "editing:\n  voice:\n    target_lufs: .inf\n"),
            ("neg_inf_pause", "editing:\n  pause:\n    min_s: -.inf\n"),
        ] {
            let work = root.join(name);
            fs::create_dir_all(&work).expect("mkdir");
            fs::write(
                work.join("otohane.yaml"),
                format!("schema: otohane.work.v1\nwork_id: demo\n{snippet}tracks: [Tr1]\n"),
            )
            .expect("write yaml");
            assert!(
                validate_payload(&work, None).is_err(),
                "expected config validate to reject {name}"
            );
        }
    }

    #[test]
    fn config_validate_checks_explicit_se_libraries_existence_and_structure() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path().canonicalize().expect("canonicalize");

        let missing_work = root.join("missing_lib");
        fs::create_dir_all(&missing_work).expect("mkdir missing_lib");
        fs::write(
            missing_work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nse:\n  libraries: [missing.yaml]\ntracks: [Tr1]\n",
        )
        .expect("write missing_lib yaml");
        assert!(validate_payload(&missing_work, None).is_err());

        let directory_work = root.join("directory_lib");
        fs::create_dir_all(directory_work.join("lib")).expect("mkdir directory_lib");
        fs::write(
            directory_work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nse:\n  libraries: [lib]\ntracks: [Tr1]\n",
        )
        .expect("write directory_lib yaml");
        assert_eq!(
            validate_payload(&directory_work, None)
                .expect_err("directory library")
                .to_string(),
            format!(
                "SE library must be a regular non-symlink file: {}",
                directory_work.join("lib").display()
            )
        );

        let malformed_work = root.join("malformed_lib");
        fs::create_dir_all(&malformed_work).expect("mkdir malformed_lib");
        fs::write(
            malformed_work.join("bad_lib.yaml"),
            "schema: wrong.schema.v0\nid: bad\nassets: []\n",
        )
        .expect("write bad_lib");
        fs::write(
            malformed_work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nse:\n  libraries: [bad_lib.yaml]\ntracks: [Tr1]\n",
        )
        .expect("write malformed_lib yaml");
        assert!(validate_payload(&malformed_work, None).is_err());

        let valid_work = root.join("valid_lib");
        fs::create_dir_all(&valid_work).expect("mkdir valid_lib");
        fs::write(
            valid_work.join("good_lib.yaml"),
            "schema: otohane.se-library.v1\nid: good\nassets: []\n",
        )
        .expect("write good_lib");
        fs::write(
            valid_work.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\nse:\n  libraries: [good_lib.yaml]\ntracks: [Tr1]\n",
        )
        .expect("write valid_lib yaml");
        assert_eq!(
            validate_payload(&valid_work, None)
                .expect("valid explicit SE library passes config validate")["valid"],
            true
        );
    }
}
