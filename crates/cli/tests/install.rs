#![cfg(test)]
#![cfg(unix)]

use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};

fn write_executable(path: &Path, content: &str) {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, content).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn install_json_keeps_runtime_setup_diagnostics_on_stderr() {
    use otohane_foundation::config::Resource;
    use otohane_perception::setup::{digest, CTC_MODEL_REVISION};

    let fixture = tempfile::tempdir().unwrap();
    let base = fixture.path().canonicalize().unwrap();
    let home = base.join("home");
    let bin = base.join("bin");
    fs::create_dir(&bin).unwrap();
    write_executable(&bin.join("ffmpeg"), "#!/bin/sh\nexit 0\n");
    fs::write(base.join("model.onnx"), b"model").unwrap();
    fs::write(
        base.join("model-manifest.json"),
        serde_json::json!({
            "revision": CTC_MODEL_REVISION,
            "sha256": digest(&base.join("model.onnx")).unwrap(),
            "precision": "fp32",
            "output": "logits",
            "stride": 320
        })
        .to_string(),
    )
    .unwrap();
    fs::write(base.join("ort"), b"library").unwrap();

    let command = || {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_otohane"));
        cmd.args(["--json", "install", "--machine-home"])
            .arg(&home)
            .env("OTOHANE_CTC_ONNX_DIR", &base)
            .env("ORT_DYLIB_PATH", base.join("ort"))
            .env("OTOHANE_TEMP_ROOT", base.join("temp"))
            .env("PATH", &bin)
            .env("OTOHANE_FFMPEG", bin.join("ffmpeg"));
        cmd
    };

    let output = command()
        .env("OTOHANE_ORT_SHA256", "0".repeat(64))
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(4));
    let report = otohane_persistence::strict_json_loads(&output.stdout).unwrap();
    assert!(
        report["issues"][0]["message"]
            .as_str()
            .unwrap()
            .contains("SHA-256 mismatch"),
        "{report}"
    );

    let output = command().output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    let report = otohane_persistence::strict_json_loads(&output.stdout).unwrap();
    assert_eq!(report["operation"], "install");
    assert!(command().arg("--verify").status().unwrap().success());

    let installed = || {
        let mut cmd = command();
        cmd.env_remove("OTOHANE_CTC_ONNX_DIR")
            .env_remove("ORT_DYLIB_PATH");
        cmd
    };

    let config = home.join("config");
    assert_eq!(
        fs::metadata(home.join("secrets"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );
    for resource in [Resource::Vocabulary, Resource::EditingProfile] {
        let path = config.join(resource.name());
        assert_eq!(fs::read(&path).unwrap(), resource.embedded());
        fs::remove_file(&path).unwrap();
        let failed = installed().arg("--verify").output().unwrap();
        assert_eq!(failed.status.code(), Some(4));
        assert!(String::from_utf8_lossy(&failed.stdout).contains(resource.name()));
        assert!(!path.exists());
        assert!(installed().output().unwrap().status.success());
        assert_eq!(fs::read(&path).unwrap(), resource.embedded());
        for invalid in ["{", "{}", "schema_version='unsupported'"] {
            fs::write(&path, invalid).unwrap();
            for args in [&["--verify"][..], &[]] {
                let failed = installed().args(args).output().unwrap();
                assert_eq!(failed.status.code(), Some(4));
                assert!(String::from_utf8_lossy(&failed.stdout).contains(resource.name()));
                assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
            }
        }
        let mut custom = resource.embedded().to_vec();
        custom.extend_from_slice(b"\n  \n");
        fs::write(&path, &custom).unwrap();
        assert!(installed().output().unwrap().status.success());
        assert_eq!(fs::read(&path).unwrap(), custom);
    }

    let path = config.join("vocabulary.toml");
    let original = base.join("original");
    fs::rename(&path, &original).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "exercise configuration symlink rejection"
    )]
    std::os::unix::fs::symlink(&original, &path).unwrap();
    assert!(!installed().output().unwrap().status.success());
    assert!(!installed()
        .arg("--verify")
        .output()
        .unwrap()
        .status
        .success());
    fs::remove_file(&path).unwrap();
    fs::rename(original, path).unwrap();

    let runtime = PathBuf::from(report["runtime"].as_str().unwrap());
    fs::write(runtime.join("onnxruntime"), b"tampered").unwrap();
    assert!(!installed().arg("--verify").status().unwrap().success());
    assert!(!installed().status().unwrap().success());
    assert!(command().status().unwrap().success());
    assert!(installed().arg("--verify").status().unwrap().success());
}
