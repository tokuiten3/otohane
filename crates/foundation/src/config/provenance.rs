use super::params::Preset;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(tag = "kind", content = "source", rename_all = "snake_case")]
pub enum ValueOrigin {
    Default,
    Preset(Preset),
    Profile(PathBuf),
    Work(PathBuf),
    Track(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct ProvenanceEntry {
    pub origin: ValueOrigin,
    pub value: serde_json::Value,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct ConfigProvenance {
    pub entries: BTreeMap<String, ProvenanceEntry>,
}

impl ConfigProvenance {
    pub fn record(
        &mut self,
        key: impl Into<String>,
        origin: ValueOrigin,
        value: serde_json::Value,
    ) {
        self.entries
            .insert(key.into(), ProvenanceEntry { origin, value });
    }

    pub fn get(&self, key: &str) -> Option<&ProvenanceEntry> {
        self.entries.get(key)
    }

    pub fn origin_of(&self, key: &str) -> Option<&ValueOrigin> {
        self.entries.get(key).map(|entry| &entry.origin)
    }

    pub fn keys_by_origin<'a>(&'a self, origin: &'a ValueOrigin) -> Vec<&'a str> {
        self.entries
            .iter()
            .filter_map(|(key, entry)| (&entry.origin == origin).then_some(key.as_str()))
            .collect()
    }
}
