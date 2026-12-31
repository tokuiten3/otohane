use super::cli_args::DoctorArgs;
use crate::util::invalid;
use otohane_perception::{setup::machine_home_candidate, setup_machine::diagnose_machine};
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
    use otohane_perception::setup_machine::DOCTOR_SCHEMA_VERSION;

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

        let report = run(&words(&["--machine-home", &home_str])).expect("doctor empty home");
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

        let reordered = run(&words(&["--machine-home", &home_str])).expect("reordered flags");
        assert_eq!(reordered["schema"], report["schema"]);
        assert_eq!(reordered["home"], report["home"]);

        assert!(run(&words(&["--machine-home", "relative/home"])).is_err());
    }
}
