pub mod machine;
pub mod params;
mod project;
pub mod provenance;
pub mod schema;
use crate::{diagnostics::quoted, Error, Result};
pub use machine::{
    AsrProviderEntry, AsrProviderKind, AsrRoutingConfig, FallbackPolicy, MachineConfig,
    MachinePaths, MACHINE_CONFIG_FILE, MACHINE_SCHEMA_VERSION, STATE_DIR,
};
pub use params::{
    AnalysisParams, CastMember, ContinuousSeOnset, EditingParams, FadeParams, NonverbalParams,
    PauseParams, Preset, ProfileDocument, QcParams, ResolvedSettings, SeEditingParams, StageHashes,
    VoiceParams, DECLICK_MS, MIN_LONG_WAIT_SECONDS, PROFILE_SCHEMA_VERSION, SOLO_SPEAKER_ID,
    WORK_SCHEMA_VERSION,
};
pub use project::{Profile, ProjectConfig};
pub use provenance::{ConfigProvenance, ProvenanceEntry, ValueOrigin};
use serde_json::{Map, Value};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
};

pub const VOCABULARY_SCHEMA_VERSION: &str = "vocabulary-1";

#[derive(Clone, Debug, PartialEq)]
pub struct Vocabulary {
    pub schema_version: String,
    pub retake_markers: Vec<String>,
    pub reading_aliases: BTreeMap<String, BTreeMap<String, String>>,
}

impl Vocabulary {
    pub fn is_shipped(&self) -> bool {
        static SHIPPED: LazyLock<Vocabulary> = LazyLock::new(|| {
            std::str::from_utf8(Resource::Vocabulary.embedded())
                .map_err(|e| err(e.to_string()))
                .and_then(vocabulary_from_toml)
                .expect("embedded vocabulary")
        });
        *self == *SHIPPED
    }
    pub fn reading_alias(&self, surface: &str, kana: &str) -> Option<&str> {
        let aliases = self.reading_aliases.get(surface)?;
        aliases
            .get(kana)
            .or_else(|| aliases.get("*"))
            .map(String::as_str)
            .filter(|&alias| alias != kana)
    }
}

fn err(s: impl Into<String>) -> Error {
    Error::new("VocabularyError", s)
}
fn table<'a>(p: &'a Map<String, Value>, key: &str, path: &str) -> Result<&'a Map<String, Value>> {
    p.get(key)
        .and_then(Value::as_object)
        .ok_or_else(|| err(format!("{path} must be a table")))
}
fn reject(p: &Map<String, Value>, known: &[&str], path: &str) -> Result {
    for k in p.keys() {
        if !known.contains(&k.as_str()) {
            return Err(err(format!("{path} has unknown key {}", quoted(k))));
        }
    }
    Ok(())
}
fn text(p: &Map<String, Value>, k: &str, path: &str) -> Result<String> {
    p.get(k)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| err(format!("{path}.{k} must be a non-empty string")))
}
fn texts(p: &Map<String, Value>, k: &str, path: &str) -> Result<Vec<String>> {
    let a = p
        .get(k)
        .and_then(Value::as_array)
        .filter(|a| !a.is_empty())
        .ok_or_else(|| err(format!("{path}.{k} must be a non-empty array of strings")))?;
    let out = a
        .iter()
        .map(|value| {
            value
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| err(format!("{path}.{k} entries must be non-empty strings")))
        })
        .collect::<Result<Vec<_>>>()?;
    if out.iter().collect::<HashSet<_>>().len() != out.len() {
        return Err(err(format!("{path}.{k} entries must be unique")));
    }
    Ok(out)
}
pub fn parse_vocabulary(document: &Value) -> Result<Vocabulary> {
    let d = document
        .as_object()
        .ok_or_else(|| err("vocabulary must be a table"))?;
    reject(
        d,
        &["schema_version", "structure", "reading_aliases"],
        "vocabulary",
    )?;
    let schema_version = text(d, "schema_version", "vocabulary")?;
    if schema_version != VOCABULARY_SCHEMA_VERSION {
        return Err(err(format!(
            "unsupported vocabulary schema_version {}",
            quoted(&schema_version)
        )));
    }
    let s = table(d, "structure", "structure")?;
    reject(s, &["retake"], "structure")?;
    let r = table(s, "retake", "structure.retake")?;
    reject(r, &["markers"], "structure.retake")?;
    let retake_markers = texts(r, "markers", "structure.retake")?;
    let reading_aliases = parse_aliases(d)?;
    Ok(Vocabulary {
        schema_version,
        retake_markers,
        reading_aliases,
    })
}

type Aliases = BTreeMap<String, BTreeMap<String, String>>;
fn parse_aliases(d: &Map<String, Value>) -> Result<Aliases> {
    let mut reading_aliases = BTreeMap::new();
    if let Some(aliases) = d.get("reading_aliases") {
        let aliases = aliases
            .as_object()
            .ok_or_else(|| err("reading_aliases must be a table"))?;
        for surface in aliases.keys() {
            let path = format!("reading_aliases.{}", quoted(surface));
            let readings = table(aliases, surface, &path)?;
            let entries = readings
                .keys()
                .map(|kana| Ok((kana.clone(), text(readings, kana, &path)?)))
                .collect::<Result<BTreeMap<_, _>>>()?;
            reading_aliases.insert(surface.clone(), entries);
        }
    }
    Ok(reading_aliases)
}

fn vocabulary_field(value: toml::Value) -> Value {
    match value {
        toml::Value::String(text) => Value::String(text),
        toml::Value::Array(items) => {
            Value::Array(items.into_iter().map(vocabulary_field).collect())
        }
        toml::Value::Table(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(k, v)| (k, vocabulary_field(v)))
                .collect(),
        ),
        _ => Value::Null,
    }
}
mod resources;
pub use resources::{machine_home, Resource};

pub fn load_vocabulary() -> Result<Arc<Vocabulary>> {
    load_vocabulary_at(&Resource::Vocabulary.resolve().map_err(err)?)
}
pub fn base_vocabulary_for(config: &ProjectConfig) -> Result<Arc<Vocabulary>> {
    config.vocabulary.clone().map_or_else(load_vocabulary, Ok)
}
pub fn vocabulary_for(config: &ProjectConfig) -> Result<Arc<Vocabulary>> {
    let base = base_vocabulary_for(config)?;
    if config.settings.structure.retake.markers.is_none()
        && config.settings.reading_aliases.is_empty()
    {
        return Ok(base);
    }
    let mut value = (*base).clone();
    config.merge(&mut value);
    Ok(Arc::new(value))
}
fn vocabulary_from_toml(source: &str) -> Result<Vocabulary> {
    let invalid = || err("vocabulary resource is not valid TOML");
    if source.starts_with('\u{feff}') {
        return Err(invalid());
    }
    let doc: toml::Value = source.parse().map_err(|_| invalid())?;
    parse_vocabulary(&vocabulary_field(doc))
}

pub fn load_vocabulary_at(path: &Path) -> Result<Arc<Vocabulary>> {
    type Cached = (PathBuf, String, Arc<Vocabulary>);
    static CACHE: Mutex<Option<Cached>> = Mutex::new(None);
    let source = std::fs::read(path).map_err(|e| err(format!("{}: {e}", path.display())))?;
    let source = crate::diagnostics::decode_utf8(source)
        .map_err(|e| err(format!("{}: {e}", path.display())))?;
    let mut cache = CACHE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((previous, content, vocab)) = &*cache {
        if previous == path && content == &source {
            return Ok(vocab.clone());
        }
    }
    let vocab =
        vocabulary_from_toml(&source).map_err(|e| err(format!("{}: {e}", path.display())))?;
    let result = Arc::new(vocab);
    *cache = Some((path.to_owned(), source, result.clone()));
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn changed_vocabulary_is_not_cached() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("vocabulary.toml");
        std::fs::write(&path, Resource::Vocabulary.embedded()).unwrap();
        assert!(load_vocabulary_at(&path).unwrap().is_shipped());
        assert!(load_vocabulary_at(&path).unwrap().is_shipped());
        std::fs::write(&path, "schema_version='invalid'").unwrap();
        assert!(load_vocabulary_at(&path).is_err());
    }
    #[test]
    fn validation_order() {
        let v = serde_json::json!({"bad": 1});
        assert!(parse_vocabulary(&v).unwrap_err().message.contains("bad"));
    }
}
