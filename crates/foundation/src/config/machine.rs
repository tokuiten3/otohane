use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const STATE_DIR: &str = ".otohane";
pub const MACHINE_CONFIG_FILE: &str = "config.toml";
pub const MACHINE_SCHEMA_VERSION: &str = "otohane.machine.v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FallbackPolicy {
    #[default]
    Fail,
    Next,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum AsrProviderKind {
    Openai,
    Gemini,
    OpenaiCompatible,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct MachinePaths {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ffmpeg: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub soundcraft: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_se_library: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AsrProviderEntry {
    pub provider: AsrProviderKind,
    pub model: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub api_key_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_level: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct AsrRoutingConfig {
    pub order: Vec<String>,
    pub when_unavailable: FallbackPolicy,
    pub providers: BTreeMap<String, AsrProviderEntry>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MachineConfig {
    pub schema: String,
    #[serde(default)]
    pub paths: MachinePaths,
    #[serde(default)]
    pub asr: AsrRoutingConfig,
}

impl Default for MachineConfig {
    fn default() -> Self {
        Self {
            schema: MACHINE_SCHEMA_VERSION.to_owned(),
            paths: MachinePaths::default(),
            asr: AsrRoutingConfig::default(),
        }
    }
}

impl MachineConfig {
    pub fn parse_toml(source: &str) -> Result<Self> {
        let source = source.strip_prefix('\u{feff}').unwrap_or(source);
        let config: Self = toml::from_str(source).map_err(|error| {
            Error::new("invalid_machine", format!("invalid config.toml: {error}"))
        })?;
        config.validate()?;
        Ok(config)
    }

    pub fn load_from_home(home: &Path) -> Result<Option<Self>> {
        let path = home.join(MACHINE_CONFIG_FILE);
        let bytes = match std::fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::new(
                    "invalid_machine",
                    format!("{}: {error}", path.display()),
                ))
            }
        };
        let text = crate::diagnostics::decode_utf8(bytes).map_err(|error| {
            Error::new("invalid_machine", format!("{}: {error}", path.display()))
        })?;
        Self::parse_toml(&text).map(Some)
    }

    pub fn validate(&self) -> Result<()> {
        let invalid = |msg: &str| Error::new("invalid_machine", msg);
        if self.schema != MACHINE_SCHEMA_VERSION {
            return Err(invalid("config.toml uses an unsupported schema version"));
        }
        for (label, value) in [
            ("paths.ffmpeg", self.paths.ffmpeg.as_deref()),
            ("paths.soundcraft", self.paths.soundcraft.as_deref()),
            (
                "paths.default_se_library",
                self.paths.default_se_library.as_deref(),
            ),
        ] {
            if value.is_some_and(|text| text.trim().is_empty()) {
                return Err(Error::new(
                    "invalid_machine",
                    format!("{label} must be a non-empty path"),
                ));
            }
        }
        for name in &self.asr.order {
            if !self.asr.providers.contains_key(name) {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.order references unknown provider {name:?}"),
                ));
            }
        }
        for (name, entry) in &self.asr.providers {
            if entry.model.trim().is_empty() {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.providers.{name}.model must be non-empty"),
                ));
            }
            if entry.provider == AsrProviderKind::OpenaiCompatible
                && entry
                    .base_url
                    .as_deref()
                    .is_none_or(|url| url.trim().is_empty())
            {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.providers.{name}.base_url is required for openai-compatible"),
                ));
            }
            if entry
                .api_key_file
                .as_deref()
                .is_some_and(|path| path.trim().is_empty())
            {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.providers.{name}.api_key_file must be non-empty"),
                ));
            }
        }
        Ok(())
    }

    pub fn resolve_se_library(&self, home: &Path) -> Option<PathBuf> {
        let raw = self.paths.default_se_library.as_deref()?;
        let path = Path::new(raw);
        if let Ok(suffix) = path.strip_prefix("~") {
            Some(
                crate::tempspace::home_dir()
                    .unwrap_or_default()
                    .join(suffix),
            )
        } else if path.is_absolute() {
            Some(path.to_path_buf())
        } else {
            Some(home.join(path))
        }
    }
}
