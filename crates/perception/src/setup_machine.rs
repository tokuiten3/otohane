pub use crate::setup::RuntimeSourceOverrides;
use crate::Error;
use crate::Result;
use otohane_foundation::config::{
    AsrProviderEntry, AsrProviderKind, FallbackPolicy, MachineConfig as MachineTomlConfig,
    MACHINE_CONFIG_FILE,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const DOCTOR_SCHEMA_VERSION: &str = "otohane.doctor.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    Ok,
    Warn,
    Error,
    Missing,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct DiagnosticCheck {
    pub name: String,
    pub status: CheckStatus,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CapabilityReadiness {
    pub ready: bool,
    pub checks: Vec<String>,
    pub blocking: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct CapabilitySummary {
    pub align: CapabilityReadiness,
    pub edit: CapabilityReadiness,
    pub render: CapabilityReadiness,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct MachineDiagnostics {
    pub schema: String,
    pub home: PathBuf,
    pub ok: bool,
    pub checks: Vec<DiagnosticCheck>,
    pub capabilities: CapabilitySummary,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SetupMachineError {
    pub code: String,
    pub reason: String,
    pub attempt_id: Option<String>,
    pub details: serde_json::Map<String, Value>,
}
impl SetupMachineError {
    pub fn new(
        code: impl Into<String>,
        reason: impl Into<String>,
        attempt_id: Option<String>,
        details: Option<serde_json::Map<String, Value>>,
    ) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
            attempt_id,
            details: details.unwrap_or_default(),
        }
    }
}
impl std::fmt::Display for SetupMachineError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.reason.fmt(f)
    }
}
impl std::error::Error for SetupMachineError {}
#[derive(Clone, Debug, PartialEq)]
pub struct SetupUsageError(pub SetupMachineError);
impl SetupUsageError {
    pub fn new(
        code: impl Into<String>,
        reason: impl Into<String>,
        attempt_id: Option<String>,
        details: Option<serde_json::Map<String, Value>>,
    ) -> Self {
        Self(SetupMachineError::new(code, reason, attempt_id, details))
    }
}
impl std::ops::Deref for SetupUsageError {
    type Target = SetupMachineError;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::fmt::Display for SetupUsageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for SetupUsageError {}

#[derive(Clone, Debug)]
pub enum SetupFailure {
    Usage(Box<SetupUsageError>),
    Machine(Box<SetupMachineError>),
    Other(Error),
}
impl std::fmt::Display for SetupFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage(e) => e.fmt(f),
            Self::Machine(e) => e.fmt(f),
            Self::Other(e) => e.fmt(f),
        }
    }
}
impl std::error::Error for SetupFailure {}
impl From<std::io::Error> for SetupFailure {
    fn from(e: std::io::Error) -> Self {
        Self::Other(e.into())
    }
}
impl From<Error> for SetupFailure {
    fn from(e: Error) -> Self {
        if matches!(
            e.kind.as_str(),
            "unsafe_home"
                | "unsafe_temp_root"
                | "unsafe_root_alias"
                | "unsafe_root_overlap"
                | "unsafe_permissions"
                | "invalid_machine"
        ) {
            Self::Usage(Box::new(SetupUsageError::new(
                e.kind, e.message, None, None,
            )))
        } else {
            Self::Other(e)
        }
    }
}

#[derive(Clone, Debug)]
pub struct SetupProfileResult {
    pub profile_id: String,
    pub profile_digest: String,
    pub status: String,
    pub activation_receipt_digest: Option<String>,
}
#[derive(Clone, Debug)]
pub struct SetupMachineResult {
    pub attempt_id: String,
    pub status: String,
    pub profiles: Vec<SetupProfileResult>,
    pub details: serde_json::Map<String, Value>,
}
impl SetupMachineResult {
    pub fn to_dict(&self) -> Value {
        let profiles: Vec<_> = self.profiles.iter().map(|p| json!({"profile_id":p.profile_id,"profile_digest":p.profile_digest,"status":p.status,"activation_receipt_digest":p.activation_receipt_digest})).collect();
        let mut fields = serde_json::Map::from_iter([
            ("attempt_id".into(), json!(self.attempt_id)),
            ("status".into(), json!(self.status)),
            ("profiles".into(), json!(profiles)),
        ]);
        for (key, value) in &self.details {
            if !fields.contains_key(key) {
                fields.insert(key.clone(), value.clone());
            }
        }
        Value::Object(fields)
    }
}

pub fn require_safe_layout(home: &Path, temp_root: &Path) -> Result<(PathBuf, PathBuf)> {
    let home = std::path::PathBuf::from(home);
    let temp_root = std::path::PathBuf::from(temp_root);
    if std::fs::symlink_metadata(&home).is_ok_and(|m| otohane_foundation::platform::link(&m)) {
        return Err(Error::new(
            "unsafe_home",
            "OTOHANE_HOME must not be a symlink",
        ));
    }
    use otohane_foundation::tempspace::machine_temp;
    use otohane_foundation::tempspace::machine_temp::Error as LayoutError;
    machine_temp::require_disjoint_machine_temp_roots(&home, &temp_root).map_err(|e| match e {
        LayoutError::Layout(e) => Error::new(e.code, e.reason),
        LayoutError::Io(e) => e.into(),
    })
}

pub fn require_private_directory(path: &Path, label: &str) -> Result<()> {
    let info = std::fs::symlink_metadata(std::path::PathBuf::from(path))?;
    if !info.is_dir() || otohane_foundation::platform::link(&info) {
        return Err(Error::new(
            "unsafe_permissions",
            format!("{label} must be a non-symlink directory"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if info.uid() != rustix::process::geteuid().as_raw() {
            return Err(Error::new(
                "unsafe_permissions",
                format!("{label} must be owned by the current user"),
            ));
        }
        if info.permissions().mode() & 0o077 != 0 {
            return Err(Error::new(
                "unsafe_permissions",
                format!(
                    "{label} must be private; run: chmod 700 '{}'",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

fn regular_file(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() && !otohane_foundation::platform::link(&m) => Ok(true),
        Ok(_) => Err(Error::value(format!(
            "expected a non-symlink file: {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(Error::value(format!("{}: {e}", path.display()))),
    }
}

fn ensure_configuration(home: &Path, verify: bool) -> Result<()> {
    let secrets = home.join("secrets");
    if !verify {
        otohane_persistence::durable_mkdirs(&secrets, 0o700)?;
        require_private_directory(&secrets, "secrets")?;
    } else if secrets.exists() || std::fs::symlink_metadata(&secrets).is_ok() {
        require_private_directory(&secrets, "secrets")?;
    }
    let config_toml = home.join(MACHINE_CONFIG_FILE);
    if regular_file(&config_toml)? {
        MachineTomlConfig::load_from_home(home).map_err(|e| Error::value(e.to_string()))?;
    }
    Ok(())
}

pub fn machine_home_candidate(value: Option<&Path>) -> Result<PathBuf> {
    let raw = match value {
        Some(value) => value.to_path_buf(),
        None => otohane_foundation::config::machine_home()
            .map_err(|e| Error::new("unsafe_home", e.to_string()))?,
    };
    if !raw.is_absolute() {
        return Err(Error::new("unsafe_home", "OTOHANE_HOME must be absolute"));
    }
    Ok(raw)
}
pub fn temp_root_candidate(value: Option<&Path>) -> Result<PathBuf> {
    let raw = match value {
        Some(value) => otohane_foundation::tempspace::expand_current_user(value)
            .map_err(|e| Error::new("unsafe_temp_root", e.to_string()))?,
        None => otohane_foundation::tempspace::resolve_temp_root(None)
            .map_err(|e| Error::new("unsafe_temp_root", e.to_string()))?,
    };
    if !raw.is_absolute() {
        return Err(Error::new(
            "unsafe_temp_root",
            "OTOHANE_TEMP_ROOT must be absolute",
        ));
    }
    Ok(raw)
}
pub fn setup_machine(
    verify: bool,
    offline: bool,
    home: Option<&Path>,
    temp_root: Option<&Path>,
    sources: &RuntimeSourceOverrides,
) -> std::result::Result<SetupMachineResult, SetupFailure> {
    if verify && sources.has_overrides() {
        return Err(SetupFailure::Usage(Box::new(SetupUsageError::new(
            "usage_error",
            "--onnx-dir and --ort-lib cannot be combined with --verify",
            None,
            None,
        ))));
    }
    let home = machine_home_candidate(home)?;
    let temp = temp_root_candidate(temp_root)?;
    let (home, _) = require_safe_layout(&home, &temp)?;
    let runtime = home.join("runtime");
    let base = runtime.join(crate::local::RUNTIME_DIRECTORY_NAME);
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| std::io::Error::other(e.to_string()))?;
    random[6] = (random[6] & 15) | 64;
    random[8] = (random[8] & 63) | 128;
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let attempt_id = format!(
        "{}-{}-{}-{}-{}",
        hex(&random[..4]),
        hex(&random[4..6]),
        hex(&random[6..8]),
        hex(&random[8..10]),
        hex(&random[10..]),
    );
    let operation = || -> Result<(PathBuf, Value)> {
        let _lock = if verify {
            None
        } else {
            otohane_persistence::durable_mkdirs(&home, 0o700)?;
            require_private_directory(&home, "OTOHANE_HOME")?;
            Some(
                otohane_persistence::try_exclusive_lock(home.join("setup.lock"))?
                    .ok_or_else(|| Error::new("setup_busy", "machine setup is already running"))?,
            )
        };
        if verify {
            if std::fs::symlink_metadata(&home).is_ok() {
                require_private_directory(&home, "OTOHANE_HOME")?;
            }
            ensure_configuration(&home, verify)?;
        }
        let directory_exists = |path: &Path| -> Result<bool> {
            match std::fs::symlink_metadata(path) {
                Ok(metadata)
                    if metadata.is_dir() && !otohane_foundation::platform::link(&metadata) =>
                {
                    Ok(true)
                }
                Ok(_) => Err(Error::value(format!(
                    "runtime path must be a non-symlink directory: {}",
                    path.display()
                ))),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
                Err(e) => Err(e.into()),
            }
        };
        let base_exists = directory_exists(&runtime)? && directory_exists(&base)?;

        if verify {
            let root = crate::local::active_runtime_root(&base)?;
            if base_exists {
                let _ = directory_exists(&root)?;
            }
            return Ok((root.clone(), crate::setup::verify_runtime_receipt(&root)?));
        }
        let configured = crate::setup::model_source_configured_with(offline, sources);
        let mut installed = None;
        if base_exists && !sources.has_overrides() {
            if let Ok(root) = crate::local::active_runtime_root(&base) {
                let has_receipt =
                    directory_exists(&root)? && root.join(crate::setup::RECEIPT).try_exists()?;
                if has_receipt {
                    match crate::setup::verify_runtime_receipt(&root) {
                        Ok(receipt) => installed = Some((root, receipt)),
                        Err(error) if !configured && !offline => return Err(error),
                        Err(_) => {}
                    }
                }
            }
        }
        ensure_configuration(&home, verify)?;
        if let Some((root, receipt)) = installed {
            return Ok((root, receipt));
        }
        crate::setup::preflight(&home)?;
        let name = format!("{}-{attempt_id}", crate::local::RUNTIME_DIRECTORY_NAME);
        let generation = runtime.join(&name);
        let cache = runtime.join(crate::setup::DOWNLOAD_CACHE);
        let receipt = build_and_activate_runtime(&base, &generation, &name, || {
            crate::setup::install_with_sources(&generation, &cache, offline, sources)
        })?;
        match std::fs::remove_dir_all(&cache) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                eprintln!("download cache cleanup: {error}");
            }
            _ => {}
        }
        Ok((generation, receipt))
    };
    let (root, receipt) = operation().map_err(|e| {
        if matches!(
            e.kind.as_str(),
            "OSError"
                | "URLError"
                | "HTTPError"
                | "FileNotFoundError"
                | "FileExistsError"
                | "PermissionError"
                | "NotADirectoryError"
                | "IsADirectoryError"
                | "ValueError"
                | "CalledProcessError"
                | "OutsideDestinationError"
                | "SpecialFileError"
                | "AbsoluteLinkError"
                | "LinkOutsideDestinationError"
                | "LinkFallbackError"
        ) {
            SetupFailure::Machine(Box::new(SetupMachineError::new(
                "alignment_setup_failed",
                e.message,
                Some(attempt_id.clone()),
                None,
            )))
        } else {
            SetupFailure::from(e)
        }
    })?;
    let digest = receipt
        .get("receipt_digest")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::value("receipt digest missing"))?
        .to_owned();
    Ok(SetupMachineResult {
        attempt_id,
        status: "complete".into(),
        profiles: vec![SetupProfileResult {
            profile_id: "alignment".into(),
            profile_digest: digest.clone(),
            status: "ready".into(),
            activation_receipt_digest: Some(digest.clone()),
        }],
        details: [
            ("runtime".into(), json!(root)),
            ("receipt_digest".into(), json!(digest)),
        ]
        .into_iter()
        .collect(),
    })
}

fn build_and_activate_runtime(
    base: &Path,
    generation: &Path,
    name: &str,
    prepare: impl FnOnce() -> Result<()>,
) -> Result<Value> {
    let parent = base
        .parent()
        .ok_or_else(|| Error::value("runtime has no parent"))?;
    match std::fs::symlink_metadata(generation) {
        Ok(_) => return Err(Error::value("runtime generation already exists")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let prepared = (|| -> Result<_> {
        prepare()?;
        let receipt = crate::setup::verify_runtime_receipt(generation)?;

        otohane_persistence::durable_mkdirs(base, 0o700)?;
        Ok(receipt)
    })();
    let receipt = match prepared {
        Ok(prepared) => prepared,
        Err(mut error) => {
            if let Err(cleanup) = std::fs::remove_dir_all(generation) {
                if cleanup.kind() != std::io::ErrorKind::NotFound {
                    error.message = format!(
                        "{}; runtime generation cleanup failed: {cleanup}",
                        error.message
                    );
                }
            }
            return Err(error);
        }
    };
    let active = base.join(crate::local::ACTIVE_RUNTIME);
    let write = |file: &mut std::fs::File| Ok(file.write_all(name.as_bytes())?);
    match std::fs::symlink_metadata(&active) {
        Ok(_) => otohane_persistence::replace_file(&active, parent, write)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            otohane_persistence::publish_file_in(&active, parent, write, 0o600)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(receipt)
}

fn validate_secret_key_file(path: &Path) -> Result<()> {
    if !path.is_absolute() {
        return Err(Error::value("API key path must be absolute"));
    }
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| Error::value("API key file is missing or unreadable"))?;
    if !meta.is_file() || otohane_foundation::platform::link(&meta) {
        return Err(Error::value(
            "API key path must be a regular non-symlink file",
        ));
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| Error::value("API key file could not be opened"))?
    };
    #[cfg(windows)]
    let file = otohane_foundation::windows::open(&mut options, path)
        .map_err(|_| Error::value("API key file could not be opened"))?;
    let metadata = file
        .metadata()
        .map_err(|_| Error::value("API key file metadata could not be read"))?;
    if !metadata.is_file() || otohane_foundation::platform::link(&metadata) || metadata.len() > 4096
    {
        return Err(Error::value(
            "API key file must be a regular file within 4096 bytes",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(Error::value(
                "API key file must be owned by the current user with mode 0400 or 0600",
            ));
        }
    }
    let mut key = String::new();
    file.take(4097)
        .read_to_string(&mut key)
        .map_err(|_| Error::value("API key file could not be read"))?;
    if key.len() > 4096 {
        return Err(Error::value("API key file exceeds 4096 bytes"));
    }
    let key = key
        .strip_prefix('\u{feff}')
        .unwrap_or(&key)
        .trim_end_matches(['\r', '\n']);
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(Error::value("API key file contains invalid data"));
    }
    Ok(())
}

fn check_onnx_runtime(home: &Path) -> DiagnosticCheck {
    let base = home
        .join("runtime")
        .join(crate::local::RUNTIME_DIRECTORY_NAME);
    let root = match crate::local::active_runtime_root(&base) {
        Ok(root) => root,
        Err(error) => {
            return DiagnosticCheck {
                name: "onnx_runtime".into(),
                status: CheckStatus::Error,
                message: error.message,
                path: Some(base),
                hint: Some(
                    "reinstall ONNX runtime with: otohane install --onnx-dir DIR --ort-lib LIB"
                        .into(),
                ),
            };
        }
    };
    let receipt_path = root.join(crate::setup::RECEIPT);
    if !receipt_path.exists() {
        return DiagnosticCheck {
            name: "onnx_runtime".into(),
            status: CheckStatus::Missing,
            message: "ONNX alignment runtime is not installed".into(),
            path: Some(root),
            hint: Some("run otohane install --onnx-dir DIR --ort-lib LIB".into()),
        };
    }
    match crate::setup::verify_runtime_receipt(&root) {
        Ok(receipt) => {
            let digest = receipt
                .get("receipt_digest")
                .and_then(Value::as_str)
                .unwrap_or("verified");
            DiagnosticCheck {
                name: "onnx_runtime".into(),
                status: CheckStatus::Ok,
                message: format!("ONNX alignment runtime verified ({digest})"),
                path: Some(root),
                hint: None,
            }
        }
        Err(error) => DiagnosticCheck {
            name: "onnx_runtime".into(),
            status: CheckStatus::Error,
            message: error.message,
            path: Some(root),
            hint: Some("reinstall with otohane install --onnx-dir DIR --ort-lib LIB".into()),
        },
    }
}

fn check_tool_binary_with_env(
    name: &str,
    env_var: Option<&str>,
    env_value: Option<std::ffi::OsString>,
    configured: Option<PathBuf>,
    program: &str,
    hint: &str,
) -> (DiagnosticCheck, Option<PathBuf>) {
    if let (Some(var), Some(raw)) = (env_var, env_value.filter(|value| !value.is_empty())) {
        let path = PathBuf::from(&raw);
        return match crate::setup::find_executable(&path.to_string_lossy()) {
            Ok(found) => (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Ok,
                    message: format!("{name} found via {var}"),
                    path: Some(found.clone()),
                    hint: None,
                },
                Some(found),
            ),
            Err(_) => (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Error,
                    message: format!("{var} is missing or not executable"),
                    path: Some(path),
                    hint: Some(hint.into()),
                },
                None,
            ),
        };
    }
    if let Some(path) = configured {
        return match crate::setup::find_executable(&path.to_string_lossy()) {
            Ok(found) => (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Ok,
                    message: format!("{name} found"),
                    path: Some(found.clone()),
                    hint: None,
                },
                Some(found),
            ),
            Err(_) => (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Error,
                    message: format!("configured {name} is missing or not executable"),
                    path: Some(path),
                    hint: Some(hint.into()),
                },
                None,
            ),
        };
    }
    match crate::setup::find_executable(program) {
        Ok(found) => (
            DiagnosticCheck {
                name: name.into(),
                status: CheckStatus::Ok,
                message: format!("{name} found on PATH"),
                path: Some(found.clone()),
                hint: None,
            },
            Some(found),
        ),
        Err(_) => (
            DiagnosticCheck {
                name: name.into(),
                status: CheckStatus::Missing,
                message: format!("{program} not found"),
                path: None,
                hint: Some(hint.into()),
            },
            None,
        ),
    }
}

fn check_tool_binary(
    name: &str,
    configured: Option<PathBuf>,
    env_var: Option<&str>,
    program: &str,
    hint: &str,
) -> (DiagnosticCheck, Option<PathBuf>) {
    let env_value = env_var.and_then(std::env::var_os);
    check_tool_binary_with_env(name, env_var, env_value, configured, program, hint)
}

fn check_ffprobe(ffmpeg_path: Option<&Path>) -> DiagnosticCheck {
    let program = otohane_foundation::platform::program("ffprobe");
    if let Some(ffmpeg) = ffmpeg_path {
        let sibling = ffmpeg.with_file_name(&program);
        if sibling.is_file() && crate::setup::require_executable(&sibling).is_ok() {
            return DiagnosticCheck {
                name: "ffprobe".into(),
                status: CheckStatus::Ok,
                message: "ffprobe found next to ffmpeg".into(),
                path: Some(sibling),
                hint: None,
            };
        }
    }
    match crate::setup::find_executable("ffprobe") {
        Ok(found) => DiagnosticCheck {
            name: "ffprobe".into(),
            status: CheckStatus::Ok,
            message: "ffprobe found on PATH".into(),
            path: Some(found),
            hint: None,
        },
        Err(_) => DiagnosticCheck {
            name: "ffprobe".into(),
            status: CheckStatus::Missing,
            message: "ffprobe not found".into(),
            path: None,
            hint: Some("install ffprobe alongside ffmpeg on PATH".into()),
        },
    }
}

fn check_asr_provider(
    name: &str,
    entry: &AsrProviderEntry,
    home: &Path,
) -> (DiagnosticCheck, bool) {
    let resolved_key = match entry.try_resolve_api_key_file(home) {
        Ok(key) => key,
        Err(error) => {
            return (
                DiagnosticCheck {
                    name: format!("asr.{name}"),
                    status: CheckStatus::Error,
                    message: format!("invalid API key path: {}", error.message),
                    path: None,
                    hint: Some(format!("check [asr.providers.{name}] in config.toml")),
                },
                false,
            );
        }
    };
    let mut launch = serde_json::Map::from_iter([
        ("kind".into(), json!("cloud-asr")),
        ("asr_provider".into(), json!(entry.provider.as_str())),
        ("asr_model".into(), json!(entry.model)),
    ]);
    if let Some(key_path) = &resolved_key {
        launch.insert(
            "api_key_file".into(),
            json!(key_path.to_string_lossy().into_owned()),
        );
    }
    if let Some(base_url) = &entry.base_url {
        launch.insert("base_url".into(), json!(base_url));
    }
    if let Some(thinking_level) = &entry.thinking_level {
        launch.insert("thinking_level".into(), json!(thinking_level));
    }
    if let Err(error) = crate::cloud_asr::Client::new(&Value::Object(launch), None) {
        return (
            DiagnosticCheck {
                name: format!("asr.{name}"),
                status: CheckStatus::Error,
                message: format!("invalid ASR provider configuration: {}", error.message),
                path: resolved_key,
                hint: Some(format!("check [asr.providers.{name}] in config.toml")),
            },
            false,
        );
    }
    if let Some(key_path) = &resolved_key {
        if let Err(error) = validate_secret_key_file(key_path) {
            return (
                DiagnosticCheck {
                    name: format!("asr.{name}"),
                    status: CheckStatus::Error,
                    message: error.message,
                    path: Some(key_path.clone()),
                    hint: Some(format!(
                        "ensure '{}' exists with mode 0600 or 0400",
                        key_path.display()
                    )),
                },
                true,
            );
        }
    } else if matches!(
        entry.provider,
        AsrProviderKind::Openai | AsrProviderKind::Gemini
    ) {
        return (
            DiagnosticCheck {
                name: format!("asr.{name}"),
                status: CheckStatus::Error,
                message: format!("api_key_file is required for {}", entry.provider.as_str()),
                path: None,
                hint: Some(format!(
                    "set api_key_file under [asr.providers.{name}] in config.toml"
                )),
            },
            false,
        );
    }
    (
        DiagnosticCheck {
            name: format!("asr.{name}"),
            status: CheckStatus::Ok,
            message: format!("{} ({}) ready", entry.provider.as_str(), entry.model),
            path: resolved_key,
            hint: None,
        },
        true,
    )
}

fn check_asr_routing(
    config: Option<&MachineTomlConfig>,
    config_error: bool,
    home: &Path,
) -> (DiagnosticCheck, Vec<DiagnosticCheck>) {
    if config_error {
        return (
            DiagnosticCheck {
                name: "asr".into(),
                status: CheckStatus::Error,
                message: "cannot verify ASR providers because config.toml is invalid".into(),
                path: Some(home.join(MACHINE_CONFIG_FILE)),
                hint: Some("fix config.toml first".into()),
            },
            Vec::new(),
        );
    }
    let Some(config) = config else {
        return (
            DiagnosticCheck {
                name: "asr".into(),
                status: CheckStatus::Missing,
                message: "no ASR providers configured (offline --asr-transcript remains available)"
                    .into(),
                path: None,
                hint: Some("configure [asr] in config.toml to enable cloud ASR".into()),
            },
            Vec::new(),
        );
    };
    if config.asr.order.is_empty() {
        return (
            DiagnosticCheck {
                name: "asr".into(),
                status: CheckStatus::Missing,
                message: "asr.order is empty (offline --asr-transcript remains available)".into(),
                path: Some(home.join(MACHINE_CONFIG_FILE)),
                hint: Some("set asr.order and [asr.providers.<name>] in config.toml".into()),
            },
            Vec::new(),
        );
    }
    let mut provider_checks = Vec::with_capacity(config.asr.order.len());
    let mut any_client_error = false;
    for name in &config.asr.order {
        let (check, client_ok) = match config.asr.providers.get(name) {
            Some(entry) => check_asr_provider(name, entry, home),
            None => (
                DiagnosticCheck {
                    name: format!("asr.{name}"),
                    status: CheckStatus::Error,
                    message: format!("asr.order references unknown provider {name:?}"),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: Some(format!("define [asr.providers.{name}] in config.toml")),
                },
                false,
            ),
        };
        if !client_ok {
            any_client_error = true;
        }
        provider_checks.push(check);
    }
    let ok_count = provider_checks
        .iter()
        .filter(|check| check.status == CheckStatus::Ok)
        .count();
    let total = provider_checks.len();
    let primary_ok = provider_checks
        .first()
        .is_some_and(|check| check.status == CheckStatus::Ok);
    let summary = if !primary_ok {
        DiagnosticCheck {
            name: "asr".into(),
            status: CheckStatus::Error,
            message: "primary ASR provider failed verification".into(),
            path: Some(home.join(MACHINE_CONFIG_FILE)),
            hint: Some("check ASR provider configuration and API key permissions".into()),
        }
    } else if any_client_error {
        DiagnosticCheck {
            name: "asr".into(),
            status: CheckStatus::Error,
            message: "ASR provider in asr.order failed static client validation".into(),
            path: Some(home.join(MACHINE_CONFIG_FILE)),
            hint: Some("fix invalid [asr.providers.<name>] entries in config.toml".into()),
        }
    } else {
        match config.asr.when_unavailable {
            FallbackPolicy::Fail => DiagnosticCheck {
                name: "asr".into(),
                status: CheckStatus::Ok,
                message: format!("primary ASR provider ready ({ok_count}/{total} healthy)"),
                path: Some(home.join(MACHINE_CONFIG_FILE)),
                hint: None,
            },
            FallbackPolicy::Next => {
                if ok_count == total {
                    DiagnosticCheck {
                        name: "asr".into(),
                        status: CheckStatus::Ok,
                        message: format!("all {total} ASR providers ready"),
                        path: Some(home.join(MACHINE_CONFIG_FILE)),
                        hint: None,
                    }
                } else {
                    DiagnosticCheck {
                        name: "asr".into(),
                        status: CheckStatus::Warn,
                        message: format!(
                            "{ok_count}/{total} ASR providers ready (fallback active)"
                        ),
                        path: Some(home.join(MACHINE_CONFIG_FILE)),
                        hint: Some("repair failing fallback ASR providers in config.toml".into()),
                    }
                }
            }
        }
    };
    (summary, provider_checks)
}

fn check_private_directory_status(
    path: &Path,
    name: &str,
    label: &str,
    missing_message: &str,
    missing_hint: Option<&str>,
) -> DiagnosticCheck {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => DiagnosticCheck {
            name: name.into(),
            status: CheckStatus::Missing,
            message: missing_message.into(),
            path: Some(path.to_path_buf()),
            hint: missing_hint.map(str::to_owned),
        },
        Err(error) => DiagnosticCheck {
            name: name.into(),
            status: CheckStatus::Error,
            message: format!("{label} cannot be inspected: {error}"),
            path: Some(path.to_path_buf()),
            hint: Some(format!(
                "ensure '{}' is a private directory",
                path.display()
            )),
        },
        Ok(_) => match require_private_directory(path, label) {
            Ok(()) => DiagnosticCheck {
                name: name.into(),
                status: CheckStatus::Ok,
                message: format!("{label} is a private directory"),
                path: Some(path.to_path_buf()),
                hint: None,
            },
            Err(error) => DiagnosticCheck {
                name: name.into(),
                status: CheckStatus::Error,
                message: error.message,
                path: Some(path.to_path_buf()),
                hint: Some(format!(
                    "ensure '{}' is a non-symlink directory with mode 0700",
                    path.display()
                )),
            },
        },
    }
}

fn check_default_se_library(config: Option<&MachineTomlConfig>, home: &Path) -> DiagnosticCheck {
    let Some(path) = config.and_then(|cfg| cfg.try_resolve_se_library(home).ok().flatten()) else {
        return DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Missing,
            message: "default_se_library is not configured (optional)".into(),
            path: None,
            hint: None,
        };
    };
    let meta = match std::fs::symlink_metadata(&path) {
        Ok(meta) => meta,
        Err(error) => {
            return DiagnosticCheck {
                name: "default_se_library".into(),
                status: CheckStatus::Error,
                message: format!("configured default_se_library does not exist: {error}"),
                path: Some(path),
                hint: Some("verify paths.default_se_library in config.toml".into()),
            };
        }
    };
    if !meta.is_file() || otohane_foundation::platform::link(&meta) {
        return DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Error,
            message: "configured default_se_library must be a regular non-symlink file".into(),
            path: Some(path),
            hint: Some("verify paths.default_se_library in config.toml".into()),
        };
    }
    match otohane_io::se::library::LoadedSeLibrary::load_for_work(&path) {
        Ok(_) => DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Ok,
            message: "default SE library structure ok (manifest/assets/WAV headers; run 'otohane se check' for full SHA-256 verification)".into(),
            path: Some(path),
            hint: None,
        },
        Err(error) => DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Error,
            message: format!("invalid default_se_library: {error}"),
            path: Some(path),
            hint: Some("verify paths.default_se_library with `otohane se check`".into()),
        },
    }
}

fn build_capability(
    checks: &[DiagnosticCheck],
    relevant: &[&str],
    required_ok: &[&str],
    disallow_error: &[&str],
) -> CapabilityReadiness {
    let mut blocking = Vec::new();
    for &name in required_ok {
        if let Some(check) = checks.iter().find(|check| check.name == name) {
            if check.status != CheckStatus::Ok {
                blocking.push(name.to_owned());
            }
        }
    }
    for &name in disallow_error {
        if !blocking.iter().any(|item| item == name) {
            if let Some(check) = checks.iter().find(|check| check.name == name) {
                if check.status == CheckStatus::Error {
                    blocking.push(name.to_owned());
                }
            }
        }
    }
    CapabilityReadiness {
        ready: blocking.is_empty(),
        checks: relevant.iter().map(|&name| name.to_owned()).collect(),
        blocking,
    }
}

pub fn diagnose_machine(home: &Path) -> MachineDiagnostics {
    let home_check = check_private_directory_status(
        home,
        "machine_home",
        "OTOHANE_HOME",
        "OTOHANE_HOME directory does not exist yet",
        Some("run otohane install to initialize OTOHANE_HOME"),
    );
    let secrets_check = check_private_directory_status(
        &home.join("secrets"),
        "secrets",
        "secrets",
        "secrets directory does not exist (optional until cloud ASR keys are stored)",
        None,
    );
    let config_path = home.join(MACHINE_CONFIG_FILE);
    let (config_check, config, config_error) = match MachineTomlConfig::load_from_home(home) {
        Ok(Some(cfg)) => (
            DiagnosticCheck {
                name: "config_toml".into(),
                status: CheckStatus::Ok,
                message: "config.toml is valid".into(),
                path: Some(config_path),
                hint: None,
            },
            Some(cfg),
            false,
        ),
        Ok(None) => (
            DiagnosticCheck {
                name: "config_toml".into(),
                status: CheckStatus::Missing,
                message: "config.toml not found (using defaults)".into(),
                path: Some(config_path),
                hint: Some("create config.toml in OTOHANE_HOME to customize tools and ASR".into()),
            },
            None,
            false,
        ),
        Err(error) => (
            DiagnosticCheck {
                name: "config_toml".into(),
                status: CheckStatus::Error,
                message: error.message,
                path: Some(config_path),
                hint: Some("fix config.toml syntax or schema errors".into()),
            },
            None,
            true,
        ),
    };

    let onnx_check = check_onnx_runtime(home);
    let (ffmpeg_check, ffmpeg_path) = check_tool_binary(
        "ffmpeg",
        config
            .as_ref()
            .and_then(|cfg| cfg.try_resolve_ffmpeg(home).ok().flatten()),
        Some("OTOHANE_FFMPEG"),
        "ffmpeg",
        "install ffmpeg on PATH or set paths.ffmpeg in config.toml",
    );
    let ffprobe_check = check_ffprobe(ffmpeg_path.as_deref());
    let (soundcraft_check, _) = check_tool_binary(
        "soundcraft",
        config
            .as_ref()
            .and_then(|cfg| cfg.try_resolve_soundcraft(home).ok().flatten()),
        Some("OTOHANE_SOUNDCRAFT_BINARY"),
        "soundcraft-cli",
        "install soundcraft-cli on PATH or set paths.soundcraft in config.toml",
    );
    let (asr_summary, asr_providers) = check_asr_routing(config.as_ref(), config_error, home);
    let se_library_check = check_default_se_library(config.as_ref(), home);

    let mut checks = vec![
        home_check,
        secrets_check,
        config_check,
        onnx_check,
        ffmpeg_check,
        ffprobe_check,
        soundcraft_check,
        asr_summary,
    ];
    checks.extend(asr_providers);
    checks.push(se_library_check);

    let align = build_capability(
        &checks,
        &["machine_home", "config_toml", "onnx_runtime", "ffmpeg"],
        &["onnx_runtime", "ffmpeg"],
        &["machine_home", "config_toml"],
    );
    let edit = build_capability(
        &checks,
        &[
            "machine_home",
            "secrets",
            "config_toml",
            "onnx_runtime",
            "ffmpeg",
            "ffprobe",
            "asr",
            "default_se_library",
        ],
        &["onnx_runtime", "ffmpeg", "ffprobe"],
        &[
            "machine_home",
            "secrets",
            "config_toml",
            "asr",
            "default_se_library",
        ],
    );
    let render = build_capability(
        &checks,
        &[
            "machine_home",
            "config_toml",
            "ffmpeg",
            "ffprobe",
            "soundcraft",
            "default_se_library",
        ],
        &["ffmpeg", "ffprobe", "soundcraft"],
        &["machine_home", "config_toml", "default_se_library"],
    );
    let ok = align.ready
        && edit.ready
        && render.ready
        && !checks
            .iter()
            .any(|check| check.status == CheckStatus::Error);

    MachineDiagnostics {
        schema: DOCTOR_SCHEMA_VERSION.into(),
        home: home.to_path_buf(),
        ok,
        checks,
        capabilities: CapabilitySummary {
            align,
            edit,
            render,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn typed_error_data() {
        let mut details = serde_json::Map::new();
        details.insert("key".into(), json!("value"));
        let error = SetupMachineError::new(
            "code",
            "reason",
            Some("attempt".into()),
            Some(details.clone()),
        );
        assert_eq!(error.code, "code");
        assert_eq!(error.to_string(), "reason");
        assert_eq!(error.attempt_id.as_deref(), Some("attempt"));
        assert_eq!(error.details, details);
        let usage = SetupUsageError::new("unsafe_home", "bad", None, None);
        assert_eq!(usage.code, "unsafe_home");
        assert_eq!(usage.to_string(), "bad");
        assert_eq!(usage.attempt_id, None);
        assert!(usage.details.is_empty());
    }
    #[test]
    fn overlap() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap().join("home");
        let error = require_safe_layout(&home, &home.join("temp")).unwrap_err();
        assert_eq!(error.kind, "unsafe_root_overlap");
    }

    #[cfg(unix)]
    #[test]
    fn setup_with_explicit_sources_and_diagnose_machine() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonicalize");
        let home = base.join("home");
        let temp = base.join("temp");
        let bin = base.join("bin");
        let onnx_dir = base.join("onnx");
        std::fs::create_dir_all(&bin).expect("mkdir bin");
        std::fs::create_dir_all(&onnx_dir).expect("mkdir onnx");
        std::fs::create_dir_all(&home).expect("mkdir home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
            .expect("chmod home");

        for tool in ["ffmpeg", "ffprobe", "soundcraft-cli"] {
            let path = bin.join(tool);
            std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("write tool");
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
                .expect("chmod tool");
        }

        let se_lib = base.join("library.yaml");
        std::fs::write(
            &se_lib,
            "schema: otohane.se-library.v1\nid: test\nassets: []\n",
        )
        .expect("write se lib");

        let key_path = home.join("secrets").join("openai.key");
        std::fs::create_dir_all(home.join("secrets")).expect("mkdir secrets");
        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o700))
            .expect("chmod secrets");
        std::fs::write(&key_path, "sk-synthetic-test-key\n").expect("write key");
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))
            .expect("chmod key");

        let config_toml = format!(
            r#"
schema = "otohane.machine.v1"

[paths]
ffmpeg = "{}"
soundcraft = "{}"
default_se_library = "{}"

[asr]
order = ["openai"]
when_unavailable = "fail"

[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{}"
"#,
            bin.join("ffmpeg").display(),
            bin.join("soundcraft-cli").display(),
            se_lib.display(),
            key_path.display()
        );
        std::fs::write(home.join(MACHINE_CONFIG_FILE), config_toml).expect("write config");

        let model_path = onnx_dir.join("model.onnx");
        std::fs::write(&model_path, b"synthetic-model-bytes").expect("write model");
        let model_sha = crate::setup::digest(&model_path).expect("digest model");
        std::fs::write(
            onnx_dir.join("model-manifest.json"),
            json!({
                "revision": crate::setup::CTC_MODEL_REVISION,
                "sha256": model_sha,
                "precision": "fp32",
                "output": "logits",
                "stride": 320
            })
            .to_string(),
        )
        .expect("write manifest");
        let ort_lib = base.join("libonnxruntime.dylib");
        std::fs::write(&ort_lib, b"synthetic-ort-bytes").expect("write ort");

        let before = diagnose_machine(&home);
        assert!(!before.capabilities.align.ready);
        assert!(before.capabilities.render.ready);

        let sources = RuntimeSourceOverrides {
            onnx_dir: Some(onnx_dir),
            ort_lib: Some(ort_lib),
        };
        let installed = setup_machine(false, true, Some(&home), Some(&temp), &sources)
            .expect("install with explicit sources");
        assert_eq!(installed.status, "complete");

        let verified = setup_machine(
            true,
            true,
            Some(&home),
            Some(&temp),
            &RuntimeSourceOverrides::default(),
        )
        .expect("verify");
        assert_eq!(verified.status, "complete");

        let diag = diagnose_machine(&home);
        assert!(
            diag.ok,
            "{}",
            serde_json::to_string_pretty(&diag).expect("serialize diag")
        );
        let se_check = diag
            .checks
            .iter()
            .find(|c| c.name == "default_se_library")
            .expect("default_se_library check");
        assert_eq!(se_check.status, CheckStatus::Ok);
        assert!(se_check.message.contains("structure ok"));
        assert!(se_check.message.contains("otohane se check"));
        assert!(!se_check.message.contains("default SE library verified"));
        assert!(diag.capabilities.align.ready);
        assert!(diag.capabilities.edit.ready);
        assert!(diag.capabilities.render.ready);
        let serialized = serde_json::to_value(&diag).expect("diag to value");
        assert_eq!(serialized["schema"], DOCTOR_SCHEMA_VERSION);

        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o644))
            .expect("chmod key 0644");
        let bad_key = diagnose_machine(&home);
        assert!(!bad_key.ok);
        assert!(bad_key.capabilities.align.ready);
        assert!(!bad_key.capabilities.edit.ready);
        assert!(bad_key
            .capabilities
            .edit
            .blocking
            .iter()
            .any(|s| s == "asr"));

        std::fs::remove_file(&se_lib).expect("remove se lib");
        let missing_se = diagnose_machine(&home);
        assert!(!missing_se.capabilities.render.ready);
        assert!(missing_se
            .capabilities
            .render
            .blocking
            .iter()
            .any(|s| s == "default_se_library"));

        std::fs::write(home.join(MACHINE_CONFIG_FILE), "invalid = [").expect("corrupt config");
        let broken_cfg = diagnose_machine(&home);
        assert!(!broken_cfg.ok);
        assert!(!broken_cfg.capabilities.align.ready);
        assert!(!broken_cfg.capabilities.edit.ready);
        assert!(!broken_cfg.capabilities.render.ready);
    }

    #[cfg(unix)]
    #[test]
    fn setup_rejects_unsafe_layout_before_creating_dirs_and_recovers_corrupt_generation() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonicalize");
        let real_parent = base.join("real");
        std::fs::create_dir_all(&real_parent).expect("mkdir real");
        let link_parent = base.join("link");
        #[expect(
            clippy::disallowed_methods,
            reason = "test symlink prefix rejection in setup_machine"
        )]
        std::os::unix::fs::symlink(&real_parent, &link_parent).expect("symlink parent");
        let bad_home = link_parent.join("home");
        let temp = base.join("temp");

        let err = setup_machine(
            false,
            true,
            Some(&bad_home),
            Some(&temp),
            &RuntimeSourceOverrides::default(),
        )
        .expect_err("symlink prefix home must fail");
        assert!(matches!(err, SetupFailure::Usage(ref u) if u.code == "unsafe_root_alias"));
        assert!(!real_parent.join("home").exists());

        let overlap_home = base.join("overlap-home");
        let overlap_temp = overlap_home.join("tmp");
        let err = setup_machine(
            false,
            true,
            Some(&overlap_home),
            Some(&overlap_temp),
            &RuntimeSourceOverrides::default(),
        )
        .expect_err("overlapping home/temp must fail");
        assert!(matches!(err, SetupFailure::Usage(ref u) if u.code == "unsafe_root_overlap"));
        assert!(!overlap_home.exists());

        let home = base.join("home");
        let bin = base.join("bin");
        let onnx_dir = base.join("onnx");
        std::fs::create_dir_all(&bin).expect("mkdir bin");
        std::fs::create_dir_all(&onnx_dir).expect("mkdir onnx");
        let ffmpeg = bin.join("ffmpeg");
        std::fs::write(&ffmpeg, "#!/bin/sh\nexit 0\n").expect("write ffmpeg");
        std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755))
            .expect("chmod ffmpeg");
        let model_path = onnx_dir.join("model.onnx");
        std::fs::write(&model_path, b"synthetic-model").expect("write model");
        let sha = crate::setup::digest(&model_path).expect("digest");
        std::fs::write(
            onnx_dir.join("model-manifest.json"),
            json!({
                "revision": crate::setup::CTC_MODEL_REVISION,
                "sha256": sha,
                "precision": "fp32",
                "output": "logits",
                "stride": 320
            })
            .to_string(),
        )
        .expect("write manifest");
        let ort_lib = base.join("libonnxruntime.dylib");
        std::fs::write(&ort_lib, b"synthetic-ort").expect("write ort");

        std::fs::create_dir_all(&home).expect("mkdir home");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
            .expect("chmod home");
        std::fs::write(
            home.join(MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\nffmpeg = \"{}\"\n",
                ffmpeg.display()
            ),
        )
        .expect("write config");

        let sources = RuntimeSourceOverrides {
            onnx_dir: Some(onnx_dir),
            ort_lib: Some(ort_lib),
        };
        let err = setup_machine(true, true, Some(&home), Some(&temp), &sources)
            .expect_err("verify with overrides must fail");
        assert!(matches!(err, SetupFailure::Usage(ref u) if u.code == "usage_error"));

        setup_machine(false, true, Some(&home), Some(&temp), &sources).expect("initial install");

        let lock = otohane_persistence::try_exclusive_lock(home.join("setup.lock"))
            .expect("lock setup.lock")
            .expect("acquired setup.lock");
        let busy = setup_machine(false, true, Some(&home), Some(&temp), &sources)
            .expect_err("concurrent setup must return setup_busy");
        assert!(matches!(busy, SetupFailure::Other(ref e) if e.kind == "setup_busy"));
        drop(lock);

        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755))
            .expect("chmod home 0755");
        let bad_perm = setup_machine(
            true,
            true,
            Some(&home),
            Some(&temp),
            &RuntimeSourceOverrides::default(),
        )
        .expect_err("verify must reject non-private OTOHANE_HOME");
        assert!(matches!(bad_perm, SetupFailure::Usage(ref u) if u.code == "unsafe_permissions"));
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
            .expect("restore home 0700");

        let active_ptr = home
            .join("runtime")
            .join(crate::local::RUNTIME_DIRECTORY_NAME)
            .join(crate::local::ACTIVE_RUNTIME);
        std::fs::write(&active_ptr, "corrupt-generation-pointer").expect("corrupt pointer");
        assert!(setup_machine(
            true,
            true,
            Some(&home),
            Some(&temp),
            &RuntimeSourceOverrides::default()
        )
        .is_err());

        let recovered = setup_machine(false, true, Some(&home), Some(&temp), &sources)
            .expect("install recovers corrupt current-generation");
        assert_eq!(recovered.status, "complete");
        assert!(setup_machine(
            true,
            true,
            Some(&home),
            Some(&temp),
            &RuntimeSourceOverrides::default()
        )
        .is_ok());

        let expanded =
            temp_root_candidate(Some(Path::new("~/otohane-temp-test"))).expect("tilde temp root");
        assert!(expanded.is_absolute());
        assert!(expanded.ends_with("otohane-temp-test"));
    }

    #[cfg(unix)]
    #[test]
    fn doctor_checks_precedence_asr_routing_se_library_permissions_and_align_without_ffprobe() {
        use std::os::unix::fs::PermissionsExt;

        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonicalize");
        let home = base.join("home");
        let env_bin = base.join("env-ffmpeg");
        let cfg_bin = base.join("cfg-ffmpeg");
        for bin in [&env_bin, &cfg_bin] {
            std::fs::write(bin, "#!/bin/sh\nexit 0\n").expect("write bin");
            std::fs::set_permissions(bin, std::fs::Permissions::from_mode(0o755))
                .expect("chmod bin");
        }
        let (check, resolved) = check_tool_binary_with_env(
            "ffmpeg",
            Some("OTOHANE_FFMPEG"),
            Some(env_bin.as_os_str().to_os_string()),
            Some(cfg_bin.clone()),
            "ffmpeg",
            "hint",
        );
        assert_eq!(check.status, CheckStatus::Ok);
        assert_eq!(resolved, Some(env_bin));

        std::fs::create_dir_all(home.join("secrets")).expect("mkdir secrets");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
            .expect("chmod home");
        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o700))
            .expect("chmod secrets");

        let good_key = home.join("secrets/good.key");
        let bad_key = home.join("secrets/bad.key");
        std::fs::write(&good_key, "sk-good\n").expect("write good key");
        std::fs::write(&bad_key, "sk-bad\n").expect("write bad key");
        std::fs::set_permissions(&good_key, std::fs::Permissions::from_mode(0o600))
            .expect("chmod good");
        std::fs::set_permissions(&bad_key, std::fs::Permissions::from_mode(0o644))
            .expect("chmod bad");

        let primary_bad = MachineTomlConfig::parse_toml(&format!(
            r#"
schema = "otohane.machine.v1"
[asr]
order = ["primary", "backup"]
when_unavailable = "next"
[asr.providers.primary]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{}"
[asr.providers.backup]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{}"
"#,
            bad_key.display(),
            good_key.display()
        ))
        .expect("parse primary_bad");
        let (summary, _) = check_asr_routing(Some(&primary_bad), false, &home);
        assert_eq!(summary.status, CheckStatus::Error);

        let backup_bad_key = MachineTomlConfig::parse_toml(&format!(
            r#"
schema = "otohane.machine.v1"
[asr]
order = ["primary", "backup"]
when_unavailable = "next"
[asr.providers.primary]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{}"
[asr.providers.backup]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{}"
"#,
            good_key.display(),
            bad_key.display()
        ))
        .expect("parse backup_bad_key");
        let (summary, _) = check_asr_routing(Some(&backup_bad_key), false, &home);
        assert_eq!(summary.status, CheckStatus::Warn);

        let mut backup_bad_client = backup_bad_key.clone();
        if let Some(entry) = backup_bad_client.asr.providers.get_mut("backup") {
            entry.model = "invalid model with spaces".into();
        }
        let (summary, _) = check_asr_routing(Some(&backup_bad_client), false, &home);
        assert_eq!(summary.status, CheckStatus::Error);

        let real_se = base.join("real-se.yaml");
        std::fs::write(
            &real_se,
            "schema: otohane.se-library.v1\nid: ok\nassets: []\n",
        )
        .expect("write real se");
        let link_se = base.join("link-se.yaml");
        #[expect(
            clippy::disallowed_methods,
            reason = "test symlink rejection for default_se_library"
        )]
        std::os::unix::fs::symlink(&real_se, &link_se).expect("symlink se");
        let cfg_link_se = MachineTomlConfig::parse_toml(&format!(
            "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = \"{}\"\n",
            link_se.display()
        ))
        .expect("parse link se");
        assert_eq!(
            check_default_se_library(Some(&cfg_link_se), &home).status,
            CheckStatus::Error
        );

        let invalid_se = base.join("invalid-se.yaml");
        std::fs::write(&invalid_se, "schema: wrong\nid: bad\nassets: []\n")
            .expect("write invalid se");
        let cfg_invalid_se = MachineTomlConfig::parse_toml(&format!(
            "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = \"{}\"\n",
            invalid_se.display()
        ))
        .expect("parse invalid se");
        assert_eq!(
            check_default_se_library(Some(&cfg_invalid_se), &home).status,
            CheckStatus::Error
        );

        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o755))
            .expect("chmod secrets 0755");
        let bad_secrets_diag = diagnose_machine(&home);
        assert_eq!(
            bad_secrets_diag
                .checks
                .iter()
                .find(|c| c.name == "secrets")
                .expect("secrets check")
                .status,
            CheckStatus::Error
        );
        assert!(!bad_secrets_diag.capabilities.edit.ready);
        assert!(!bad_secrets_diag
            .capabilities
            .align
            .checks
            .iter()
            .any(|c| c == "ffprobe"));
    }
}
