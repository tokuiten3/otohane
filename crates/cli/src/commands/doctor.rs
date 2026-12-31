use super::cli_args::DoctorArgs;
use crate::util::invalid;
use otohane_perception::setup_machine::{diagnose_machine, machine_home_candidate};
use serde_json::Value;
use std::io;

pub const HELP: &str = "doctor: 実行環境（ONNX・FFmpeg/ffprobe・SoundCraft・ASR・既定SE庫）を用途別（align / edit / render）に診断します。\n  otohane doctor [--machine-home DIR] [--json]";

pub fn run(args: &[String]) -> io::Result<Value> {
    let parsed = DoctorArgs::parse(args)?;
    let home = machine_home_candidate(parsed.machine_home.as_deref()).map_err(invalid)?;
    let diagnostics = diagnose_machine(&home);
    serde_json::to_value(&diagnostics).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use otohane_foundation::config::MACHINE_CONFIG_FILE;
    use otohane_perception::setup_machine::DOCTOR_SCHEMA_VERSION;
    #[cfg(unix)]
    use otohane_perception::setup_machine::{setup_machine_with_sources, RuntimeSourceOverrides};
    #[cfg(unix)]
    use serde_json::json;

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn doctor_reports_missing_components_for_empty_home_and_rejects_relative_home() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir
            .path()
            .canonicalize()
            .expect("canonicalize")
            .join("home");
        let home_str = home.to_string_lossy().into_owned();

        let report =
            run(&words(&["--json", "--machine-home", &home_str])).expect("doctor empty home");
        assert_eq!(report["schema"], DOCTOR_SCHEMA_VERSION);
        assert_eq!(report["home"], home_str);
        assert_eq!(report["capabilities"]["align"]["ready"], false);
        assert!(report["capabilities"]["edit"]["checks"].is_array());
        assert!(report["capabilities"]["render"]["checks"].is_array());

        let checks = report["checks"].as_array().expect("checks array");
        for required_name in [
            "machine_home",
            "secrets",
            "config_toml",
            "onnx_runtime",
            "ffmpeg",
            "ffprobe",
            "soundcraft",
            "asr",
            "default_se_library",
        ] {
            assert!(
                checks.iter().any(|c| c["name"] == required_name),
                "missing check {required_name} in {checks:?}"
            );
        }

        let reordered =
            run(&words(&["--machine-home", &home_str, "--json"])).expect("reordered flags");
        assert_eq!(reordered["schema"], report["schema"]);
        assert_eq!(reordered["home"], report["home"]);

        assert!(run(&words(&["--machine-home", "relative/home"])).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn doctor_reports_all_capabilities_ready_for_configured_machine_home() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonicalize");
        let home = base.join("home");
        let temp = base.join("temp");
        let bin = base.join("bin");
        let onnx_dir = base.join("onnx");
        std::fs::create_dir_all(&bin).expect("mkdir bin");
        std::fs::create_dir_all(&onnx_dir).expect("mkdir onnx");
        std::fs::create_dir_all(home.join("secrets")).expect("mkdir secrets");
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700))
            .expect("chmod home");
        std::fs::set_permissions(home.join("secrets"), std::fs::Permissions::from_mode(0o700))
            .expect("chmod secrets");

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

        let key = home.join("secrets/openai.key");
        std::fs::write(&key, "sk-synthetic-doctor-test\n").expect("write key");
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o600)).expect("chmod key");

        std::fs::write(
            home.join(MACHINE_CONFIG_FILE),
            format!(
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
                key.display()
            ),
        )
        .expect("write config.toml");

        let model_path = onnx_dir.join("model.onnx");
        std::fs::write(&model_path, b"synthetic-model").expect("write model");
        let sha = otohane_perception::setup::digest(&model_path).expect("digest model");
        std::fs::write(
            onnx_dir.join("model-manifest.json"),
            json!({
                "revision": otohane_perception::setup::CTC_MODEL_REVISION,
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

        setup_machine_with_sources(
            false,
            true,
            Some(&home),
            Some(&temp),
            &RuntimeSourceOverrides {
                onnx_dir: Some(onnx_dir),
                ort_lib: Some(ort_lib),
            },
        )
        .expect("install runtime");

        let home_str = home.to_string_lossy().into_owned();
        let report = run(&words(&["--machine-home", &home_str, "--json"])).expect("doctor ready");
        assert_eq!(report["ok"], true, "{report}");
        assert_eq!(report["capabilities"]["align"]["ready"], true);
        assert_eq!(report["capabilities"]["edit"]["ready"], true);
        assert_eq!(report["capabilities"]["render"]["ready"], true);
    }
}
