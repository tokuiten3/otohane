use super::{
    cli_args::{validate_identifier, yaml::parse_yaml_to_json, ConfigCommand, SchemaKind},
    invalid,
    util::{sha256_hex, InvalidResultExt},
};
use otohane_foundation::config::{
    params::{PartialAnalysisParams, PartialEditingParams, PartialQcParams, ResolvedSettings},
    schema::{machine_schema, profile_schema, se_labels_schema, se_library_schema, work_schema},
    CastMember, ConfigProvenance, Preset, ProfileDocument, ProjectConfig, WORK_SCHEMA_VERSION,
};
use otohane_io::work::profile::load_project;
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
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

pub(super) fn read_work_yaml(work_dir: &Path) -> io::Result<(PathBuf, PathBuf, Value)> {
    let meta = fs::symlink_metadata(work_dir)?;
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(invalid(format!(
            "work directory must be a non-symlink directory: {}",
            work_dir.display()
        )));
    }
    let root = fs::canonicalize(work_dir)?;
    let yaml_path = root.join("otohane.yaml");
    let yaml_meta = fs::symlink_metadata(&yaml_path)
        .map_err(|_| invalid(format!("missing otohane.yaml in {}", root.display())))?;
    if yaml_meta.file_type().is_symlink() || !yaml_meta.is_file() {
        return Err(invalid(format!(
            "otohane.yaml must be a regular non-symlink file: {}",
            yaml_path.display()
        )));
    }
    let source = fs::read_to_string(&yaml_path)?;
    let doc = parse_yaml_to_json(&source)?;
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
        None | Some(Value::Null) => "build".to_owned(),
        Some(Value::String(text)) if !text.trim().is_empty() => text.clone(),
        _ => return Err(invalid("otohane.yaml output must be a non-empty string")),
    };

    let preset = match map.get("preset") {
        None | Some(Value::Null) => Preset::Default,
        Some(Value::String(name)) => Preset::parse(name).or_invalid()?,
        _ => return Err(invalid("otohane.yaml preset must be a string")),
    };

    let extends = match map.get("extends") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.trim().is_empty() => Some(path.clone()),
        _ => return Err(invalid("otohane.yaml extends must be a non-empty string")),
    };

    let cast: BTreeMap<String, CastMember> = match map.get("cast") {
        None | Some(Value::Null) => BTreeMap::new(),
        Some(value) => parse_cast_value(value)?,
    };

    let script = match map.get("script") {
        None | Some(Value::Null) => None,
        Some(Value::String(path)) if !path.trim().is_empty() => Some(path.clone()),
        _ => return Err(invalid("otohane.yaml script must be a non-empty string")),
    };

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
    }
    if se.labels.as_deref().is_some_and(|s| s.trim().is_empty()) {
        return Err(invalid("otohane.yaml se.labels must be non-empty"));
    }

    let analysis: PartialAnalysisParams = match map.get("analysis") {
        None | Some(Value::Null) => PartialAnalysisParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    let editing: PartialEditingParams = match map.get("editing") {
        None | Some(Value::Null) => PartialEditingParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };
    let qc: PartialQcParams = match map.get("qc") {
        None | Some(Value::Null) => PartialQcParams::default(),
        Some(value) => serde_json::from_value(value.clone()).or_invalid()?,
    };

    let tracks = parse_tracks_array(map.get("tracks"))?;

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

fn parse_tracks_array(value: Option<&Value>) -> io::Result<Vec<WorkTrackEntry>> {
    let items = value
        .and_then(Value::as_array)
        .ok_or_else(|| invalid("otohane.yaml tracks must be a non-empty list"))?;
    if items.is_empty() {
        return Err(invalid("otohane.yaml tracks must not be empty"));
    }
    let mut tracks = Vec::with_capacity(items.len());
    for item in items {
        match item {
            Value::String(id) => {
                validate_identifier(id)?;
                tracks.push(WorkTrackEntry {
                    id: id.clone(),
                    script: None,
                });
            }
            Value::Object(obj) => {
                let id = obj
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid("track entry requires string id"))?;
                validate_identifier(id)?;
                let script = match obj.get("script") {
                    None | Some(Value::Null) => None,
                    Some(Value::String(path)) if !path.trim().is_empty() => Some(path.clone()),
                    _ => return Err(invalid("track script must be a non-empty string")),
                };
                tracks.push(WorkTrackEntry {
                    id: id.to_owned(),
                    script,
                });
            }
            _ => return Err(invalid("track entry must be a string or mapping")),
        }
    }
    Ok(tracks)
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
    let Some(cast_value) = map.get("cast").filter(|value| !value.is_null()) else {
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
    if raw.trim().is_empty() {
        return Err(invalid("path must not be empty"));
    }
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        root.join(path)
    };
    let meta = fs::symlink_metadata(&joined)?;
    if meta.file_type().is_symlink() {
        return Err(invalid(format!(
            "symlink is not allowed: {}",
            joined.display()
        )));
    }
    fs::canonicalize(&joined)
}

fn embedded_default_retake_markers() -> io::Result<Vec<String>> {
    let vocab = otohane_foundation::config::load_vocabulary().or_invalid()?;
    if vocab.retake_markers.is_empty() {
        return Err(invalid("embedded default retake_markers could not be read"));
    }
    Ok(vocab.retake_markers.clone())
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

    let default_markers = embedded_default_retake_markers()?;
    let (settings, provenance) = otohane_foundation::config::params::resolve_settings(
        work.preset,
        profile_loaded
            .as_ref()
            .map(|(path, doc)| (path.as_path(), doc)),
        Some(&work.yaml_path),
        (&work.analysis, &work.editing, &work.qc),
        default_markers,
    )
    .or_invalid()?;

    let hash_payload = serde_json::to_vec(&json!({
        "schema": WORK_SCHEMA_VERSION,
        "settings": &settings,
        "provenance": &provenance,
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

fn schema_for_kind(kind: Option<SchemaKind>) -> Value {
    match kind {
        None | Some(SchemaKind::Work) => work_schema(),
        Some(SchemaKind::Profile) => profile_schema(),
        Some(SchemaKind::Machine) => machine_schema(),
        Some(SchemaKind::SeLibrary) => se_library_schema(),
        Some(SchemaKind::SeLabels) => se_labels_schema(),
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

fn write_value(value: &Value, json: bool) {
    if json {
        super::write_stdout(&value.to_string());
    } else {
        super::write_stdout(&format!("{value:#}"));
    }
}

pub(super) fn run(args: &[String]) -> io::Result<i32> {
    let command = ConfigCommand::parse(args)?;
    match command {
        ConfigCommand::Schema { kind, json } => {
            let schema = schema_for_kind(kind);
            write_value(&schema, json);
        }
        ConfigCommand::Show { work, json } => {
            let payload = show_payload(&work)?;
            write_value(&payload, json);
        }
        ConfigCommand::Explain { work, key, json } => {
            let payload = explain_payload(&work, key.as_deref())?;
            write_value(&payload, json);
        }
        ConfigCommand::Validate {
            work,
            json,
            expect_hash,
        } => {
            if !work.is_dir() {
                return Err(invalid("missing work directory"));
            }
            if !work.join("otohane.yaml").is_file() {
                return Err(invalid("missing otohane.yaml"));
            }
            let parsed = load_work_v1(&work)?;
            let resolved = resolve_work_v1(&parsed)?;
            if expect_hash
                .as_deref()
                .is_some_and(|expected| expected != resolved.config_sha256)
            {
                return Err(invalid(format!(
                    "config hash mismatch: {}",
                    resolved.config_sha256
                )));
            }
            let payload = json!({
                "valid": true,
                "schema": WORK_SCHEMA_VERSION,
                "config_sha256": resolved.config_sha256,
                "effective": resolved.settings,
                "provenance": resolved.provenance,
            });
            write_value(&payload, json);
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_foundation::config::{
        schema::{SE_LABELS_SCHEMA_VERSION, SE_LIBRARY_SCHEMA_VERSION},
        MACHINE_SCHEMA_VERSION, PROFILE_SCHEMA_VERSION,
    };

    #[test]
    fn embedded_retake_markers_match_shipped_vocabulary() {
        let vocab = otohane_foundation::config::load_vocabulary().expect("load vocab");
        assert_eq!(
            embedded_default_retake_markers().expect("embedded markers"),
            vocab.retake_markers
        );
    }

    #[test]
    fn schema_kinds_return_rust_generated_schemas() {
        assert_eq!(
            schema_for_kind(None)["properties"]["schema"]["const"],
            WORK_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(Some(SchemaKind::Work))["properties"]["schema"]["const"],
            WORK_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(Some(SchemaKind::Profile))["properties"]["schema"]["const"],
            PROFILE_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(Some(SchemaKind::Machine))["properties"]["schema"]["const"],
            MACHINE_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(Some(SchemaKind::SeLibrary))["properties"]["schema"]["const"],
            SE_LIBRARY_SCHEMA_VERSION
        );
        assert_eq!(
            schema_for_kind(Some(SchemaKind::SeLabels))["properties"]["schema"]["const"],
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
        let work_s = work.to_string_lossy().into_owned();
        assert_eq!(
            run(&[
                "validate".to_owned(),
                work_s.clone(),
                "--json".to_owned(),
                "--expect-hash".to_owned(),
                hash.to_owned(),
            ])
            .expect("validate v1 matching hash"),
            0
        );
        assert!(run(&[
            "validate".to_owned(),
            work_s,
            "--json".to_owned(),
            "--expect-hash".to_owned(),
            "0".repeat(64),
        ])
        .is_err());
    }
}
