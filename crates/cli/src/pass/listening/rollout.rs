use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs,
    io::{self, BufRead, BufReader},
    path::Path,
};

use base64::{engine::general_purpose::STANDARD, Engine};
use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::invalid;

const TIME_TOLERANCE_SEC: f64 = 1e-3;

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Rejection {
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl Rejection {
    pub(super) fn new(reason: &str, media_id: Option<&str>, detail: impl Into<String>) -> Self {
        Self {
            reason: reason.into(),
            media_id: media_id.map(str::to_owned),
            detail: Some(detail.into()),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct SourceMedia {
    pub path: Option<String>,
    pub duration_seconds: f64,
}

#[derive(Debug)]
pub(super) struct HeardAudio {
    pub source_ref: String,
    pub start_seconds: f64,
    pub end_seconds: f64,
    pub wav: Vec<u8>,
}

#[derive(Debug, Default)]
pub(super) struct Rollout {
    pub sha256: String,
    pub session_id: Option<String>,
    pub models: BTreeSet<String>,
    pub compactions: usize,
    pub rate_limited_calls: usize,
    pub failed_calls: usize,
    pub undelivered_views: usize,
    pub sources: BTreeMap<String, SourceMedia>,
    pub heard: Vec<HeardAudio>,
    pub rejections: Vec<Rejection>,
    pub final_answer: Option<String>,
}

#[derive(Debug, PartialEq)]
enum Excerpt {
    Complete(String),
    Truncated {
        prefix: String,
        omitted: usize,
        suffix: String,
    },
}

impl Excerpt {
    fn parse(data: &str) -> Option<Self> {
        let Some((prefix, rest)) = data.split_once('…') else {
            return (!data.is_empty()).then(|| Self::Complete(data.into()));
        };
        let (count, suffix) = rest.split_once(" chars truncated…")?;
        let omitted = count.parse().ok()?;
        (!prefix.is_empty() && !suffix.is_empty() && !suffix.contains('…')).then(|| {
            Self::Truncated {
                prefix: prefix.into(),
                omitted,
                suffix: suffix.into(),
            }
        })
    }

    fn matches(&self, delivered: &str) -> bool {
        match self {
            Self::Complete(data) => data == delivered,
            Self::Truncated {
                prefix,
                omitted,
                suffix,
            } => {
                prefix.len() + omitted + suffix.len() == delivered.len()
                    && delivered.starts_with(prefix)
                    && delivered.ends_with(suffix)
            }
        }
    }
}

struct PendingAudio {
    source_ref: String,
    start_seconds: f64,
    end_seconds: f64,
    excerpt: Excerpt,
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn compacted(entry: &Value) -> bool {
    [
        entry.get("type"),
        entry.pointer("/payload/type"),
        entry.pointer("/payload/item/type"),
        entry.pointer("/item/type"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .any(|kind| kind.to_ascii_lowercase().contains("compact"))
}

fn tool_content(result: &Value) -> Option<Vec<Value>> {
    let content = result.get("content")?.as_array()?;
    if let [only] = content.as_slice() {
        if let Some(body) = text(only, "text").filter(|body| body.starts_with("{\"content\":")) {
            let nested: Value = serde_json::from_str(body).ok()?;
            return nested.get("content")?.as_array().cloned();
        }
    }
    Some(content.clone())
}

fn metadata(result: &Value) -> Option<Value> {
    if let Some(value) = result.get("structuredContent").filter(|v| v.is_object()) {
        if value.get("source_ref").is_some() {
            return Some(value.clone());
        }
    }
    tool_content(result)?.iter().find_map(|part| {
        serde_json::from_str::<Value>(text(part, "text")?)
            .ok()
            .filter(|value| value.get("source_ref").is_some())
    })
}

fn audio_label(value: &Value) -> Option<(f64, f64)> {
    let body = text(value, "text")?
        .strip_prefix("Audio [")?
        .strip_suffix("s]")?;
    let (start, end) = body.split_once("s, ")?;
    let (start, end) = (start.parse::<f64>().ok()?, end.parse::<f64>().ok()?);
    (start.is_finite() && end.is_finite() && start >= 0.0 && end > start).then_some((start, end))
}

fn pending_audio(item: &Value) -> Result<Vec<PendingAudio>, String> {
    let args = item.get("arguments").ok_or("missing arguments")?;
    let source_ref = text(args, "source_ref").ok_or("missing source_ref")?;
    let start = args.get("start").and_then(Value::as_f64).unwrap_or(0.0);
    let end = args
        .get("end")
        .and_then(Value::as_f64)
        .unwrap_or(f64::INFINITY);
    let content = item
        .get("result")
        .and_then(tool_content)
        .ok_or("tool result is not parseable")?;
    let mut out = Vec::new();
    for (index, part) in content.iter().enumerate() {
        if text(part, "type") != Some("audio") {
            continue;
        }
        let (from, to) = index
            .checked_sub(1)
            .and_then(|previous| audio_label(&content[previous]))
            .ok_or("audio has no time window")?;
        if from < start - TIME_TOLERANCE_SEC || to > end + TIME_TOLERANCE_SEC {
            return Err(format!(
                "returned window [{from}, {to}] is outside the request"
            ));
        }
        let excerpt = text(part, "data")
            .and_then(Excerpt::parse)
            .ok_or("audio excerpt is malformed")?;
        out.push(PendingAudio {
            source_ref: source_ref.into(),
            start_seconds: from,
            end_seconds: to,
            excerpt,
        });
    }
    Ok(out)
}

fn rate_limited(item: &Value) -> bool {
    item.pointer("/result/structuredContent/error/code")
        .and_then(Value::as_str)
        == Some("rate_limited")
}

#[derive(Default)]
struct Parser {
    log: Rollout,
    open_calls: BTreeSet<String>,
    pending: VecDeque<PendingAudio>,
    seen_items: BTreeSet<String>,
    heard_at_answer: usize,
}

impl Parser {
    fn mcp_call(&mut self, item: &Value) {
        if let Some(id) = text(item, "id") {
            if !self.seen_items.insert(id.into()) {
                return;
            }
        }
        let tool = text(item, "tool").unwrap_or_default();
        let is_view = tool == "video_view" || tool.ends_with(".video_view");
        let is_metadata = tool == "get_metadata" || tool.ends_with(".get_metadata");
        if !is_view && !is_metadata {
            return;
        }
        let succeeded = text(item, "status") == Some("completed")
            && item.get("error").is_none_or(Value::is_null)
            && item.pointer("/result/isError").and_then(Value::as_bool) != Some(true);
        if !succeeded {
            if rate_limited(item) {
                self.log.rate_limited_calls += 1;
            } else {
                self.log.failed_calls += 1;
            }
            return;
        }
        if is_metadata {
            let Some(info) = item.get("result").and_then(metadata) else {
                return;
            };
            let duration = info
                .get("duration_seconds")
                .and_then(Value::as_f64)
                .filter(|v| v.is_finite() && *v > 0.0);
            if let (Some(true), Some(source_ref), Some(duration_seconds)) = (
                info.get("has_audio").and_then(Value::as_bool),
                text(&info, "source_ref"),
                duration,
            ) {
                self.log.sources.insert(
                    source_ref.into(),
                    SourceMedia {
                        path: item
                            .pointer("/arguments/path")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        duration_seconds,
                    },
                );
            }
            return;
        }
        match pending_audio(item) {
            Ok(audio) if self.open_calls.is_empty() && !audio.is_empty() => {
                self.reject(
                    "unbound_view",
                    "view completed outside a recorded tool call",
                );
            }
            Ok(audio) => self.pending.extend(audio),
            Err(detail) => self.reject("unverifiable_view", &detail),
        }
    }

    fn reject(&mut self, reason: &str, detail: &str) {
        self.log
            .rejections
            .push(Rejection::new(reason, None, detail));
    }

    fn call_output(&mut self, payload: &Value) {
        let known = text(payload, "call_id").is_some_and(|id| self.open_calls.remove(id));
        let empty = Vec::new();
        let parts = payload
            .get("output")
            .and_then(Value::as_array)
            .unwrap_or(&empty);
        let delivered: Vec<&str> = parts
            .iter()
            .filter(|part| text(part, "type") == Some("input_audio"))
            .map(|part| text(part, "audio_url").unwrap_or_default())
            .collect();
        let running = parts
            .first()
            .and_then(|part| text(part, "text"))
            .is_some_and(|line| line.starts_with("Script running"));
        if delivered.is_empty() {
            if !running {
                self.log.undelivered_views += self.pending.len();
                self.pending.clear();
            }
            return;
        }
        if !known
            || delivered.len() > self.pending.len()
            || (!running && delivered.len() != self.pending.len())
        {
            let detail = format!(
                "{} delivered audio parts for {} completed views",
                delivered.len(),
                self.pending.len()
            );
            self.pending.clear();
            self.reject("audio_count_mismatch", &detail);
            return;
        }
        for url in delivered {
            let Some(data) = url.strip_prefix("data:audio/wav;base64,") else {
                self.reject("unsupported_audio", "delivered audio is not a base64 WAV");
                continue;
            };
            let Some(pos) = self
                .pending
                .iter()
                .position(|view| view.excerpt.matches(data))
            else {
                self.reject(
                    "audio_binding_mismatch",
                    "delivered audio matched no completed view",
                );
                continue;
            };
            let view = self.pending.remove(pos).expect("matched pending view");
            let window = format!("[{}, {}]", view.start_seconds, view.end_seconds);
            match STANDARD.decode(data) {
                Ok(wav) => self.log.heard.push(HeardAudio {
                    source_ref: view.source_ref,
                    start_seconds: view.start_seconds,
                    end_seconds: view.end_seconds,
                    wav,
                }),
                Err(_) => self.reject("invalid_base64", &window),
            }
        }
        if !running && !self.pending.is_empty() {
            self.pending.clear();
        }
    }

    fn answer(&mut self, body: String) {
        self.log.final_answer = Some(body);
        self.heard_at_answer = self.log.heard.len();
    }

    fn entry(&mut self, entry: &Value) {
        if compacted(entry) {
            self.log.compactions += 1;
            return;
        }
        let Some(payload) = entry.get("payload") else {
            return;
        };
        match (text(entry, "type"), text(payload, "type")) {
            (Some("session_meta"), _) => {
                self.log.session_id = text(payload, "id").map(str::to_owned);
            }
            (Some("turn_context"), _) => {
                self.log
                    .models
                    .extend(text(payload, "model").map(str::to_owned));
            }
            (Some("response_item"), Some("custom_tool_call" | "function_call")) => {
                self.open_calls
                    .extend(text(payload, "call_id").map(str::to_owned));
            }
            (Some("response_item"), Some("custom_tool_call_output" | "function_call_output")) => {
                self.call_output(payload);
            }
            (Some("event_msg"), Some("item_completed")) => {
                let Some(item) = payload.get("item") else {
                    return;
                };
                match text(item, "type") {
                    Some("McpToolCall") => self.mcp_call(item),
                    Some("AgentMessage") if text(item, "phase") == Some("final_answer") => {
                        let body: String = item
                            .get("content")
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|part| text(part, "text"))
                            .collect();
                        self.answer(body);
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    fn finish(mut self, sha256: String) -> Rollout {
        self.log.undelivered_views += self.pending.len();
        self.log.sha256 = sha256;
        if self.log.final_answer.is_some() {
            self.log.heard.truncate(self.heard_at_answer);
        }
        self.log
    }
}

pub(super) fn read_rollout(path: &Path) -> io::Result<Rollout> {
    let mut reader = BufReader::with_capacity(1 << 20, fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut parser = Parser::default();
    let mut line = Vec::new();
    let mut number = 0usize;
    loop {
        line.clear();
        if reader.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        number += 1;
        hasher.update(&line);
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let entry: Value = serde_json::from_slice(&line).map_err(|error| {
            invalid(format!(
                "malformed JSONL at {}:{number}: {error}",
                path.display()
            ))
        })?;
        parser.entry(&entry);
    }
    Ok(parser.finish(format!("{:x}", hasher.finalize())))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn view_event(id: &str, start: f64, end: f64, data: &str) -> Value {
        json!({
            "type": "event_msg",
            "payload": {
                "type": "item_completed",
                "item": {
                    "id": id,
                    "type": "McpToolCall",
                    "tool": "video_view",
                    "status": "completed",
                    "arguments": {
                        "source_ref": "sediment://reel-001",
                        "start": start,
                        "end": end,
                        "modalities": ["audio"]
                    },
                    "result": {
                        "content": [
                            {"type": "text", "text": format!("Audio [{start}s, {end}s]")},
                            {"type": "audio", "data": data}
                        ]
                    }
                }
            }
        })
    }

    #[test]
    fn binds_parallel_views_delivered_in_request_order() {
        let wav_a = STANDARD.encode(b"RIFF_CHUNK_ALPHA_0_10");
        let wav_b = STANDARD.encode(b"RIFF_CHUNK_BETA_10_20");
        let mut parser = Parser::default();
        parser.entry(&json!({
            "type": "response_item",
            "payload": {"type": "custom_tool_call", "call_id": "call_1"}
        }));
        parser.entry(&view_event("exec-2", 10.0, 20.0, &wav_b));
        parser.entry(&view_event("exec-1", 0.0, 10.0, &wav_a));
        parser.entry(&json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "call_1",
                "output": [
                    {"type": "input_text", "text": "Script completed\n"},
                    {"type": "input_audio", "audio_url": format!("data:audio/wav;base64,{wav_a}")},
                    {"type": "input_audio", "audio_url": format!("data:audio/wav;base64,{wav_b}")}
                ]
            }
        }));
        let log = parser.finish("0".repeat(64));
        assert!(log.rejections.is_empty(), "{:?}", log.rejections);
        assert_eq!(log.undelivered_views, 0);
        assert_eq!(log.heard.len(), 2);
        assert_eq!(log.heard[0].start_seconds, 0.0);
        assert_eq!(log.heard[0].wav, b"RIFF_CHUNK_ALPHA_0_10");
        assert_eq!(log.heard[1].start_seconds, 10.0);
        assert_eq!(log.heard[1].wav, b"RIFF_CHUNK_BETA_10_20");
    }

    #[test]
    fn rejects_forged_audio_in_parallel_batch() {
        let wav_a = STANDARD.encode(b"RIFF_CHUNK_ALPHA_0_10");
        let wav_forged = STANDARD.encode(b"RIFF_FORGED_PAYLOAD");
        let mut parser = Parser::default();
        parser.entry(&json!({
            "type": "response_item",
            "payload": {"type": "custom_tool_call", "call_id": "call_1"}
        }));
        parser.entry(&view_event("exec-1", 0.0, 10.0, &wav_a));
        parser.entry(&json!({
            "type": "response_item",
            "payload": {
                "type": "custom_tool_call_output",
                "call_id": "call_1",
                "output": [
                    {"type": "input_text", "text": "Script completed\n"},
                    {"type": "input_audio", "audio_url": format!("data:audio/wav;base64,{wav_forged}")}
                ]
            }
        }));
        let log = parser.finish("0".repeat(64));
        assert_eq!(log.heard.len(), 0);
        assert_eq!(log.rejections.len(), 1);
        assert_eq!(log.rejections[0].reason, "audio_binding_mismatch");
        assert_eq!(log.undelivered_views, 0);
    }
}
