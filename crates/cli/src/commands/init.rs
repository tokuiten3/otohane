use super::invalid;
use serde_json::Value;
use std::io;

pub const HELP: &str = "init: 作品ディレクトリに最小構成の otohane.yaml を生成します。\n  otohane init [DIR] [--work-id ID] [--preset default|narration|dialogue|asmr] [--example] [--json]";

pub fn run(_args: &[String]) -> io::Result<Value> {
    Err(invalid("init command is pending W2C implementation"))
}
