mod archive;
mod assets;
mod preflight;
use crate::{Error, Result};
pub use assets::{digest, local_ffmpeg, require_executable};
pub(crate) use preflight::preflight;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
pub const RECEIPT: &str = "install-receipt.json";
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
const INSTALL_HINT: &str = "set OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH, then run otohane install";
pub(crate) const DOWNLOAD_CACHE: &str = ".onnx-setup-cache";

fn path_var(name: &str) -> Option<PathBuf> {
    env::var_os(name).filter(|v| !v.is_empty()).map(Into::into)
}
fn text_var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.is_empty())
}
pub(crate) fn model_source_configured(offline: bool) -> bool {
    path_var("OTOHANE_CTC_ONNX_DIR").is_some()
        || (!offline && text_var("OTOHANE_CTC_ONNX_URL").is_some())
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
pub(crate) fn install(root: &Path, cache: &Path, offline: bool) -> Result<()> {
    otohane_persistence::durable_mkdirs(root, 0o700)?;
    let model = path_var("OTOHANE_CTC_ONNX_DIR");
    for (name, key, path) in [
        (
            FILES[1],
            "OTOHANE_CTC_MANIFEST",
            model.as_ref().map(|d| d.join(FILES[1])),
        ),
        (
            FILES[0],
            "OTOHANE_CTC_ONNX",
            model.map(|d| d.join(FILES[0])),
        ),
        (FILES[2], "OTOHANE_ORT", path_var("ORT_DYLIB_PATH")),
    ] {
        let pin = text_var(&format!("{key}_SHA256"));
        let source = match path {
            Some(path) => path,
            None => {
                let url = text_var(&format!("{key}_URL")).ok_or_else(|| Error::value(format!("provide OTOHANE_CTC_ONNX_DIR and ORT_DYLIB_PATH or {key}_URL with {key}_SHA256")))?;
                assets::fetch_artifact(
                    &json!({"filename":name,"sha256":pin.as_deref().ok_or_else(||Error::value(format!("missing {key}_SHA256")))?,"url":url}),
                    cache,
                    offline,
                )?
            }
        };
        let target = root.join(name);
        if key == "OTOHANE_ORT" && archive::extract(&source, &target, pin.as_deref())? {
            continue;
        }
        let expected = match pin {
            Some(pin) => pin,
            None => digest(&source)?,
        };
        otohane_foundation::clone_copy::clone_copy2(source, &target, true)?;
        if digest(&target)? != expected {
            return Err(Error::value(format!("{name} SHA-256 mismatch")));
        }
    }
    let value = receipt(root)?;
    fs::write(root.join(RECEIPT), serde_json::to_vec(&value)?)?;
    Ok(())
}
