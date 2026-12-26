use crate::python::python_trim;
pub use crate::setup::RuntimeSourceOverrides;
use crate::Error;
use crate::Result;
use otohane_foundation::config::{
    load_vocabulary_at, AsrProviderEntry, AsrProviderKind, FallbackPolicy,
    MachineConfig as MachineTomlConfig, Resource, MACHINE_CONFIG_FILE,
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

pub fn machine_default() -> Value {
    json!({"schema_version":"otohane_machine_v1"})
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineConfig<'a> {
    schema_version: &'a str,
    #[serde(borrow, default, deserialize_with = "present")]
    work: Option<MachineWork<'a>>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MachineWork<'a> {
    #[serde(default, deserialize_with = "present")]
    se_catalog: Option<&'a str>,
}

fn present<'de, D: serde::Deserializer<'de>, T: serde::Deserialize<'de>>(
    input: D,
) -> std::result::Result<Option<T>, D::Error> {
    T::deserialize(input).map(Some)
}

pub fn validate_machine(value: &Value) -> Result<()> {
    let invalid = |message| Error::new("invalid_machine", message);
    let machine = <MachineConfig as serde::Deserialize>::deserialize(value)
        .map_err(|e| invalid(format!("invalid machine.json: {e}")))?;
    if machine.schema_version != "otohane_machine_v1" {
        return Err(invalid("machine.json uses an unsupported version".into()));
    }
    if machine
        .work
        .and_then(|work| work.se_catalog)
        .is_some_and(|path| python_trim(path).is_empty())
    {
        return Err(invalid("work.se_catalog は空でない path 文字列です".into()));
    }
    Ok(())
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
    let missing =
        |path: &Path| Error::value(format!("missing {}; run otohane install", path.display()));
    let machine = home.join("machine.json");
    if !regular_file(&machine)? {
        if verify {
            return Err(missing(&machine));
        }
        otohane_persistence::create_immutable_json(
            &machine,
            &machine_default(),
            Default::default(),
        )?;
    }
    let value = otohane_persistence::read_json(&machine)
        .map_err(|e| Error::value(format!("{}: {e}", machine.display())))?;
    validate_machine(&value)?;
    let config = home.join("config");
    if !verify {
        otohane_persistence::durable_mkdirs(&config, 0o700)?;
        let secrets = home.join("secrets");
        otohane_persistence::durable_mkdirs(&secrets, 0o700)?;
        require_private_directory(&secrets, "secrets")?;
    }
    match std::fs::symlink_metadata(&config) {
        Ok(m) if m.is_dir() && !otohane_foundation::platform::link(&m) => (),
        Ok(_) => {
            return Err(Error::value(format!(
                "unsafe config directory: {}",
                config.display()
            )))
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Err(missing(&config)),
        Err(e) => return Err(e.into()),
    }
    for resource in [Resource::Vocabulary, Resource::EditingProfile] {
        let path = config.join(resource.name());
        if !regular_file(&path)? {
            if verify {
                return Err(missing(&path));
            }
            otohane_persistence::publish_file_in(
                &path,
                &config,
                |file| Ok(file.write_all(resource.embedded())?),
                0o600,
            )?;
        }
        match resource {
            Resource::Vocabulary => {
                load_vocabulary_at(&path).map_err(|e| Error::value(e.to_string()))?;
            }
            Resource::EditingProfile => {
                otohane_io::work::profile::read_editing_profile(&path)
                    .map_err(|e| Error::value(e.to_string()))?;
            }
        }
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
    let raw = if let Some(value) = value {
        value.to_path_buf()
    } else if let Some(value) = std::env::var_os("OTOHANE_TEMP_ROOT") {
        PathBuf::from(value)
    } else {
        otohane_foundation::tempspace::resolve_temp_root(None)?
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
) -> std::result::Result<SetupMachineResult, SetupFailure> {
    setup_machine_with_sources(
        verify,
        offline,
        home,
        temp_root,
        &RuntimeSourceOverrides::default(),
    )
}

pub fn setup_machine_with_sources(
    verify: bool,
    offline: bool,
    home: Option<&Path>,
    temp_root: Option<&Path>,
    sources: &RuntimeSourceOverrides,
) -> std::result::Result<SetupMachineResult, SetupFailure> {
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

        let root = crate::local::active_runtime_root(&base)?;
        let has_receipt = base_exists
            && directory_exists(&root)?
            && root.join(crate::setup::RECEIPT).try_exists()?;
        if verify {
            return Ok((root.clone(), crate::setup::verify_runtime_receipt(&root)?));
        }
        let configured = crate::setup::model_source_configured_with(offline, sources);
        let mut installed = None;
        if has_receipt && !sources.has_overrides() {
            match crate::setup::verify_runtime_receipt(&root) {
                Ok(receipt) => installed = Some(receipt),
                Err(error) if !configured && !offline => return Err(error),
                Err(_) => {}
            }
        }
        ensure_configuration(&home, verify)?;
        if let Some(receipt) = installed {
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

fn check_tool_binary(
    name: &str,
    configured: Option<PathBuf>,
    env_var: Option<&str>,
    program: &str,
    hint: &str,
) -> (DiagnosticCheck, Option<PathBuf>) {
    if let Some(path) = configured {
        return if path.is_file() && crate::setup::require_executable(&path).is_ok() {
            (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Ok,
                    message: format!("{name} found"),
                    path: Some(path.clone()),
                    hint: None,
                },
                Some(path),
            )
        } else {
            (
                DiagnosticCheck {
                    name: name.into(),
                    status: CheckStatus::Error,
                    message: format!("configured {name} is missing or not executable"),
                    path: Some(path),
                    hint: Some(hint.into()),
                },
                None,
            )
        };
    }
    if let Some(var) = env_var {
        if let Some(raw) = std::env::var_os(var).filter(|value| !value.is_empty()) {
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

fn check_asr_provider(name: &str, entry: &AsrProviderEntry, home: &Path) -> DiagnosticCheck {
    let mut launch = serde_json::Map::from_iter([
        ("kind".into(), json!("cloud-asr")),
        ("asr_provider".into(), json!(entry.provider.as_str())),
        ("asr_model".into(), json!(entry.model)),
    ]);
    let resolved_key = entry.resolve_api_key_file(home);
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
        return DiagnosticCheck {
            name: format!("asr.{name}"),
            status: CheckStatus::Error,
            message: format!("invalid ASR provider configuration: {}", error.message),
            path: resolved_key,
            hint: Some(format!("check [asr.providers.{name}] in config.toml")),
        };
    }
    if let Some(key_path) = &resolved_key {
        if let Err(error) = validate_secret_key_file(key_path) {
            return DiagnosticCheck {
                name: format!("asr.{name}"),
                status: CheckStatus::Error,
                message: error.message,
                path: Some(key_path.clone()),
                hint: Some(format!(
                    "ensure '{}' exists with mode 0600 or 0400",
                    key_path.display()
                )),
            };
        }
    } else if matches!(
        entry.provider,
        AsrProviderKind::Openai | AsrProviderKind::Gemini
    ) {
        return DiagnosticCheck {
            name: format!("asr.{name}"),
            status: CheckStatus::Error,
            message: format!("api_key_file is required for {}", entry.provider.as_str()),
            path: None,
            hint: Some(format!(
                "set api_key_file under [asr.providers.{name}] in config.toml"
            )),
        };
    }
    DiagnosticCheck {
        name: format!("asr.{name}"),
        status: CheckStatus::Ok,
        message: format!("{} ({}) ready", entry.provider.as_str(), entry.model),
        path: resolved_key,
        hint: None,
    }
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
    for name in &config.asr.order {
        let check = match config.asr.providers.get(name) {
            Some(entry) => check_asr_provider(name, entry, home),
            None => DiagnosticCheck {
                name: format!("asr.{name}"),
                status: CheckStatus::Error,
                message: format!("asr.order references unknown provider {name:?}"),
                path: Some(home.join(MACHINE_CONFIG_FILE)),
                hint: Some(format!("define [asr.providers.{name}] in config.toml")),
            },
        };
        provider_checks.push(check);
    }
    let ok_count = provider_checks
        .iter()
        .filter(|check| check.status == CheckStatus::Ok)
        .count();
    let total = provider_checks.len();
    let summary = match config.asr.when_unavailable {
        FallbackPolicy::Fail => {
            if provider_checks
                .first()
                .is_some_and(|check| check.status == CheckStatus::Ok)
            {
                DiagnosticCheck {
                    name: "asr".into(),
                    status: CheckStatus::Ok,
                    message: format!("primary ASR provider ready ({ok_count}/{total} healthy)"),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: None,
                }
            } else {
                DiagnosticCheck {
                    name: "asr".into(),
                    status: CheckStatus::Error,
                    message: "primary ASR provider failed verification".into(),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: Some("check ASR provider configuration and API key permissions".into()),
                }
            }
        }
        FallbackPolicy::Next => {
            if ok_count == total {
                DiagnosticCheck {
                    name: "asr".into(),
                    status: CheckStatus::Ok,
                    message: format!("all {total} ASR providers ready"),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: None,
                }
            } else if ok_count > 0 {
                DiagnosticCheck {
                    name: "asr".into(),
                    status: CheckStatus::Warn,
                    message: format!("{ok_count}/{total} ASR providers ready (fallback active)"),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: Some("repair failing ASR providers in config.toml".into()),
                }
            } else {
                DiagnosticCheck {
                    name: "asr".into(),
                    status: CheckStatus::Error,
                    message: "no configured ASR providers are ready".into(),
                    path: Some(home.join(MACHINE_CONFIG_FILE)),
                    hint: Some("check ASR provider configuration and API key permissions".into()),
                }
            }
        }
    };
    (summary, provider_checks)
}

fn check_default_se_library(config: Option<&MachineTomlConfig>, home: &Path) -> DiagnosticCheck {
    let Some(path) = config.and_then(|cfg| cfg.resolve_se_library(home)) else {
        return DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Missing,
            message: "default_se_library is not configured (optional)".into(),
            path: None,
            hint: None,
        };
    };
    if std::fs::metadata(&path).is_ok_and(|metadata| metadata.is_file()) {
        DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Ok,
            message: "default SE library found".into(),
            path: Some(path),
            hint: None,
        }
    } else {
        DiagnosticCheck {
            name: "default_se_library".into(),
            status: CheckStatus::Error,
            message: "configured default_se_library does not exist".into(),
            path: Some(path),
            hint: Some("verify paths.default_se_library in config.toml".into()),
        }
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
        config.as_ref().and_then(|cfg| cfg.resolve_ffmpeg(home)),
        Some("OTOHANE_FFMPEG"),
        "ffmpeg",
        "install ffmpeg on PATH or set paths.ffmpeg in config.toml",
    );
    let ffprobe_check = check_ffprobe(ffmpeg_path.as_deref());
    let (soundcraft_check, _) = check_tool_binary(
        "soundcraft",
        config.as_ref().and_then(|cfg| cfg.resolve_soundcraft(home)),
        Some("OTOHANE_SOUNDCRAFT_BINARY"),
        "soundcraft-cli",
        "install soundcraft-cli on PATH or set paths.soundcraft in config.toml",
    );
    let (asr_summary, asr_providers) = check_asr_routing(config.as_ref(), config_error, home);
    let se_library_check = check_default_se_library(config.as_ref(), home);

    let mut checks = vec![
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
        &["config_toml", "onnx_runtime", "ffmpeg", "ffprobe"],
        &["onnx_runtime", "ffmpeg", "ffprobe"],
        &["config_toml"],
    );
    let edit = build_capability(
        &checks,
        &[
            "config_toml",
            "onnx_runtime",
            "ffmpeg",
            "ffprobe",
            "asr",
            "default_se_library",
        ],
        &["onnx_runtime", "ffmpeg", "ffprobe"],
        &["config_toml", "asr", "default_se_library"],
    );
    let render = build_capability(
        &checks,
        &[
            "config_toml",
            "ffmpeg",
            "ffprobe",
            "soundcraft",
            "default_se_library",
        ],
        &["ffmpeg", "ffprobe", "soundcraft"],
        &["config_toml", "default_se_library"],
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
    fn defaults_and_invalid() {
        let mut v = machine_default();
        assert!(validate_machine(&v).is_ok());
        v["work"] = json!({"se_catalog": " "});
        assert!(validate_machine(&v).is_err());
    }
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
        let installed = setup_machine_with_sources(false, true, Some(&home), Some(&temp), &sources)
            .expect("install with explicit sources");
        assert_eq!(installed.status, "complete");

        let verified = setup_machine(true, true, Some(&home), Some(&temp)).expect("verify");
        assert_eq!(verified.status, "complete");

        let diag = diagnose_machine(&home);
        assert!(
            diag.ok,
            "{}",
            serde_json::to_string_pretty(&diag).expect("serialize diag")
        );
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
}
