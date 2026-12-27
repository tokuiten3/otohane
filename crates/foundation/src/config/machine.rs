use crate::{Error, Result};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    net::{IpAddr, Ipv6Addr},
    path::{Component, Path, PathBuf},
};

pub const STATE_DIR: &str = ".otohane";
pub const MACHINE_CONFIG_FILE: &str = "config.toml";
pub const MACHINE_SCHEMA_VERSION: &str = "otohane.machine.v1";
const MAX_MACHINE_CONFIG_BYTES: usize = 1024 * 1024;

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

pub fn valid_asr_model_name(provider: AsrProviderKind, model: &str) -> bool {
    let mut bytes = model.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    let allow_slash = provider != AsrProviderKind::Gemini;
    model.len() <= 200
        && first.is_ascii_alphanumeric()
        && bytes.all(|b| {
            b.is_ascii_alphanumeric()
                || matches!(b, b'.' | b'_' | b':' | b'@' | b'+' | b'-')
                || (allow_slash && b == b'/')
        })
}

pub fn gemini_accepts_thinking_level(model: &str) -> bool {
    !["gemini-1.", "gemini-2."]
        .iter()
        .any(|prefix| model.starts_with(prefix))
}

fn valid_hostname(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        })
}

pub fn valid_asr_base_url(value: &str) -> bool {
    if value.is_empty()
        || !value.bytes().all(|b| b.is_ascii_graphic())
        || value.contains(['@', '\\', '?', '#', '%'])
    {
        return false;
    }
    let (is_http, rest) = if let Some(rest) = value.strip_prefix("https://") {
        (false, rest)
    } else if let Some(rest) = value.strip_prefix("http://") {
        (true, rest)
    } else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or("");
    if authority.is_empty() {
        return false;
    }
    let (host, port) = if let Some(after_open) = authority.strip_prefix('[') {
        let Some((addr, tail)) = after_open.split_once(']') else {
            return false;
        };
        if addr.parse::<Ipv6Addr>().is_err() {
            return false;
        }
        let port = match tail {
            "" => None,
            _ => match tail.strip_prefix(':') {
                Some(port) => Some(port),
                None => return false,
            },
        };
        (addr, port)
    } else if let Some((host, port)) = authority.split_once(':') {
        if port.contains(':') {
            return false;
        }
        (host, Some(port))
    } else {
        (authority, None)
    };
    if let Some(port) = port {
        if port.is_empty()
            || !port.bytes().all(|b| b.is_ascii_digit())
            || port.parse::<u16>().is_err()
        {
            return false;
        }
    }
    let (host_valid, loopback) = if let Ok(ip) = host.parse::<IpAddr>() {
        (true, ip.is_loopback())
    } else {
        (valid_hostname(host), host.eq_ignore_ascii_case("localhost"))
    };
    host_valid && (!is_http || loopback)
}

fn is_drive_relative(raw: &str) -> bool {
    matches!(
        raw.as_bytes(),
        [b'A'..=b'Z' | b'a'..=b'z', b':', rest @ ..]
            if !matches!(rest.first(), Some(b'/' | b'\\'))
    )
}

fn validate_machine_path_syntax(raw: &str) -> Result<()> {
    if raw.trim().is_empty() {
        return Err(Error::new("invalid_machine", "path must be non-empty"));
    }
    if raw.starts_with('~') {
        let current_user =
            raw == "~" || raw.starts_with("~/") || (cfg!(windows) && raw.starts_with("~\\"));
        if !current_user {
            return Err(Error::new(
                "invalid_machine",
                format!("other users' home directories are not supported: {raw:?}"),
            ));
        }
        return Ok(());
    }
    let path = Path::new(raw);
    if !path.is_absolute()
        && (is_drive_relative(raw)
            || path
                .components()
                .any(|c| matches!(c, Component::Prefix(_) | Component::RootDir)))
    {
        return Err(Error::new(
            "invalid_machine",
            format!("drive-relative or root-relative path is not supported: {raw:?}"),
        ));
    }
    Ok(())
}

pub fn resolve_machine_path(raw: &str, home: &Path) -> Result<PathBuf> {
    validate_machine_path_syntax(raw)?;
    let path = Path::new(raw);
    if raw.starts_with('~') {
        let expanded = crate::tempspace::expand_current_user(path).map_err(|error| {
            Error::new(
                "invalid_machine",
                format!("cannot expand home path {raw:?}: {error}"),
            )
        })?;
        if !expanded.is_absolute() {
            return Err(Error::new(
                "invalid_machine",
                format!("expanded path for {raw:?} must be absolute"),
            ));
        }
        Ok(expanded)
    } else if path.is_absolute() {
        Ok(path.to_path_buf())
    } else {
        Ok(home.join(path))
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
    pub fn try_resolve_api_key_file(&self, home: &Path) -> Result<Option<PathBuf>> {
        self.api_key_file
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
            .transpose()
    }

    pub fn resolve_api_key_file(&self, home: &Path) -> Option<PathBuf> {
        self.try_resolve_api_key_file(home).ok().flatten()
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
        let mut options = std::fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        let opened = {
            use std::os::unix::fs::OpenOptionsExt;
            options
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
        };
        #[cfg(windows)]
        let opened = crate::windows::open(&mut options, &path);
        let file = match opened {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(Error::new(
                    "invalid_machine",
                    format!("{}: {error}", path.display()),
                ))
            }
        };
        let metadata = file.metadata().map_err(|error| {
            Error::new("invalid_machine", format!("{}: {error}", path.display()))
        })?;
        if !metadata.is_file() || crate::platform::link(&metadata) {
            return Err(Error::new(
                "invalid_machine",
                format!(
                    "{}: config.toml must be a regular non-symlink file",
                    path.display()
                ),
            ));
        }
        if metadata.len() > MAX_MACHINE_CONFIG_BYTES as u64 {
            return Err(Error::new(
                "invalid_machine",
                format!(
                    "{}: config.toml exceeds {MAX_MACHINE_CONFIG_BYTES} bytes",
                    path.display()
                ),
            ));
        }
        let mut bytes = Vec::new();
        file.take(MAX_MACHINE_CONFIG_BYTES as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                Error::new("invalid_machine", format!("{}: {error}", path.display()))
            })?;
        if bytes.len() > MAX_MACHINE_CONFIG_BYTES {
            return Err(Error::new(
                "invalid_machine",
                format!(
                    "{}: config.toml exceeds {MAX_MACHINE_CONFIG_BYTES} bytes",
                    path.display()
                ),
            ));
        }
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
        let validate_path = |label: &str, raw: &str| -> Result<()> {
            validate_machine_path_syntax(raw).map_err(|error| {
                Error::new("invalid_machine", format!("{label}: {}", error.message))
            })?;
            if raw.starts_with('~') {
                let expanded = crate::tempspace::expand_current_user(Path::new(raw))
                    .map_err(|error| Error::new("invalid_machine", format!("{label}: {error}")))?;
                if !expanded.is_absolute() {
                    return Err(Error::new(
                        "invalid_machine",
                        format!("{label}: expanded path must be absolute"),
                    ));
                }
            }
            Ok(())
        };
        for (label, value) in [
            ("paths.ffmpeg", self.paths.ffmpeg.as_deref()),
            ("paths.soundcraft", self.paths.soundcraft.as_deref()),
            (
                "paths.default_se_library",
                self.paths.default_se_library.as_deref(),
            ),
        ] {
            if let Some(raw) = value {
                validate_path(label, raw)?;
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
            if !valid_asr_model_name(entry.provider, &entry.model) {
                return Err(Error::new(
                    "invalid_machine",
                    format!("asr.providers.{name}.model is invalid: {:?}", entry.model),
                ));
            }
            if let Some(raw) = entry.api_key_file.as_deref() {
                validate_path(&format!("asr.providers.{name}.api_key_file"), raw)?;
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
                let Some(url) = entry.base_url.as_deref() else {
                    return Err(Error::new(
                        "invalid_machine",
                        format!("asr.providers.{name}.base_url is required for openai-compatible"),
                    ));
                };
                if !valid_asr_base_url(url) {
                    return Err(Error::new(
                        "invalid_machine",
                        format!("asr.providers.{name}.base_url is invalid: {url:?}"),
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
                if !gemini_accepts_thinking_level(&entry.model) {
                    return Err(Error::new(
                        "invalid_machine",
                        format!(
                            "asr.providers.{name}.thinking_level is not supported for model {:?}",
                            entry.model
                        ),
                    ));
                }
            }
        }
        Ok(())
    }

    pub fn try_resolve_ffmpeg(&self, home: &Path) -> Result<Option<PathBuf>> {
        self.paths
            .ffmpeg
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
            .transpose()
    }

    pub fn try_resolve_soundcraft(&self, home: &Path) -> Result<Option<PathBuf>> {
        self.paths
            .soundcraft
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
            .transpose()
    }

    pub fn try_resolve_se_library(&self, home: &Path) -> Result<Option<PathBuf>> {
        self.paths
            .default_se_library
            .as_deref()
            .map(|raw| resolve_machine_path(raw, home))
            .transpose()
    }

    pub fn resolve_ffmpeg(&self, home: &Path) -> Option<PathBuf> {
        self.try_resolve_ffmpeg(home).ok().flatten()
    }

    pub fn resolve_soundcraft(&self, home: &Path) -> Option<PathBuf> {
        self.try_resolve_soundcraft(home).ok().flatten()
    }

    pub fn resolve_se_library(&self, home: &Path) -> Option<PathBuf> {
        self.try_resolve_se_library(home).ok().flatten()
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

        let ffmpeg = dir.path().join("abs/ffmpeg");
        let key_file = dir.path().join("abs/gemini.key");
        let toml = format!(
            r#"
schema = "otohane.machine.v1"

[paths]
ffmpeg = '{}'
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
api_key_file = '{}'
thinking_level = "low"
"#,
            ffmpeg.display(),
            key_file.display()
        );
        std::fs::write(dir.path().join(MACHINE_CONFIG_FILE), toml).expect("write config");
        let loaded = MachineConfig::load_from_home(dir.path())
            .expect("load config")
            .expect("expected config");
        assert_eq!(loaded.asr.when_unavailable, FallbackPolicy::Next);
        assert_eq!(loaded.asr.order, ["openai", "local", "gemini"]);
        assert_eq!(loaded.resolve_ffmpeg(dir.path()), Some(ffmpeg));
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
            r#"schema = "otohane.machine.v1"
[asr.providers.gemini]
provider = "gemini"
model = "gemini-2.5-pro"
api_key_file = "/k"
thinking_level = "low""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.gemini]
provider = "gemini"
model = "gemini/bad"
api_key_file = "/k""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.openai]
provider = "openai"
model = "-bad-leading"
api_key_file = "/k""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.local]
provider = "openai-compatible"
model = "whisper"
base_url = "http://example.org/v1""#,
            r#"schema = "otohane.machine.v1"
[asr.providers.local]
provider = "openai-compatible"
model = "whisper"
base_url = "https://example.org/v1?token=secret""#,
            r#"schema = "otohane.machine.v1"
[paths]
ffmpeg = "~other/bin/ffmpeg""#,
            r#"schema = "otohane.machine.v1"
[paths]
ffmpeg = "C:relative/ffmpeg""#,
        ];
        for case in cases {
            assert!(
                MachineConfig::parse_toml(case).is_err(),
                "expected rejection for:\n{case}"
            );
        }
        assert!(MachineConfig::parse_toml(
            r#"schema = "otohane.machine.v1"
[asr.providers.local]
provider = "openai-compatible"
model = "org/whisper-large-v3"
base_url = "http://[::1]:8000/v1""#
        )
        .is_ok());
    }

    #[test]
    fn resolve_machine_path_expands_tilde_and_rejects_invalid_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let user_home = crate::tempspace::home_dir().expect("home_dir");
        assert_eq!(
            resolve_machine_path("~", home).expect("expand tilde"),
            user_home
        );
        assert_eq!(
            resolve_machine_path("~/bin/ffmpeg", home).expect("expand tilde subpath"),
            user_home.join("bin/ffmpeg")
        );
        assert_eq!(
            resolve_machine_path("~other/bin/ffmpeg", home)
                .expect_err("reject ~other")
                .kind,
            "invalid_machine"
        );
        assert_eq!(
            resolve_machine_path("C:bin/ffmpeg", home)
                .expect_err("reject drive-relative")
                .kind,
            "invalid_machine"
        );
    }

    #[test]
    fn load_from_home_rejects_oversized_and_directory_configs() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config_path = dir.path().join(MACHINE_CONFIG_FILE);

        std::fs::create_dir(&config_path).expect("mkdir config.toml");
        assert_eq!(
            MachineConfig::load_from_home(dir.path())
                .expect_err("reject dir")
                .kind,
            "invalid_machine"
        );
        std::fs::remove_dir(&config_path).expect("rmdir config.toml");

        let oversized = vec![b' '; MAX_MACHINE_CONFIG_BYTES + 1];
        std::fs::write(&config_path, oversized).expect("write oversized");
        assert_eq!(
            MachineConfig::load_from_home(dir.path())
                .expect_err("reject oversized")
                .kind,
            "invalid_machine"
        );
    }

    #[cfg(unix)]
    #[test]
    fn load_from_home_rejects_symlinks_and_fifos() {
        let dir = tempfile::tempdir().expect("tempdir");
        let target = dir.path().join("real.toml");
        std::fs::write(&target, "schema = \"otohane.machine.v1\"\n").expect("write real");
        let config_path = dir.path().join(MACHINE_CONFIG_FILE);

        #[expect(
            clippy::disallowed_methods,
            reason = "test symlink rejection in load_from_home"
        )]
        std::os::unix::fs::symlink(&target, &config_path).expect("symlink");
        assert_eq!(
            MachineConfig::load_from_home(dir.path())
                .expect_err("reject symlink")
                .kind,
            "invalid_machine"
        );
        std::fs::remove_file(&config_path).expect("remove symlink");

        let fifo_c =
            std::ffi::CString::new(config_path.to_string_lossy().as_bytes()).expect("fifo cstring");
        // SAFETY: fifo_c is a valid NUL-terminated path for mkfifo.
        assert_eq!(unsafe { libc::mkfifo(fifo_c.as_ptr(), 0o600) }, 0);
        assert_eq!(
            MachineConfig::load_from_home(dir.path())
                .expect_err("reject fifo")
                .kind,
            "invalid_machine"
        );
    }
}
