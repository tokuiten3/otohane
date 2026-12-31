use crate::local::{active_runtime_root, ACTIVE_RUNTIME, RUNTIME_DIRECTORY_NAME};
use crate::setup::{machine_home_candidate, require_private_directory, RuntimeSourceOverrides};
use crate::{Error, ErrorKind, Result};
use otohane_foundation::config::{MachineConfig, MACHINE_CONFIG_FILE};
use serde_json::{json, Value};
use std::io::Write;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupMode<'a> {
    Verify,
    Install {
        offline: bool,
        sources: &'a RuntimeSourceOverrides,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupFailure {
    Refused(Error),
    Failed { reason: String, attempt_id: String },
}
impl From<Error> for SetupFailure {
    fn from(error: Error) -> Self {
        Self::Refused(error)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SetupMachineResult {
    pub attempt_id: String,
    pub runtime: PathBuf,
    pub receipt_digest: String,
}
impl SetupMachineResult {
    pub fn to_dict(&self) -> Value {
        json!({
            "attempt_id": self.attempt_id,
            "status": "complete",
            "profiles": [{
                "profile_id": "alignment",
                "profile_digest": self.receipt_digest,
                "status": "ready",
                "activation_receipt_digest": self.receipt_digest,
            }],
            "runtime": self.runtime,
            "receipt_digest": self.receipt_digest,
        })
    }
}

fn safe_home(home: &Path, temp_root: &Path) -> Result<PathBuf> {
    use otohane_foundation::tempspace::machine_temp::{
        require_disjoint_machine_temp_roots, Error as LayoutError,
    };
    if std::fs::symlink_metadata(home).is_ok_and(|m| otohane_foundation::platform::link(&m)) {
        return Err(Error::new(
            ErrorKind::UnsafeHome,
            "OTOHANE_HOME must not be a symlink",
        ));
    }
    match require_disjoint_machine_temp_roots(home, temp_root) {
        Ok((home, _)) => Ok(home),
        Err(e @ LayoutError::SymlinkPrefix) => {
            Err(Error::new(ErrorKind::UnsafeRootAlias, e.to_string()))
        }
        Err(e @ LayoutError::Overlap) => {
            Err(Error::new(ErrorKind::UnsafeRootOverlap, e.to_string()))
        }
        Err(LayoutError::Io(e)) => Err(e.into()),
    }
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

fn directory_exists(path: &Path) -> Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() && !otohane_foundation::platform::link(&metadata) => {
            Ok(true)
        }
        Ok(_) => Err(Error::value(format!(
            "runtime path must be a non-symlink directory: {}",
            path.display()
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn check_configuration(home: &Path) -> Result<()> {
    if regular_file(&home.join(MACHINE_CONFIG_FILE))? {
        MachineConfig::load_from_home(home).map_err(|e| Error::value(e.to_string()))?;
    }
    Ok(())
}

fn temp_root_candidate(value: Option<&Path>) -> Result<PathBuf> {
    let raw = match value {
        Some(value) => otohane_foundation::tempspace::expand_current_user(value)
            .map_err(|e| Error::new(ErrorKind::UnsafeTempRoot, e.to_string()))?,
        None => otohane_foundation::tempspace::resolve_temp_root()
            .map_err(|e| Error::new(ErrorKind::UnsafeTempRoot, e.to_string()))?,
    };
    if !raw.is_absolute() {
        return Err(Error::new(
            ErrorKind::UnsafeTempRoot,
            "OTOHANE_TEMP_ROOT must be absolute",
        ));
    }
    Ok(raw)
}

fn random_uuid_v4() -> Result<String> {
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| std::io::Error::other(e.to_string()))?;
    random[6] = (random[6] & 15) | 64;
    random[8] = (random[8] & 63) | 128;
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        hex(&random[..4]),
        hex(&random[4..6]),
        hex(&random[6..8]),
        hex(&random[8..10]),
        hex(&random[10..]),
    ))
}

pub fn setup_machine(
    mode: SetupMode<'_>,
    home: Option<&Path>,
    temp_root: Option<&Path>,
) -> std::result::Result<SetupMachineResult, SetupFailure> {
    let home = machine_home_candidate(home)?;
    let home = safe_home(&home, &temp_root_candidate(temp_root)?)?;
    let attempt_id = random_uuid_v4()?;
    let outcome = match mode {
        SetupMode::Verify => verify_runtime(&home),
        SetupMode::Install { offline, sources } => {
            install_runtime(&home, &attempt_id, offline, sources)
        }
    };
    match outcome {
        Ok((runtime, receipt_digest)) => Ok(SetupMachineResult {
            attempt_id,
            runtime,
            receipt_digest,
        }),
        Err(error)
            if matches!(
                error.kind,
                ErrorKind::Os | ErrorKind::Url | ErrorKind::Http | ErrorKind::Value
            ) =>
        {
            Err(SetupFailure::Failed {
                reason: error.message,
                attempt_id,
            })
        }
        Err(error) => Err(error.into()),
    }
}

fn verify_runtime(home: &Path) -> Result<(PathBuf, String)> {
    let secrets = home.join("secrets");
    for (path, label) in [(home, "OTOHANE_HOME"), (&secrets, "secrets")] {
        if std::fs::symlink_metadata(path).is_ok() {
            require_private_directory(path, label)?;
        }
    }
    check_configuration(home)?;
    let runtime = home.join("runtime");
    let base = runtime.join(RUNTIME_DIRECTORY_NAME);
    directory_exists(&runtime)?;
    directory_exists(&base)?;
    let root = active_runtime_root(&base)?;
    directory_exists(&root)?;
    let digest = crate::setup::verify_runtime_receipt(&root)?;
    Ok((root, digest))
}

fn install_runtime(
    home: &Path,
    attempt_id: &str,
    offline: bool,
    sources: &RuntimeSourceOverrides,
) -> Result<(PathBuf, String)> {
    otohane_persistence::durable_mkdirs(home, 0o700)?;
    require_private_directory(home, "OTOHANE_HOME")?;
    let _lock = otohane_persistence::try_exclusive_lock(home.join("setup.lock"))?
        .ok_or_else(|| Error::new(ErrorKind::SetupBusy, "machine setup is already running"))?;
    let runtime = home.join("runtime");
    let base = runtime.join(RUNTIME_DIRECTORY_NAME);
    directory_exists(&runtime)?;
    directory_exists(&base)?;
    let installed = if sources.has_overrides() {
        None
    } else {
        reusable_runtime(&base, offline)?
    };
    let secrets = home.join("secrets");
    otohane_persistence::durable_mkdirs(&secrets, 0o700)?;
    require_private_directory(&secrets, "secrets")?;
    check_configuration(home)?;
    if let Some(installed) = installed {
        return Ok(installed);
    }
    crate::setup::preflight(home)?;
    let name = format!("{RUNTIME_DIRECTORY_NAME}-{attempt_id}");
    let generation = runtime.join(&name);
    let cache = runtime.join(crate::setup::DOWNLOAD_CACHE);
    let digest = build_and_activate_runtime(&base, &generation, &name, || {
        crate::setup::install_with_sources(&generation, &cache, offline, sources)
    })?;
    match std::fs::remove_dir_all(&cache) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
            eprintln!("download cache cleanup: {error}");
        }
        _ => {}
    }
    Ok((generation, digest))
}

fn reusable_runtime(base: &Path, offline: bool) -> Result<Option<(PathBuf, String)>> {
    let Ok(root) = active_runtime_root(base) else {
        return Ok(None);
    };
    if !directory_exists(&root)? || !root.join(crate::setup::RECEIPT).try_exists()? {
        return Ok(None);
    }
    match crate::setup::verify_runtime_receipt(&root) {
        Ok(digest) => Ok(Some((root, digest))),
        Err(error) if !offline && !crate::setup::default_model_source_exists() => Err(error),
        Err(_) => Ok(None),
    }
}

fn build_and_activate_runtime(
    base: &Path,
    generation: &Path,
    name: &str,
    prepare: impl FnOnce() -> Result<()>,
) -> Result<String> {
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
        let digest = crate::setup::verify_runtime_receipt(generation)?;
        otohane_persistence::durable_mkdirs(base, 0o700)?;
        Ok(digest)
    })();
    let digest = match prepared {
        Ok(digest) => digest,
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
    let active = base.join(ACTIVE_RUNTIME);
    let write = |file: &mut std::fs::File| Ok(file.write_all(name.as_bytes())?);
    match std::fs::symlink_metadata(&active) {
        Ok(_) => otohane_persistence::replace_file(&active, parent, write)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            otohane_persistence::publish_file_in(&active, parent, write, 0o600)?;
        }
        Err(error) => return Err(error.into()),
    }
    Ok(digest)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn overlap() {
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap().join("home");
        let error = safe_home(&home, &home.join("temp")).unwrap_err();
        assert_eq!(error.kind, ErrorKind::UnsafeRootOverlap);
    }

    #[cfg(unix)]
    #[test]
    fn setup_rejects_unsafe_layout_before_creating_dirs_and_recovers_corrupt_generation() {
        use crate::setup::test_machine::{chmod, FakeMachine};

        let machine = FakeMachine::new();
        let (base, home, temp) = (&machine.base, &machine.home, &machine.temp);
        let real_parent = base.join("real");
        std::fs::create_dir_all(&real_parent).expect("mkdir real");
        let link_parent = base.join("link");
        #[expect(
            clippy::disallowed_methods,
            reason = "test symlink prefix rejection in setup_machine"
        )]
        std::os::unix::fs::symlink(&real_parent, &link_parent).expect("symlink parent");
        let bad_home = link_parent.join("home");

        let defaults = RuntimeSourceOverrides::default();
        let offline_defaults = SetupMode::Install {
            offline: true,
            sources: &defaults,
        };
        let err = setup_machine(offline_defaults, Some(&bad_home), Some(temp))
            .expect_err("symlink prefix home must fail");
        assert!(
            matches!(err, SetupFailure::Refused(ref e) if e.kind == ErrorKind::UnsafeRootAlias)
        );
        assert!(!real_parent.join("home").exists());

        let overlap_home = base.join("overlap-home");
        let overlap_temp = overlap_home.join("tmp");
        let err = setup_machine(offline_defaults, Some(&overlap_home), Some(&overlap_temp))
            .expect_err("overlapping home/temp must fail");
        assert!(
            matches!(err, SetupFailure::Refused(ref e) if e.kind == ErrorKind::UnsafeRootOverlap)
        );
        assert!(!overlap_home.exists());

        machine.write_config(&format!(
            "[paths]\nffmpeg = \"{}\"\n",
            base.join("ffmpeg").display()
        ));
        let install = SetupMode::Install {
            offline: true,
            sources: &machine.sources,
        };
        setup_machine(install, Some(home), Some(temp)).expect("initial install");

        let lock = otohane_persistence::try_exclusive_lock(home.join("setup.lock"))
            .expect("lock setup.lock")
            .expect("acquired setup.lock");
        let busy = setup_machine(install, Some(home), Some(temp))
            .expect_err("concurrent setup must return setup_busy");
        assert!(matches!(busy, SetupFailure::Refused(ref e) if e.kind == ErrorKind::SetupBusy));
        drop(lock);

        chmod(home, 0o755);
        let bad_perm = setup_machine(SetupMode::Verify, Some(home), Some(temp))
            .expect_err("verify must reject non-private OTOHANE_HOME");
        assert!(
            matches!(bad_perm, SetupFailure::Refused(ref e) if e.kind == ErrorKind::UnsafePermissions)
        );
        chmod(home, 0o700);

        let active_ptr = home
            .join("runtime")
            .join(RUNTIME_DIRECTORY_NAME)
            .join(ACTIVE_RUNTIME);
        std::fs::write(&active_ptr, "corrupt-generation-pointer").expect("corrupt pointer");
        assert!(setup_machine(SetupMode::Verify, Some(home), Some(temp)).is_err());

        setup_machine(install, Some(home), Some(temp))
            .expect("install recovers corrupt current-generation");
        assert!(setup_machine(SetupMode::Verify, Some(home), Some(temp)).is_ok());

        let expanded =
            temp_root_candidate(Some(Path::new("~/otohane-temp-test"))).expect("tilde temp root");
        assert!(expanded.is_absolute());
        assert!(expanded.ends_with("otohane-temp-test"));
    }
}
