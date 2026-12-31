use crate::setup::{find_executable, require_executable, require_private_directory};
use otohane_foundation::config::{
    AsrProviderEntry, FallbackPolicy, MachineConfig, MACHINE_CONFIG_FILE,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    path::{Path, PathBuf},
};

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

impl DiagnosticCheck {
    fn new(name: impl Into<String>, status: CheckStatus, message: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            status,
            message: message.into(),
            path: None,
            hint: None,
        }
    }

    fn at(self, path: impl Into<PathBuf>) -> Self {
        Self {
            path: Some(path.into()),
            ..self
        }
    }

    fn hint(self, hint: impl Into<String>) -> Self {
        Self {
            hint: Some(hint.into()),
            ..self
        }
    }
}

fn check_onnx_runtime(home: &Path) -> DiagnosticCheck {
    let check = |status, message: String| DiagnosticCheck::new("onnx_runtime", status, message);
    let base = home
        .join("runtime")
        .join(crate::local::RUNTIME_DIRECTORY_NAME);
    let root = match crate::local::active_runtime_root(&base) {
        Ok(root) => root,
        Err(error) => {
            return check(CheckStatus::Error, error.message)
                .at(base)
                .hint("reinstall ONNX runtime with: otohane install --onnx-dir DIR --ort-lib LIB");
        }
    };
    if !root.join(crate::setup::RECEIPT).exists() {
        return check(
            CheckStatus::Missing,
            "ONNX alignment runtime is not installed".into(),
        )
        .at(root)
        .hint("run otohane install --onnx-dir DIR --ort-lib LIB");
    }
    match crate::setup::verify_runtime_receipt(&root) {
        Ok(digest) => check(
            CheckStatus::Ok,
            format!("ONNX alignment runtime verified ({digest})"),
        )
        .at(root),
        Err(error) => check(CheckStatus::Error, error.message)
            .at(root)
            .hint("reinstall with otohane install --onnx-dir DIR --ort-lib LIB"),
    }
}

fn check_tool(
    name: &str,
    env_var: &str,
    env_value: Option<OsString>,
    configured: Option<PathBuf>,
    program: &str,
    hint: &str,
) -> (DiagnosticCheck, Option<PathBuf>) {
    let missing = |message: String, path: PathBuf| {
        DiagnosticCheck::new(name, CheckStatus::Error, message).at(path)
    };
    let (candidate, found, failed) = if let Some(path) = env_value.filter(|value| !value.is_empty())
    {
        (
            path.to_string_lossy().into_owned(),
            format!("{name} found via {env_var}"),
            missing(
                format!("{env_var} is missing or not executable"),
                path.into(),
            ),
        )
    } else if let Some(path) = configured {
        (
            path.to_string_lossy().into_owned(),
            format!("{name} found"),
            missing(
                format!("configured {name} is missing or not executable"),
                path,
            ),
        )
    } else {
        (
            program.to_owned(),
            format!("{name} found on PATH"),
            DiagnosticCheck::new(name, CheckStatus::Missing, format!("{program} not found")),
        )
    };
    match find_executable(&candidate) {
        Ok(path) => (
            DiagnosticCheck::new(name, CheckStatus::Ok, found).at(path.clone()),
            Some(path),
        ),
        Err(_) => (failed.hint(hint), None),
    }
}

fn check_ffprobe(ffmpeg_path: Option<&Path>) -> DiagnosticCheck {
    let check = |status, message: &str| DiagnosticCheck::new("ffprobe", status, message);
    let program = otohane_foundation::platform::program("ffprobe");
    if let Some(ffmpeg) = ffmpeg_path {
        let sibling = ffmpeg.with_file_name(&program);
        if sibling.is_file() && require_executable(&sibling).is_ok() {
            return check(CheckStatus::Ok, "ffprobe found next to ffmpeg").at(sibling);
        }
    }
    match find_executable("ffprobe") {
        Ok(found) => check(CheckStatus::Ok, "ffprobe found on PATH").at(found),
        Err(_) => check(CheckStatus::Missing, "ffprobe not found")
            .hint("install ffprobe alongside ffmpeg on PATH"),
    }
}

fn check_asr_provider(
    name: &str,
    entry: &AsrProviderEntry,
    home: &Path,
) -> (DiagnosticCheck, bool) {
    let failed = |message: String, path: Option<PathBuf>, hint: String| DiagnosticCheck {
        path,
        ..DiagnosticCheck::new(format!("asr.{name}"), CheckStatus::Error, message).hint(hint)
    };
    let config_hint = || format!("check [asr.providers.{name}] in config.toml");
    let key = match entry.api_key_file_path(home) {
        Ok(key) => key,
        Err(error) => {
            let message = format!("invalid API key path: {}", error.message);
            return (failed(message, None, config_hint()), false);
        }
    };
    if let Err(error) = crate::cloud_asr::Client::new(entry, key.clone(), None) {
        let message = format!("invalid ASR provider configuration: {}", error.message);
        return (failed(message, key, config_hint()), false);
    }
    if let Some(path) = &key {
        if let Err(reason) = crate::cloud_asr::read_key(path) {
            let hint = format!("ensure '{}' exists with mode 0600 or 0400", path.display());
            return (failed(reason.into(), key, hint), true);
        }
    }
    let ready = DiagnosticCheck {
        path: key,
        ..DiagnosticCheck::new(
            format!("asr.{name}"),
            CheckStatus::Ok,
            format!("{} ({}) ready", entry.provider.as_str(), entry.model),
        )
    };
    (ready, true)
}

fn check_asr_routing(
    config: Option<&MachineConfig>,
    home: &Path,
) -> (DiagnosticCheck, Vec<DiagnosticCheck>) {
    let Some(config) = config else {
        let check = DiagnosticCheck::new(
            "asr",
            CheckStatus::Missing,
            "no ASR providers configured (offline --asr-transcript remains available)",
        )
        .hint("configure [asr] in config.toml to enable cloud ASR");
        return (check, Vec::new());
    };
    let summary = |status, message: String| {
        DiagnosticCheck::new("asr", status, message).at(home.join(MACHINE_CONFIG_FILE))
    };
    if config.asr.order.is_empty() {
        let check = summary(
            CheckStatus::Missing,
            "asr.order is empty (offline --asr-transcript remains available)".into(),
        )
        .hint("set asr.order and [asr.providers.<name>] in config.toml");
        return (check, Vec::new());
    }
    let (provider_checks, clients_ok): (Vec<_>, Vec<_>) = config
        .asr
        .order
        .iter()
        .filter_map(|name| config.asr.providers.get_key_value(name))
        .map(|(name, entry)| check_asr_provider(name, entry, home))
        .unzip();
    let ok_count = provider_checks
        .iter()
        .filter(|check| check.status == CheckStatus::Ok)
        .count();
    let total = provider_checks.len();
    let primary_ok = provider_checks
        .first()
        .is_some_and(|check| check.status == CheckStatus::Ok);
    let check = if !primary_ok {
        summary(
            CheckStatus::Error,
            "primary ASR provider failed verification".into(),
        )
        .hint("check ASR provider configuration and API key permissions")
    } else if clients_ok.contains(&false) {
        summary(
            CheckStatus::Error,
            "ASR provider in asr.order failed static client validation".into(),
        )
        .hint("fix invalid [asr.providers.<name>] entries in config.toml")
    } else {
        match config.asr.when_unavailable {
            FallbackPolicy::Fail => summary(
                CheckStatus::Ok,
                format!("primary ASR provider ready ({ok_count}/{total} healthy)"),
            ),
            FallbackPolicy::Next if ok_count == total => {
                summary(CheckStatus::Ok, format!("all {total} ASR providers ready"))
            }
            FallbackPolicy::Next => summary(
                CheckStatus::Warn,
                format!("{ok_count}/{total} ASR providers ready (fallback active)"),
            )
            .hint("repair failing fallback ASR providers in config.toml"),
        }
    };
    (check, provider_checks)
}

fn check_private_directory(
    path: &Path,
    name: &str,
    label: &str,
    missing_message: &str,
) -> DiagnosticCheck {
    let check = |status, message: String| DiagnosticCheck::new(name, status, message).at(path);
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            check(CheckStatus::Missing, missing_message.into())
        }
        Err(error) => check(
            CheckStatus::Error,
            format!("{label} cannot be inspected: {error}"),
        )
        .hint(format!(
            "ensure '{}' is a private directory",
            path.display()
        )),
        Ok(_) => match require_private_directory(path, label) {
            Ok(()) => check(CheckStatus::Ok, format!("{label} is a private directory")),
            Err(error) => check(CheckStatus::Error, error.message).hint(format!(
                "ensure '{}' is a non-symlink directory with mode 0700",
                path.display()
            )),
        },
    }
}

fn check_default_se_library(config: Option<&MachineConfig>, home: &Path) -> DiagnosticCheck {
    let check =
        |status, message: String| DiagnosticCheck::new("default_se_library", status, message);
    let Some(path) = config.and_then(|config| config.se_library_path(home).ok().flatten()) else {
        return check(
            CheckStatus::Missing,
            "default_se_library is not configured (optional)".into(),
        );
    };
    let failed = |message, path: PathBuf| {
        check(CheckStatus::Error, message)
            .at(path)
            .hint("verify paths.default_se_library in config.toml")
    };
    match std::fs::symlink_metadata(&path) {
        Err(error) => {
            return failed(
                format!("configured default_se_library does not exist: {error}"),
                path,
            );
        }
        Ok(meta) if !meta.is_file() || otohane_foundation::platform::link(&meta) => {
            return failed(
                "configured default_se_library must be a regular non-symlink file".into(),
                path,
            );
        }
        Ok(_) => {}
    }
    match otohane_io::se::library::LoadedSeLibrary::load_for_work(&path) {
        Ok(_) => check(
            CheckStatus::Ok,
            "default SE library structure ok (manifest/assets/WAV headers; run 'otohane se check' for full SHA-256 verification)".into(),
        )
        .at(path),
        Err(error) => check(
            CheckStatus::Error,
            format!("invalid default_se_library: {error}"),
        )
        .at(path)
        .hint("verify paths.default_se_library with `otohane se check`"),
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Need {
    Ready,
    NotFailing,
}

fn build_capability(checks: &[DiagnosticCheck], needs: &[(&str, Need)]) -> CapabilityReadiness {
    let unmet = |wanted: Need, blocks: fn(CheckStatus) -> bool| {
        needs
            .iter()
            .filter(move |&&(name, need)| {
                need == wanted
                    && checks
                        .iter()
                        .find(|check| check.name == name)
                        .is_some_and(|check| blocks(check.status))
            })
            .map(|(name, _)| (*name).to_owned())
    };
    let blocking: Vec<String> = unmet(Need::Ready, |status| status != CheckStatus::Ok)
        .chain(unmet(Need::NotFailing, |status| {
            status == CheckStatus::Error
        }))
        .collect();
    CapabilityReadiness {
        ready: blocking.is_empty(),
        checks: needs.iter().map(|(name, _)| (*name).to_owned()).collect(),
        blocking,
    }
}

pub fn diagnose_machine(home: &Path) -> MachineDiagnostics {
    let mut home_check = check_private_directory(
        home,
        "machine_home",
        "OTOHANE_HOME",
        "OTOHANE_HOME directory does not exist yet",
    );
    if home_check.status == CheckStatus::Missing {
        home_check = home_check.hint("run otohane install to initialize OTOHANE_HOME");
    }
    let secrets_check = check_private_directory(
        &home.join("secrets"),
        "secrets",
        "secrets",
        "secrets directory does not exist (optional until cloud ASR keys are stored)",
    );
    let loaded = MachineConfig::load_from_home(home);
    let config_path = home.join(MACHINE_CONFIG_FILE);
    let config_check = match &loaded {
        Ok(Some(_)) => DiagnosticCheck::new("config_toml", CheckStatus::Ok, "config.toml is valid")
            .at(&config_path),
        Ok(None) => DiagnosticCheck::new(
            "config_toml",
            CheckStatus::Missing,
            "config.toml not found (using defaults)",
        )
        .at(&config_path)
        .hint("create config.toml in OTOHANE_HOME to customize tools and ASR"),
        Err(error) => {
            DiagnosticCheck::new("config_toml", CheckStatus::Error, error.message.as_str())
                .at(&config_path)
                .hint("fix config.toml syntax or schema errors")
        }
    };
    let config = loaded.as_ref().ok().and_then(Option::as_ref);

    let onnx_check = check_onnx_runtime(home);
    let (ffmpeg_check, ffmpeg_path) = check_tool(
        "ffmpeg",
        "OTOHANE_FFMPEG",
        std::env::var_os("OTOHANE_FFMPEG"),
        config.and_then(|config| config.ffmpeg_path(home).ok().flatten()),
        "ffmpeg",
        "install ffmpeg on PATH or set paths.ffmpeg in config.toml",
    );
    let ffprobe_check = check_ffprobe(ffmpeg_path.as_deref());
    let (soundcraft_check, _) = check_tool(
        "soundcraft",
        "OTOHANE_SOUNDCRAFT_BINARY",
        std::env::var_os("OTOHANE_SOUNDCRAFT_BINARY"),
        config.and_then(|config| config.soundcraft_path(home).ok().flatten()),
        "soundcraft-cli",
        "install soundcraft-cli on PATH or set paths.soundcraft in config.toml",
    );
    let (asr_check, asr_providers) = if loaded.is_ok() {
        check_asr_routing(config, home)
    } else {
        let check = DiagnosticCheck::new(
            "asr",
            CheckStatus::Error,
            "cannot verify ASR providers because config.toml is invalid",
        )
        .at(config_path)
        .hint("fix config.toml first");
        (check, Vec::new())
    };

    let mut checks = vec![
        home_check,
        secrets_check,
        config_check,
        onnx_check,
        ffmpeg_check,
        ffprobe_check,
        soundcraft_check,
        asr_check,
    ];
    checks.extend(asr_providers);
    checks.push(check_default_se_library(config, home));

    let align = build_capability(
        &checks,
        &[
            ("machine_home", Need::NotFailing),
            ("config_toml", Need::NotFailing),
            ("onnx_runtime", Need::Ready),
            ("ffmpeg", Need::Ready),
        ],
    );
    let edit = build_capability(
        &checks,
        &[
            ("machine_home", Need::NotFailing),
            ("secrets", Need::NotFailing),
            ("config_toml", Need::NotFailing),
            ("onnx_runtime", Need::Ready),
            ("ffmpeg", Need::Ready),
            ("ffprobe", Need::Ready),
            ("asr", Need::NotFailing),
            ("default_se_library", Need::NotFailing),
        ],
    );
    let render = build_capability(
        &checks,
        &[
            ("machine_home", Need::NotFailing),
            ("config_toml", Need::NotFailing),
            ("ffmpeg", Need::Ready),
            ("ffprobe", Need::Ready),
            ("soundcraft", Need::Ready),
            ("default_se_library", Need::NotFailing),
        ],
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
#[cfg(unix)]
mod tests {
    use super::*;
    use crate::setup::test_machine::{chmod, executable, private_dir, FakeMachine};
    use crate::setup_machine::{setup_machine, SetupMode};

    #[test]
    fn readiness_follows_the_runtime_keys_library_and_configuration() {
        let machine = FakeMachine::new();
        let home = &machine.home;
        let se_library = machine.base.join("library.yaml");
        std::fs::write(
            &se_library,
            "schema: otohane.se-library.v1\nid: test\nassets: []\n",
        )
        .expect("write se library");
        let key = home.join("secrets/openai.key");
        private_dir(&home.join("secrets"));
        std::fs::write(&key, "sk-synthetic-test-key\n").expect("write key");
        chmod(&key, 0o600);
        machine.write_config(&format!(
            r#"
[paths]
ffmpeg = "{base}/ffmpeg"
soundcraft = "{base}/soundcraft-cli"
default_se_library = "{base}/library.yaml"

[asr]
order = ["openai"]
when_unavailable = "fail"

[asr.providers.openai]
provider = "openai"
model = "gpt-transcribe"
api_key_file = "{key}"
"#,
            base = machine.base.display(),
            key = key.display()
        ));

        let before = diagnose_machine(home).capabilities;
        assert_eq!(before.align.blocking, ["onnx_runtime"]);
        assert!(before.render.ready);

        let install = SetupMode::Install {
            offline: true,
            sources: &machine.sources,
        };
        setup_machine(install, Some(home), Some(&machine.temp)).expect("install");
        let ready = diagnose_machine(home);
        assert!(ready.ok, "{ready:?}");
        assert!(ready.capabilities.align.ready);
        assert!(ready.capabilities.edit.ready);
        assert!(ready.capabilities.render.ready);
        let se_check = ready
            .checks
            .iter()
            .find(|check| check.name == "default_se_library")
            .expect("default_se_library check");
        assert_eq!(se_check.status, CheckStatus::Ok);
        assert!(se_check.message.contains("structure ok"));
        assert!(se_check.message.contains("otohane se check"));

        chmod(&key, 0o644);
        let bad_key = diagnose_machine(home);
        assert!(!bad_key.ok);
        assert!(bad_key.capabilities.align.ready);
        assert_eq!(bad_key.capabilities.edit.blocking, ["asr"]);

        std::fs::remove_file(&se_library).expect("remove se library");
        let missing_library = diagnose_machine(home).capabilities;
        assert_eq!(missing_library.render.blocking, ["default_se_library"]);

        std::fs::write(home.join(MACHINE_CONFIG_FILE), "invalid = [").expect("corrupt config");
        let broken = diagnose_machine(home);
        assert!(!broken.ok);
        assert!(!broken.capabilities.align.ready);
        assert!(!broken.capabilities.edit.ready);
        assert!(!broken.capabilities.render.ready);
    }

    #[test]
    fn doctor_checks_precedence_asr_routing_se_library_permissions_and_align_without_ffprobe() {
        let machine = FakeMachine::new();
        let (base, home) = (&machine.base, &machine.home);
        let env_bin = base.join("env-ffmpeg");
        executable(&env_bin);
        let (check, resolved) = check_tool(
            "ffmpeg",
            "OTOHANE_FFMPEG",
            Some(env_bin.clone().into_os_string()),
            Some(base.join("ffmpeg")),
            "ffmpeg",
            "hint",
        );
        assert_eq!(check.status, CheckStatus::Ok);
        assert_eq!(resolved, Some(env_bin));

        private_dir(&home.join("secrets"));
        let good_key = home.join("secrets/good.key");
        let bad_key = home.join("secrets/bad.key");
        std::fs::write(&good_key, "sk-good\n").expect("write good key");
        std::fs::write(&bad_key, "sk-bad\n").expect("write bad key");
        chmod(&good_key, 0o600);
        chmod(&bad_key, 0o644);

        let with_keys = |primary: &Path, backup: &Path| {
            MachineConfig::parse_toml(&format!(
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
                primary.display(),
                backup.display()
            ))
            .expect("parse config")
        };
        let primary_bad = with_keys(&bad_key, &good_key);
        let (summary, providers) = check_asr_routing(Some(&primary_bad), home);
        assert_eq!(summary.status, CheckStatus::Error);
        assert_eq!(
            providers[0].message,
            "API key file must be owned by the current user with mode 0400 or 0600"
        );

        let backup_bad_key = with_keys(&good_key, &bad_key);
        let (summary, _) = check_asr_routing(Some(&backup_bad_key), home);
        assert_eq!(summary.status, CheckStatus::Warn);

        let mut backup_bad_client = backup_bad_key.clone();
        if let Some(entry) = backup_bad_client.asr.providers.get_mut("backup") {
            entry.model = "invalid model with spaces".into();
        }
        let (summary, _) = check_asr_routing(Some(&backup_bad_client), home);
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
        let cfg_link_se = MachineConfig::parse_toml(&format!(
            "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = \"{}\"\n",
            link_se.display()
        ))
        .expect("parse link se");
        assert_eq!(
            check_default_se_library(Some(&cfg_link_se), home).status,
            CheckStatus::Error
        );

        let invalid_se = base.join("invalid-se.yaml");
        std::fs::write(&invalid_se, "schema: wrong\nid: bad\nassets: []\n")
            .expect("write invalid se");
        let cfg_invalid_se = MachineConfig::parse_toml(&format!(
            "schema = \"otohane.machine.v1\"\n[paths]\ndefault_se_library = \"{}\"\n",
            invalid_se.display()
        ))
        .expect("parse invalid se");
        assert_eq!(
            check_default_se_library(Some(&cfg_invalid_se), home).status,
            CheckStatus::Error
        );

        chmod(&home.join("secrets"), 0o755);
        let bad_secrets_diag = diagnose_machine(home);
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
