use super::invalid;
use serde_json::Value;
use std::io;

pub const HELP: &str = "se: SE庫の生成・検証・台本解決・試聴を行います。\n  otohane se index <DIR> --out <FILE> [--json]\n  otohane se check <LIBRARY> [--json]\n  otohane se resolve <WORK> [--out <FILE>] [--json]\n  otohane se audition <WORK> --out <DIR> [--steps DB,...] [--build-report FILE] [--cache FILE] [--record-verdict JSON] [--json]";

pub fn run(_args: &[String]) -> io::Result<Value> {
    Err(invalid("se command is pending W2C implementation"))
}
