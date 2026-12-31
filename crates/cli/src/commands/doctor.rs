use super::cli_args::flag_error;
use crate::util::args::ArgCursor;
use crate::util::invalid;
use otohane_perception::{doctor::diagnose_machine, setup::machine_home_candidate};
use serde_json::Value;
use std::{io, path::PathBuf};

pub(super) const HELP: &str = "doctor: 実行環境（ONNX・FFmpeg/ffprobe・SoundCraft・ASR・既定SE庫）を用途別（align / edit / render）に診断します。\n  otohane doctor [--machine-home DIR] [--json]";

fn parse_machine_home(args: &[String]) -> io::Result<Option<PathBuf>> {
    let mut cursor = ArgCursor::new(args);
    let mut machine_home: Option<PathBuf> = None;

    while let Some(word) = cursor.next() {
        match word {
            "--machine-home" => {
                let value = cursor.single(word, &machine_home).map_err(flag_error)?;
                machine_home = Some(PathBuf::from(value));
            }
            other => return Err(invalid(format!("未対応の引数 {other}"))),
        }
    }

    Ok(machine_home)
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let parsed = parse_machine_home(args)?;
    let home = machine_home_candidate(parsed.as_deref()).map_err(invalid)?;
    let diagnostics = diagnose_machine(&home);
    serde_json::to_value(&diagnostics).map_err(invalid)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parse_doctor_options() {
        let doc = parse_machine_home(&words(&["--machine-home=/abs/home"])).expect("doctor parse");
        assert_eq!(doc, Some(PathBuf::from("/abs/home")));
        assert!(parse_machine_home(&words(&["--unknown"])).is_err());
        assert!(parse_machine_home(&words(&["--machine-home"])).is_err());
    }

    use crate::util::args::words;

    #[test]
    fn doctor_rejects_relative_machine_home() {
        assert!(run(&words(&["--machine-home", "relative/home"])).is_err());
    }
}
