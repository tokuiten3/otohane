use super::cli_args::DoctorArgs;
use crate::util::invalid;
use otohane_perception::{doctor::diagnose_machine, setup::machine_home_candidate};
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

    fn words(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn doctor_rejects_relative_machine_home() {
        assert!(run(&words(&["--machine-home", "relative/home"])).is_err());
    }
}
