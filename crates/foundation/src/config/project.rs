use super::{Aliases, Vocabulary};
use fancy_regex::Regex;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, sync::Arc};

#[derive(Default, Debug, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct RuleFile {
    pub labels: Vec<String>,
    pub cues: Vec<String>,
    pub tokens: Vec<String>,
    pub patterns: Vec<String>,
}

#[derive(Default, Debug, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Profile {
    pub structure: Structure,
    pub nonverbal: RuleFile,
    pub reading_aliases: Aliases,
    pub se_categories: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local_voice_diff_lu: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cross_track_diff_lu: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub long_wait_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub asr_prompt: Option<String>,
}

#[derive(Default, Debug, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Structure {
    pub retake: Retake,
}
#[derive(Default, Debug, Deserialize, Serialize, Clone)]
#[serde(default, deny_unknown_fields)]
pub struct Retake {
    pub markers: Option<Vec<String>>,
}

#[derive(Default, Debug, Clone)]
pub struct ProjectConfig {
    pub settings: Profile,
    pub vocabulary: Option<Arc<Vocabulary>>,
    pub patterns: Vec<Regex>,
    pub hash: String,
}

impl ProjectConfig {
    pub fn parse(source: &str) -> Result<Self, String> {
        let settings: Profile = toml::from_str(source).map_err(|e| e.to_string())?;
        let file = &settings.nonverbal;
        let mut strings = vec![];
        for list in [&file.labels, &file.cues, &file.tokens, &file.patterns] {
            strings.extend(list);
        }
        strings.extend(settings.asr_prompt.iter());
        strings.extend(
            settings
                .se_categories
                .keys()
                .chain(settings.se_categories.values()),
        );
        for (surface, aliases) in &settings.reading_aliases {
            strings.push(surface);
            strings.extend(aliases.keys().chain(aliases.values()));
        }
        if let Some(markers) = &settings.structure.retake.markers {
            if markers.is_empty()
                || markers
                    .iter()
                    .collect::<std::collections::HashSet<_>>()
                    .len()
                    != markers.len()
            {
                return Err("retake markers must be nonempty and unique".into());
            }
            strings.extend(markers);
        }
        if strings.iter().any(|v| v.trim().is_empty()) {
            return Err("empty project setting".into());
        }
        let patterns = file
            .patterns
            .iter()
            .map(|p| {
                Regex::new(&format!(r"\A(?:{p})\z")).map_err(|e| format!("nonverbal.patterns: {e}"))
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            settings,
            patterns,
            ..Self::default()
        })
    }

    pub(super) fn merge(&self, vocab: &mut Vocabulary) {
        if let Some(markers) = &self.settings.structure.retake.markers {
            vocab.retake_markers.clone_from(markers)
        }
        for (surface, entries) in &self.settings.reading_aliases {
            vocab
                .reading_aliases
                .entry(surface.clone())
                .or_default()
                .extend(entries.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn profiles_are_isolated() {
        let a = ProjectConfig::parse("[structure.retake]\nmarkers=['again']\n[nonverbal]\npatterns=['tap+']\n[reading_aliases]\n'日本'={'*'='にっぽん'}").unwrap();
        assert!(a.patterns[0].is_match("tapp").unwrap());
        let v = super::super::vocabulary_for(&a).unwrap();
        assert_eq!(v.retake_markers, ["again"]);
        assert_eq!(v.reading_alias("日本", "にほん"), Some("にっぽん"));
        assert_ne!(
            super::super::load_vocabulary().unwrap().retake_markers,
            ["again"]
        );
        assert!(ProjectConfig::parse("[nonverbal]\npatterns=['(']").is_err());
        assert!(ProjectConfig::parse("[unknown]").is_err());
    }
}
