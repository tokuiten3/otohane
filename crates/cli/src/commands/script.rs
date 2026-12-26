use super::invalid;
use serde_json::Value;
use std::io;

pub const HELP: &str = "script: 台本ファイルを解析し、話者・定位・発話・SE構造を JSON で出力します。\n  otohane script inspect <FILE> [--work WORK | --cast JSON] [--json]";

pub fn run(_args: &[String]) -> io::Result<Value> {
    Err(invalid("script command is pending W2C implementation"))
}
