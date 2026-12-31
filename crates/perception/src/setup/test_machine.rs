use super::{RuntimeSourceOverrides, CTC_MODEL_REVISION};
use crate::digest::path_sha256;
use otohane_foundation::config::MACHINE_CONFIG_FILE;
use std::{
    fs::{self, Permissions},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

pub(crate) struct FakeMachine {
    _root: tempfile::TempDir,
    pub base: PathBuf,
    pub home: PathBuf,
    pub temp: PathBuf,
    pub sources: RuntimeSourceOverrides,
}

impl FakeMachine {
    pub fn new() -> Self {
        let root = tempfile::tempdir().expect("tempdir");
        let base = root.path().canonicalize().expect("canonicalize");
        let home = base.join("home");
        private_dir(&home);
        for tool in ["ffmpeg", "ffprobe", "soundcraft-cli"] {
            executable(&base.join(tool));
        }
        let onnx_dir = base.join("onnx");
        private_dir(&onnx_dir);
        let model = onnx_dir.join("model.onnx");
        fs::write(&model, b"synthetic-model").expect("write model");
        fs::write(
            onnx_dir.join("model-manifest.json"),
            serde_json::json!({
                "revision": CTC_MODEL_REVISION,
                "sha256": path_sha256(&model).expect("digest model"),
                "precision": "fp32",
                "output": "logits",
                "stride": 320
            })
            .to_string(),
        )
        .expect("write manifest");
        let ort_lib = base.join("libonnxruntime.dylib");
        fs::write(&ort_lib, b"synthetic-ort").expect("write ort");
        Self {
            _root: root,
            temp: base.join("temp"),
            home,
            sources: RuntimeSourceOverrides {
                onnx_dir: Some(onnx_dir),
                ort_lib: Some(ort_lib),
            },
            base,
        }
    }

    pub fn write_config(&self, body: &str) {
        fs::write(
            self.home.join(MACHINE_CONFIG_FILE),
            format!("schema = \"otohane.machine.v1\"\n{body}"),
        )
        .expect("write config");
    }
}

pub(crate) fn chmod(path: &Path, mode: u32) {
    fs::set_permissions(path, Permissions::from_mode(mode)).expect("chmod");
}

pub(crate) fn private_dir(path: &Path) {
    fs::create_dir_all(path).expect("mkdir");
    chmod(path, 0o700);
}

pub(crate) fn executable(path: &Path) {
    fs::write(path, "#!/bin/sh\nexit 0\n").expect("write tool");
    chmod(path, 0o755);
}
