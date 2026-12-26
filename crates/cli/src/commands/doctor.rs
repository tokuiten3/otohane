use super::invalid;
use serde_json::Value;
use std::io;

pub const HELP: &str = "doctor: 実行環境（ONNX・FFmpeg・SoundCraft・ASR・SE庫）を診断します。\n  otohane doctor [--machine-home DIR] [--json]";

pub fn run(_args: &[String]) -> io::Result<Value> {
    Err(invalid("doctor command is pending W2C implementation"))
}
