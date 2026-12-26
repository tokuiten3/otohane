use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const SCRIPT_SCHEMA_VERSION: &str = "otohane.script.v1";
pub const SCRIPT_INSPECT_SCHEMA_VERSION: &str = "otohane.script-inspect.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptMode {
    U2,
    U2m,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectCastMember {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectRawLine {
    pub line_no: usize,
    pub kind: String,
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectBinaural {
    pub angle: u16,
    pub distance_m: f64,
    pub voice: String,
    pub overlap_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectRubySpan {
    pub base_start: usize,
    pub base_end: usize,
    pub reading: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectCue {
    pub codepoint_offset: usize,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectSeEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    pub label: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectUtterance {
    pub id: String,
    pub display_no: usize,
    pub speaker: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binaural: Option<InspectBinaural>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_hint_sec: Option<u64>,
    #[serde(default)]
    pub ruby_spans: Vec<InspectRubySpan>,
    #[serde(default)]
    pub cues: BTreeMap<String, InspectCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default)]
    pub se_events: Vec<InspectSeEvent>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ScriptInspectDocument {
    pub schema: String,
    pub mode: ScriptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub cast: BTreeMap<String, InspectCastMember>,
    pub raw_lines: Vec<InspectRawLine>,
    pub timeline: Vec<serde_json::Value>,
}
