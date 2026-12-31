mod archive;
mod assets;
mod generation;
mod preflight;
#[cfg(test)]
#[cfg(unix)]
pub(crate) mod test_machine;
use crate::digest::path_sha256;
use crate::{Error, ErrorKind, Result};
use assets::{fetch_artifact, Artifact};
pub(crate) use assets::{find_executable, local_ffmpeg_for_home};
pub use assets::{local_ffmpeg, require_executable};
pub(crate) use generation::{
    active_runtime_root, runtime_base, ACTIVE_RUNTIME, RUNTIME_DIRECTORY_NAME,
};
pub(crate) use preflight::preflight;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
pub const RECEIPT: &str = "install-receipt.json";
pub const CTC_MODEL_REVISION: &str = "f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99";
pub(crate) const CTC_STRIDE: usize = 320;

pub const ORT_LIBRARY: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else {
    "onnxruntime"
};
pub(crate) const MODEL_FILE: &str = "model.onnx";
pub(crate) const MANIFEST_FILE: &str = "model-manifest.json";
const FILES: [&str; 3] = [MODEL_FILE, MANIFEST_FILE, ORT_LIBRARY];
const RECEIPT_SCHEMA: &str = "otohane.onnx-install.v1";
const INSTALL_HINT: &str = "run otohane install --onnx-dir DIR --ort-lib LIB (or set OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH)";
pub(crate) const DOWNLOAD_CACHE: &str = ".onnx-setup-cache";

const PINNED_MODEL: Artifact<'static> = Artifact {
    filename: MODEL_FILE,
    url: "https://github.com/tokuiten3/otohane/releases/download/runtime-beatrice-v4/model.onnx",
    sha256: "22971272d7c09a10af439801f74c565a34e0ef67d16e2cd3c64b0503cce2ef69",
};

const PINNED_MANIFEST: Artifact<'static> = Artifact {
    filename: MANIFEST_FILE,
    url: "https://github.com/tokuiten3/otohane/releases/download/runtime-beatrice-v4/model-manifest.json",
    sha256: "642a7c08655de6c17d88e23b962ff51c2a7780f45212b753b79ab23627c53333",
};

const PINNED_ORT_MACOS_ARM64: Artifact<'static> = Artifact {
    filename: "onnxruntime-osx-arm64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-osx-arm64-1.26.0.tgz",
    sha256: "7a1280bbb1701ea514f71828765237e7896e0f2e1cd332f1f70dbd5c3e33aca3",
};

const PINNED_ORT_LINUX_X86_64: Artifact<'static> = Artifact {
    filename: "onnxruntime-linux-x64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-linux-x64-1.26.0.tgz",
    sha256: "1254da24fb389cf39dc0ff3451ab48301740ffbfcbaf646849df92f80ee92c57",
};

const PINNED_ORT_LINUX_AARCH64: Artifact<'static> = Artifact {
    filename: "onnxruntime-linux-aarch64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-linux-aarch64-1.26.0.tgz",
    sha256: "34ff1c2d0f12e2cf3d33a0c5f82e39792e1d581fbd6968fd7c30d173654be01a",
};

const PINNED_ORT_WINDOWS_X86_64: Artifact<'static> = Artifact {
    filename: "onnxruntime-win-x64-1.26.0.zip",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-win-x64-1.26.0.zip",
    sha256: "6ebe99b5564bf4d029b6e93eac9ff423682b6212eade769e9ca3f685eaf500b4",
};

const PINNED_ORT: Option<Artifact<'static>> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some(PINNED_ORT_WINDOWS_X86_64)
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some(PINNED_ORT_MACOS_ARM64)
} else if cfg!(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64"
)) {
    Some(PINNED_ORT_LINUX_X86_64)
} else if cfg!(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "aarch64"
)) {
    Some(PINNED_ORT_LINUX_AARCH64)
} else {
    None
};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RuntimeSourceOverrides {
    pub onnx_dir: Option<PathBuf>,
    pub ort_lib: Option<PathBuf>,
}

impl RuntimeSourceOverrides {
    pub fn has_overrides(&self) -> bool {
        self.onnx_dir.is_some() || self.ort_lib.is_some()
    }
}

fn path_var(name: &str) -> Option<PathBuf> {
    env::var_os(name).filter(|v| !v.is_empty()).map(Into::into)
}
fn text_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}

pub(crate) fn default_model_source_exists() -> bool {
    path_var("OTOHANE_CTC_ONNX_DIR").is_some()
        || text_var("OTOHANE_CTC_ONNX_URL").is_some()
        || PINNED_ORT.is_some()
}

pub(crate) fn require_private_directory(path: &Path, label: &str) -> Result<()> {
    let info = std::fs::symlink_metadata(path)?;
    if !info.is_dir() || otohane_foundation::platform::link(&info) {
        return Err(Error::new(
            ErrorKind::UnsafePermissions,
            format!("{label} must be a non-symlink directory"),
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        if info.uid() != rustix::process::geteuid().as_raw() {
            return Err(Error::new(
                ErrorKind::UnsafePermissions,
                format!("{label} must be owned by the current user"),
            ));
        }
        if info.permissions().mode() & 0o077 != 0 {
            return Err(Error::new(
                ErrorKind::UnsafePermissions,
                format!(
                    "{label} must be private; run: chmod 700 '{}'",
                    path.display()
                ),
            ));
        }
    }
    Ok(())
}

pub fn machine_home_candidate(value: Option<&Path>) -> Result<PathBuf> {
    let raw = match value {
        Some(value) => value.to_path_buf(),
        None => otohane_foundation::config::machine_home()
            .map_err(|e| Error::new(ErrorKind::UnsafeHome, e.to_string()))?,
    };
    if !raw.is_absolute() {
        return Err(Error::new(
            ErrorKind::UnsafeHome,
            "OTOHANE_HOME must be absolute",
        ));
    }
    Ok(raw)
}

pub fn model_root() -> Result<PathBuf> {
    #[cfg(debug_assertions)]
    if let Some(dir) = path_var("OTOHANE_CTC_ONNX_DIR") {
        if !dir.join(ORT_LIBRARY).is_file() {
            return Err(Error::value(format!(
                "OTOHANE_CTC_ONNX_DIR must contain {ORT_LIBRARY}"
            )));
        }
        return Ok(dir);
    }
    let root = active_runtime_root(&runtime_base(&machine_home_candidate(None)?))?;
    verify_runtime_receipt(&root)?;
    Ok(root)
}

pub(crate) fn manifest_matches(manifest: &Value, model_sha256: &str) -> bool {
    manifest["revision"] == CTC_MODEL_REVISION
        && manifest["sha256"] == model_sha256
        && manifest["precision"] == "fp32"
        && manifest["output"] == "logits"
        && manifest["stride"] == CTC_STRIDE
}

#[derive(serde::Serialize)]
struct Receipt {
    schema: &'static str,
    files: serde_json::Map<String, Value>,
    receipt_digest: String,
}

fn receipt(root: &Path) -> Result<Receipt> {
    let mut files = serde_json::Map::new();
    for name in FILES {
        let path = root.join(name);
        if !otohane_persistence::path_snapshot(&path)?.is_file() {
            return Err(Error::value("invalid ONNX runtime file"));
        }
        files.insert(name.into(), json!(path_sha256(&path)?));
    }
    let manifest: Value = serde_json::from_slice(&fs::read(root.join(MANIFEST_FILE))?)?;
    if !files[MODEL_FILE]
        .as_str()
        .is_some_and(|sha256| manifest_matches(&manifest, sha256))
    {
        return Err(Error::value("invalid Beatrice ONNX manifest or digest"));
    }
    Ok(Receipt {
        schema: RECEIPT_SCHEMA,
        receipt_digest: format!("{:x}", Sha256::digest(serde_json::to_vec(&files)?)),
        files,
    })
}
pub(crate) fn verify_runtime_receipt(root: &Path) -> Result<String> {
    let bytes = match fs::read(root.join(RECEIPT)) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Error::value(format!(
                "the ONNX alignment runtime is not installed; {INSTALL_HINT}"
            )))
        }
        read => read?,
    };
    let saved: Value = serde_json::from_slice(&bytes)?;
    if saved["schema"] != RECEIPT_SCHEMA {
        return Err(Error::value(format!(
            "the installed alignment runtime is not an ONNX runtime; {INSTALL_HINT}"
        )));
    }
    let current = receipt(root)?;
    if saved != serde_json::to_value(&current)? {
        return Err(Error::value("ONNX installation digest mismatch"));
    }
    Ok(current.receipt_digest)
}
struct RuntimeFile {
    name: &'static str,
    env_key: &'static str,
    local: Option<PathBuf>,
    pinned: Option<Artifact<'static>>,
}

impl RuntimeFile {
    fn resolve(self, cache: &Path, offline: bool) -> Result<(PathBuf, String)> {
        let key = self.env_key;
        let pin = text_var(&format!("{key}_SHA256"));
        if let Some(path) = self.local {
            let sha256 = match pin {
                Some(pin) => pin,
                None => path_sha256(&path)?,
            };
            return Ok((path, sha256));
        }
        let url = text_var(&format!("{key}_URL"));
        let artifact = match &url {
            Some(url) => Artifact {
                filename: self.name,
                url,
                sha256: pin
                    .as_deref()
                    .ok_or_else(|| Error::value(format!("missing {key}_SHA256")))?,
            },
            None => self.pinned.ok_or_else(|| {
                Error::value(format!(
                    "provide --onnx-dir and --ort-lib, OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH, or {key}_URL with {key}_SHA256 (no pinned asset for current platform)"
                ))
            })?,
        };
        let path = fetch_artifact(artifact, cache, offline)?;
        Ok((path, artifact.sha256.to_owned()))
    }
}

pub(crate) fn install_with_sources(
    root: &Path,
    cache: &Path,
    offline: bool,
    sources: &RuntimeSourceOverrides,
) -> Result<()> {
    otohane_persistence::durable_mkdirs(root, 0o700)?;
    let onnx_dir = sources
        .onnx_dir
        .clone()
        .or_else(|| path_var("OTOHANE_CTC_ONNX_DIR"));
    let ort_lib = sources
        .ort_lib
        .clone()
        .or_else(|| path_var("ORT_DYLIB_PATH"));
    for file in [
        RuntimeFile {
            name: MANIFEST_FILE,
            env_key: "OTOHANE_CTC_MANIFEST",
            local: onnx_dir.as_ref().map(|dir| dir.join(MANIFEST_FILE)),
            pinned: Some(PINNED_MANIFEST),
        },
        RuntimeFile {
            name: MODEL_FILE,
            env_key: "OTOHANE_CTC_ONNX",
            local: onnx_dir.as_ref().map(|dir| dir.join(MODEL_FILE)),
            pinned: Some(PINNED_MODEL),
        },
        RuntimeFile {
            name: ORT_LIBRARY,
            env_key: "OTOHANE_ORT",
            local: ort_lib,
            pinned: PINNED_ORT,
        },
    ] {
        let name = file.name;
        let target = root.join(name);
        let (source, sha256) = file.resolve(cache, offline)?;
        if name == ORT_LIBRARY && archive::extract(&source, &target, &sha256)? {
            continue;
        }
        otohane_foundation::clone_copy::clone_copy2(source, &target)?;
        if path_sha256(&target)? != sha256 {
            return Err(Error::value(format!("{name} SHA-256 mismatch")));
        }
    }
    fs::write(root.join(RECEIPT), serde_json::to_vec(&receipt(root)?)?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_without_any_source_names_the_ways_to_provide_it() {
        let file = RuntimeFile {
            name: ORT_LIBRARY,
            env_key: "OTOHANE_TEST_UNSET",
            local: None,
            pinned: None,
        };
        assert_eq!(
            file.resolve(Path::new("unused"), true).unwrap_err(),
            Error::value("provide --onnx-dir and --ort-lib, OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH, or OTOHANE_TEST_UNSET_URL with OTOHANE_TEST_UNSET_SHA256 (no pinned asset for current platform)")
        );
    }
}
