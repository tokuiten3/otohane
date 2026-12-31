use super::{process::run_session, SoundcraftError};
use serde::Serialize;
use serde_json::{json, Value};
use std::path::Path;

fn ascii_string(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if c < ' ' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c if (c as u32) >= 127 => {
                let mut b = [0; 2];
                for u in c.encode_utf16(&mut b).iter() {
                    out.push_str(&format!("\\u{u:04x}"));
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}
const BOUNCE_MIX: &str = "file.bounce_mix";

#[derive(Clone, Copy, Serialize)]
pub(super) struct Bounce<'a> {
    format: &'static str,
    bit_depth: u8,
    dither: bool,
    normalize: bool,
    path: &'a str,
    start: i64,
    end: i64,
}

impl<'a> Bounce<'a> {
    pub(super) fn new(path: &'a str, start: i64, end: i64) -> Self {
        Self {
            format: "wav",
            bit_depth: 24,
            dither: false,
            normalize: false,
            path,
            start,
            end,
        }
    }

    pub(super) fn manifest_command(self, component: &str) -> Value {
        let filename = format!("{component}.wav");
        json!({
            "command": BOUNCE_MIX,
            "component": component,
            "parameters": Bounce { path: &filename, ..self },
        })
    }

    pub(super) fn run(self, binary: &Path, session_path: &Path) -> Result<String, SoundcraftError> {
        let Self {
            format,
            bit_depth,
            dither,
            normalize,
            path,
            start,
            end,
        } = self;
        let command = format!("{BOUNCE_MIX}={{\"format\": \"{format}\", \"bit_depth\": {bit_depth}, \"dither\": {dither}, \"normalize\": {normalize}, \"path\": {}, \"start\": {start}, \"end\": {end}}}", ascii_string(path));
        run_session(binary, session_path, ["--cmd".into(), command])
    }
}
