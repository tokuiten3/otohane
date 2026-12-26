use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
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

impl AsrProviderKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Openai => "openai",
            Self::Gemini => "gemini",
            Self::OpenaiCompatible => "openai-compatible",
        }
    }
}

pub fn resolve_machine_path(raw: &str, home: &Path) -> PathBuf {
    let path = Path::new(raw);
    if let Ok(suffix) = path.strip_prefix("~") {
        crate::tempspace::home_dir()
            .unwrap_or_default()
            .join(suffix)
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        home.join(path)
    }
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

impl AsrProviderEntry {
    pub fn resolve_api_key_file(&self, home: &Path) -> Option<PathBuf> {
        self.api_key_file
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
    }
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
        let mut seen_order = HashSet::new();
        for name in &self.asr.order {
            if !seen_order.insert(name.as_str()) {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.order contains duplicate provider {name:?}"),
                ));
            }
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
            if matches!(
                entry.provider,
                AsrProviderKind::Openai | AsrProviderKind::Gemini
            ) && entry.api_key_file.is_none()
            {
                return Err(Error::new(
                    "invalid_machine",
                    format!(
                        "asr.providers.{name}.api_key_file is required for {}",
                        entry.provider.as_str()
                    ),
                ));
            }
            if entry.provider == AsrProviderKind::OpenaiCompatible {
                if entry
                    .base_url
                    .as_deref()
                    .is_none_or(|url| url.trim().is_empty())
                {
                    return Err(Error::new(
                        "invalid_machine",
                        format!("asr.providers.{name}.base_url is required for openai-compatible"),
                    ));
                }
            } else if entry.base_url.is_some() {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.providers.{name}.base_url is only allowed for openai-compatible"),
                ));
            }
            if let Some(level) = entry.thinking_level.as_deref() {
                if entry.provider != AsrProviderKind::Gemini {
                    return Err(Error::new(
                        "invalid_machine",
                        format!("asr.providers.{name}.thinking_level is only allowed for gemini"),
                    ));
                }
                if !matches!(level, "minimal" | "low" | "medium" | "high") {
                    return Err(Error::new(
                        "invalid_machine",
                        format!(
                            "asr.providers.{name}.thinking_level has unsupported value {level:?}"
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn resolve_ffmpeg(&self, home: &Path) -> Option<PathBuf> {
        self.paths
            .ffmpeg
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
    }

    pub fn resolve_soundcraft(&self, home: &Path) -> Option<PathBuf> {
        self.paths
            .soundcraft
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
    }

    pub fn resolve_se_library(&self, home: &Path) -> Option<PathBuf> {
        self.paths
            .default_se_library
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_machine_config_parses_and_resolves_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(
            MachineConfig::load_from_home(dir.path()).expect("load empty"),
            None
        );

        let toml = r#"
schema = "otohane.machine.v1"

[paths]
ffmpeg = "/opt/homebrew/bin/ffmpeg"
soundcraft = "bin/soundcraft-cli"
default_se_library = "se/library.yaml"

[asr]
order = ["openai", "local", "gemini"]
when_unavailable = "next"

[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "secrets/openai.key"

[asr.providers.local]
provider = "openai-compatible"
model = "whisper-large-v3"
base_url = "http://127.0.0.1:8000/v1"

[asr.providers.gemini]
provider = "gemini"
model = "gemini-4-carbon"
api_key_file = "/abs/gemini.key"
thinking_level = "low"
"#;
        std::fs::write(dir.path().join(MACHINE_CONFIG_FILE), toml).expect("write config");
        let loaded = MachineConfig::load_from_home(dir.path())
            .expect("load config")
            .expect("expected config");
        assert_eq!(loaded.asr.when_unavailable, FallbackPolicy::Next);
        assert_eq!(loaded.asr.order, ["openai", "local", "gemini"]);
        assert_eq!(
            loaded.resolve_ffmpeg(dir.path()),
            Some(PathBuf::from("/opt/homebrew/bin/ffmpeg"))
        );
        assert_eq!(
            loaded.resolve_soundcraft(dir.path()),
            Some(dir.path().join("bin/soundcraft-cli"))
        );
        assert_eq!(
            loaded.resolve_se_library(dir.path()),
            Some(dir.path().join("se/library.yaml"))
        );
        let openai = loaded.asr.providers.get("openai").expect("missing openai");
        assert_eq!(
            openai.resolve_api_key_file(dir.path()),
            Some(dir.path().join("secrets/openai.key"))
        );
    }

    #[test]
    fn machine_config_rejects_invalid_variants_and_unknown_fields() {
        let cases = [
            r#"schema = "otohane.machine.v99""#,
            r#"schema = "otohane.machine.v1"
unknown = 1"#,
            r#"schema = "otohane.machine.v1"
[paths]
ffmpeg = "   ""#,
            r#"schema = "otohane.machine.v1"
[asr]
order = ["missing"]"#,
            r#"schema = "otohane.machine.v1"
[asr]
order = ["local", "local"]
[asr.providers.local]
provider = "openai-compatible"
model = "whisper"
base_url = "http://127.0.0.1:8000/v1""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "/k"
base_url = "https://example.org""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "/k"
thinking_level = "low""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.local]
provider = "openai-compatible"
model = "whisper""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.gemini]
provider = "gemini"
model = "gemini-4-carbon"
api_key_file = "/k"
thinking_level = "extreme""#,
        ];
        for case in cases {
            assert!(
                MachineConfig::parse_toml(case).is_err(),
                "expected rejection for:\n{case}"
            );
        }
    }
}
