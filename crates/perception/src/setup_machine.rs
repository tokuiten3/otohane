use crate::python::python_trim;
use crate::Error;
use crate::Result;
use otohane_foundation::config::{load_vocabulary_at, Resource};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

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
        let configured = crate::setup::model_source_configured(offline);
        let mut installed = None;
        if has_receipt {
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
            crate::setup::install(&generation, &cache, offline)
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
}
