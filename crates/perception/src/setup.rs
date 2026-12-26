mod archive;
mod assets;
mod preflight;
use crate::{Error, Result};
pub use assets::{digest, local_ffmpeg, require_executable};
pub(crate) use assets::{find_executable, local_ffmpeg_for_home};
pub(crate) use preflight::preflight;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
pub const RECEIPT: &str = "install-receipt.json";
pub const PINNED_RUNTIME_RELEASE: &str = "runtime-beatrice-v4";
pub const PINNED_RUNTIME_REPOSITORY: &str = "tokuiten3/otohane";
pub const PLATFORM: Option<&str> = if cfg!(all(windows, target_arch = "x86_64")) {
    Some("windows-x86_64")
} else if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
    Some("macos-arm64")
} else if cfg!(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "x86_64"
)) {
    Some("linux-x86_64")
} else if cfg!(all(
    target_os = "linux",
    target_env = "gnu",
    target_arch = "aarch64"
)) {
    Some("linux-aarch64")
} else {
    None
};
pub const CTC_MODEL_REVISION: &str = "f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99";

pub const ORT_LIBRARY: &str = if cfg!(windows) {
    "onnxruntime.dll"
} else {
    "onnxruntime"
};
const FILES: [&str; 3] = ["model.onnx", "model-manifest.json", ORT_LIBRARY];
const RECEIPT_SCHEMA: &str = "otohane.onnx-install.v1";
const INSTALL_HINT: &str = "run otohane install --onnx-dir DIR --ort-lib LIB (or set OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH)";
pub(crate) const DOWNLOAD_CACHE: &str = ".onnx-setup-cache";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedAsset {
    pub filename: &'static str,
    pub url: &'static str,
    pub sha256: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinnedRuntimeRelease {
    pub tag: &'static str,
    pub model: Option<PinnedAsset>,
    pub manifest: Option<PinnedAsset>,
    pub ort: Option<PinnedAsset>,
}

impl PinnedRuntimeRelease {
    pub fn is_complete(self) -> bool {
        self.model.is_some() && self.manifest.is_some() && self.ort.is_some()
    }
}

const PINNED_MODEL: PinnedAsset = PinnedAsset {
    filename: "model.onnx",
    url: "https://github.com/tokuiten3/otohane/releases/download/runtime-beatrice-v4/model.onnx",
    sha256: "22971272d7c09a10af439801f74c565a34e0ef67d16e2cd3c64b0503cce2ef69",
};

const PINNED_MANIFEST: PinnedAsset = PinnedAsset {
    filename: "model-manifest.json",
    url: "https://github.com/tokuiten3/otohane/releases/download/runtime-beatrice-v4/model-manifest.json",
    sha256: "642a7c08655de6c17d88e23b962ff51c2a7780f45212b753b79ab23627c53333",
};

const PINNED_ORT_MACOS_ARM64: PinnedAsset = PinnedAsset {
    filename: "onnxruntime-osx-arm64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-osx-arm64-1.26.0.tgz",
    sha256: "7a1280bbb1701ea514f71828765237e7896e0f2e1cd332f1f70dbd5c3e33aca3",
};

const PINNED_ORT_LINUX_X86_64: PinnedAsset = PinnedAsset {
    filename: "onnxruntime-linux-x64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-linux-x64-1.26.0.tgz",
    sha256: "1254da24fb389cf39dc0ff3451ab48301740ffbfcbaf646849df92f80ee92c57",
};

const PINNED_ORT_LINUX_AARCH64: PinnedAsset = PinnedAsset {
    filename: "onnxruntime-linux-aarch64-1.26.0.tgz",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-linux-aarch64-1.26.0.tgz",
    sha256: "34ff1c2d0f12e2cf3d33a0c5f82e39792e1d581fbd6968fd7c30d173654be01a",
};

const PINNED_ORT_WINDOWS_X86_64: PinnedAsset = PinnedAsset {
    filename: "onnxruntime-win-x64-1.26.0.zip",
    url: "https://github.com/microsoft/onnxruntime/releases/download/v1.26.0/onnxruntime-win-x64-1.26.0.zip",
    sha256: "6ebe99b5564bf4d029b6e93eac9ff423682b6212eade769e9ca3f685eaf500b4",
};

pub fn pinned_runtime_release(platform: Option<&str>) -> PinnedRuntimeRelease {
    let ort = match platform {
        Some("macos-arm64") => Some(PINNED_ORT_MACOS_ARM64),
        Some("linux-x86_64") => Some(PINNED_ORT_LINUX_X86_64),
        Some("linux-aarch64") => Some(PINNED_ORT_LINUX_AARCH64),
        Some("windows-x86_64") => Some(PINNED_ORT_WINDOWS_X86_64),
        _ => None,
    };
    PinnedRuntimeRelease {
        tag: PINNED_RUNTIME_RELEASE,
        model: Some(PINNED_MODEL),
        manifest: Some(PINNED_MANIFEST),
        ort,
    }
}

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
pub(crate) fn model_source_configured_with(
    offline: bool,
    sources: &RuntimeSourceOverrides,
) -> bool {
    sources.has_overrides()
        || path_var("OTOHANE_CTC_ONNX_DIR").is_some()
        || (!offline && text_var("OTOHANE_CTC_ONNX_URL").is_some())
        || (!offline && pinned_runtime_release(PLATFORM).is_complete())
}
pub fn model_root(configured: Option<&Path>) -> Result<PathBuf> {
    #[cfg(debug_assertions)]
    if configured.is_none() {
        if let Some(dir) = path_var("OTOHANE_CTC_ONNX_DIR") {
            if !dir.join(FILES[2]).is_file() {
                return Err(Error::value(format!(
                    "OTOHANE_CTC_ONNX_DIR must contain {}",
                    FILES[2]
                )));
            }
            return Ok(dir);
        }
    }
    let base = match configured {
        Some(path) => path.to_owned(),
        None => crate::setup_machine::machine_home_candidate(None)?
            .join("runtime")
            .join(crate::local::RUNTIME_DIRECTORY_NAME),
    };
    let root = crate::local::active_runtime_root(&base)?;
    verify_runtime_receipt(&root)?;
    Ok(root)
}
fn receipt(root: &Path) -> Result<Value> {
    let mut files = serde_json::Map::new();
    for name in FILES {
        let path = root.join(name);
        if !otohane_persistence::path_snapshot(&path)?.is_file() {
            return Err(Error::value("invalid ONNX runtime file"));
        }
        files.insert(name.into(), json!(digest(&path)?));
    }
    let manifest: Value = serde_json::from_slice(&fs::read(root.join(FILES[1]))?)?;
    if manifest["revision"] != CTC_MODEL_REVISION
        || manifest["sha256"] != files[FILES[0]]
        || manifest["precision"] != "fp32"
        || manifest["output"] != "logits"
        || manifest["stride"] != 320
    {
        return Err(Error::value("invalid Beatrice ONNX manifest or digest"));
    }
    let hash = format!("{:x}", Sha256::digest(serde_json::to_vec(&files)?));
    Ok(json!({"schema":RECEIPT_SCHEMA,"files":files,"receipt_digest":hash}))
}
pub(crate) fn verify_runtime_receipt(root: &Path) -> Result<Value> {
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
    if saved != receipt(root)? {
        return Err(Error::value("ONNX installation digest mismatch"));
    }
    Ok(saved)
}
pub(crate) fn install_with_sources(
    root: &Path,
    cache: &Path,
    offline: bool,
    sources: &RuntimeSourceOverrides,
) -> Result<()> {
    otohane_persistence::durable_mkdirs(root, 0o700)?;
    let model = sources
        .onnx_dir
        .clone()
        .or_else(|| path_var("OTOHANE_CTC_ONNX_DIR"));
    let ort_local = sources
        .ort_lib
        .clone()
        .or_else(|| path_var("ORT_DYLIB_PATH"));
    let pinned = pinned_runtime_release(PLATFORM);
    for (name, key, path, release_asset) in [
        (
            FILES[1],
            "OTOHANE_CTC_MANIFEST",
            model.as_ref().map(|d| d.join(FILES[1])),
            pinned.manifest,
        ),
        (
            FILES[0],
            "OTOHANE_CTC_ONNX",
            model.map(|d| d.join(FILES[0])),
            pinned.model,
        ),
        (FILES[2], "OTOHANE_ORT", ort_local, pinned.ort),
    ] {
        let pin = text_var(&format!("{key}_SHA256"));
        let (source, effective_pin) = match path {
            Some(path) => {
                let expected = match pin {
                    Some(pin) => pin,
                    None => digest(&path)?,
                };
                (path, expected)
            }
            None => {
                let (url, expected, filename) = match text_var(&format!("{key}_URL")) {
                    Some(url) => {
                        let sha =
                            pin.ok_or_else(|| Error::value(format!("missing {key}_SHA256")))?;
                        (url, sha, name)
                    }
                    None => match release_asset {
                        Some(asset) => (
                            asset.url.to_owned(),
                            asset.sha256.to_owned(),
                            asset.filename,
                        ),
                        None => {
                            return Err(Error::value(format!(
                                "provide --onnx-dir and --ort-lib, OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH, or {key}_URL with {key}_SHA256 (pinned release {PINNED_RUNTIME_RELEASE} assets are not yet bundled)"
                            )));
                        }
                    },
                };
                let fetched = assets::fetch_artifact(
                    &json!({"filename":filename,"sha256":expected,"url":url}),
                    cache,
                    offline,
                )?;
                (fetched, expected)
            }
        };
        let target = root.join(name);
        if key == "OTOHANE_ORT" && archive::extract(&source, &target, Some(&effective_pin))? {
            continue;
        }
        otohane_foundation::clone_copy::clone_copy2(source, &target, true)?;
        if digest(&target)? != effective_pin {
            return Err(Error::value(format!("{name} SHA-256 mismatch")));
        }
    }
    let value = receipt(root)?;
    fs::write(root.join(RECEIPT), serde_json::to_vec(&value)?)?;
    Ok(())
}
