use super::{answer_json, Rollout, RolloutAudio, RolloutLog};
use crate::util::invalid;
use serde_json::Value;
use std::{collections::VecDeque, io};

#[cfg(test)]
mod tests;
use uuid::Uuid;

#[derive(Debug)]
pub(in crate::pass::listening) struct Window {
    pub prefix: String,
    pub start: u64,
    pub end: u64,
    pub total: u64,
}

impl Window {
    fn parse(uri: &str, body: &str, args: &Value) -> io::Result<Self> {
        let prefix = uri
            .rsplit('/')
            .next()
            .and_then(|s| s.strip_prefix("media_"))
            .and_then(|s| s.strip_suffix(".wav"))
            .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| invalid("invalid_media_hash"))?
            .to_ascii_lowercase();
        let mut labels = body.lines().filter_map(|s| {
            s.strip_prefix("Showing ")
                .filter(|s| s.starts_with(|c: char| c.is_ascii_digit()))
        });
        let label = labels.next().ok_or_else(|| invalid("missing_window"))?;
        if labels.next().is_some() {
            return Err(invalid("ambiguous_window"));
        }
        let label = label.strip_suffix(" (default window)").unwrap_or(label);
        let (range, total) = label
            .split_once(" ms of ")
            .ok_or_else(|| invalid("unsupported_client_version: TOTAL required"))?;
        let number = |s: &str| s.parse::<u64>().map_err(|_| invalid("invalid_window"));
        let total = number(
            total
                .strip_suffix(" ms.")
                .or_else(|| total.strip_suffix(" ms (default window)."))
                .ok_or_else(|| invalid("invalid_total"))?,
        )?;
        let (start, end) = range
            .split_once('–')
            .ok_or_else(|| invalid("invalid_window"))?;
        let (start, end) = (number(start)?, number(end)?);
        if !args.is_null() && !args.is_object() {
            return Err(invalid("invalid_audio_options"));
        }
        let requested = |key: &str, default| {
            args.get(key).map_or(Ok(default), |v| {
                v.as_u64().ok_or_else(|| invalid("invalid_audio_options"))
            })
        };
        if start >= end
            || start != requested("StartTime", 0)?
            || end != requested("EndTime", total)?.min(total)
        {
            return Err(invalid("window_mismatch"));
        }
        Ok(Self {
            prefix,
            start,
            end,
            total,
        })
    }
    fn seconds(&self) -> f64 {
        (self.end - self.start) as f64 / 1000.
    }
}

struct Tokens {
    context: i128,
    output: i128,
}
impl Tokens {
    fn read(event: &Value) -> Option<Self> {
        let count = |k: &str| event[k].as_u64().map(i128::from);
        Some(Self {
            context: count("input_tokens")? + count("cache_read_tokens")?,
            output: count("output_tokens")?,
        })
    }
}

#[derive(Default)]
pub(super) struct Parser {
    log: RolloutLog,
    first_event: String,
    windows: Vec<Window>,
    step: u64,
    sender: Option<String>,
    calls: VecDeque<Value>,
    tokens: Option<Tokens>,
    previous_seconds: f64,
    pending: Vec<Window>,
    audio_requests: usize,
    terminal: Option<String>,
}

impl Parser {
    pub(super) fn new(first: String) -> Self {
        Self {
            first_event: first,
            ..Default::default()
        }
    }
    fn answer(&mut self, body: &str) -> io::Result<()> {
        if !serde_json::from_str::<Value>(answer_json(body))
            .is_ok_and(|v| v.get("pack_sha256").is_some())
        {
            return Ok(());
        }
        if self
            .log
            .final_answer
            .as_deref()
            .is_some_and(|old| old != body)
        {
            return Err(invalid("conflicting_answers"));
        }
        self.log.final_answer = Some(body.into());
        Ok(())
    }
    fn settle(&mut self, next: Option<Tokens>) -> io::Result<()> {
        if !self.calls.is_empty() {
            return Err(invalid("batch_count_mismatch: missing result"));
        }
        let seconds = self.pending.iter().map(Window::seconds).sum::<f64>();
        let delivered = self.audio_requests == 1
            && seconds >= 1.
            && self
                .tokens
                .as_ref()
                .zip(next.as_ref())
                .is_some_and(|(old, new)| {
                    let delta = (new.context - old.context - old.output) as f64;
                    delta + 32. * self.previous_seconds >= 30. * seconds
                });
        if delivered && self.log.final_answer.is_none() {
            self.windows.append(&mut self.pending);
        } else {
            self.log.undelivered_views += self.pending.len();
            self.pending.clear();
        }
        self.previous_seconds = if delivered { seconds } else { 0. };
        self.tokens = next;
        self.audio_requests = 0;
        Ok(())
    }
    fn result(&mut self, event: &Value, body: &str, done: bool) -> io::Result<()> {
        let call = self
            .calls
            .pop_front()
            .ok_or_else(|| invalid("batch_count_mismatch: extra result"))?;
        let args = &call["args"];
        let media = event["media"].as_array().map_or(&[][..], Vec::as_slice);
        let audio = media.iter().any(|m| {
            m["mime_type"]
                .as_str()
                .is_some_and(|s| s.starts_with("audio/"))
        });
        let audio_request = call["name"] == "read_file"
            && (audio
                || args.get("AudioOptions").is_some()
                || args["Path"]
                    .as_str()
                    .is_some_and(|p| p.to_ascii_lowercase().ends_with(".wav")));
        if audio_request {
            self.audio_requests += 1;
        }
        if !done {
            if audio_request {
                self.log.undelivered_views += 1;
            }
            self.log.failed_calls += 1;
            return Ok(());
        }
        if audio || audio_request {
            let [item] = media else {
                return Err(invalid("audio_count_mismatch"));
            };
            if call["name"] != "read_file" || item["mime_type"] != "audio/wav" {
                return Err(invalid("unbound_audio"));
            }
            let window = Window::parse(
                item["uri"].as_str().unwrap_or_default(),
                body,
                &args["AudioOptions"],
            )?;
            self.pending.push(window);
        } else if call["name"] == "send_message" {
            if let (Some(sender), Some(message)) = (&self.sender, args["Message"].as_str()) {
                if args["Recipient"].as_str() == Some(sender)
                    && body.lines().last()
                        == Some(format!("Message sent to \"{sender}\".").as_str())
                {
                    self.answer(message)?;
                }
            }
        }
        Ok(())
    }
    pub(super) fn entry(&mut self, event: &Value) -> io::Result<()> {
        let calls = event["tool_calls"]
            .as_array()
            .map_or(&[][..], Vec::as_slice);
        let compact_call = |call: &Value| {
            call["args"].is_string()
                || call.get("truncated_fields").is_some()
                || call["args"].as_object().is_some_and(|args| {
                    args.get("AudioOptions").is_some_and(Value::is_string)
                        || args
                            .get("Path")
                            .and_then(Value::as_str)
                            .is_some_and(|path| path.starts_with('"') && path.ends_with('"'))
                })
        };
        if event.get("truncated_fields").is_some()
            || event["args"].is_string()
            || calls.iter().any(compact_call)
        {
            return Err(invalid("compact_transcript: use transcript_full.jsonl"));
        }
        if event["step_index"].as_u64() != Some(self.step) {
            return Err(invalid(format!(
                "step_index: expected {}, got {}",
                self.step, event["step_index"]
            )));
        }
        self.step += 1;
        let done = event["status"] == "DONE";
        let body = event["content"].as_str().unwrap_or_default();
        self.terminal = None;
        for item in event["media"].as_array().into_iter().flatten() {
            let uri = item["uri"].as_str().unwrap_or_default();
            let (_, tail) = uri
                .split_once("/brain/")
                .ok_or_else(|| invalid("missing_session_id"))?;
            let (id, rest) = tail
                .split_once('/')
                .ok_or_else(|| invalid("missing_session_id"))?;
            let uuid = Uuid::parse_str(id)
                .map_err(|_| invalid("invalid_session_id"))?
                .to_string();
            if !uuid.eq_ignore_ascii_case(id)
                || rest.contains("brain/")
                || self.log.session_id.as_ref().is_some_and(|old| old != &uuid)
            {
                return Err(invalid("ambiguous_session_id"));
            }
            self.log.session_id = Some(uuid);
        }
        match (event["source"].as_str(), event["type"].as_str()) {
            (Some("SYSTEM"), Some("CHECKPOINT")) => self.log.compactions += 1,
            (Some("SYSTEM"), Some("SYSTEM_MESSAGE")) => {
                if self.step == 1 {
                    self.sender = body
                        .split_whitespace()
                        .find_map(|s| s.strip_prefix("sender="))
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
            }
            (Some("SYSTEM"), Some("ERROR_MESSAGE")) => self.log.failed_calls += 1,
            (Some("USER_EXPLICIT"), Some("USER_INPUT")) => {}
            (Some("MODEL"), Some("PLANNER_RESPONSE")) => {
                self.settle(if done { Tokens::read(event) } else { None })?;
                if !done {
                    self.log.failed_calls += 1;
                    return Ok(());
                }
                let model = event["model"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or_else(|| invalid("missing_model"))?;
                self.log.models.insert(model.into());
                if calls.is_empty() {
                    self.terminal = Some(body.into());
                }
                self.calls.extend(calls.iter().cloned());
            }
            (Some("MODEL"), Some("GENERIC")) => self.result(event, body, done)?,
            _ => return Err(invalid("unknown_transcript_event")),
        }
        Ok(())
    }
    pub(super) fn finish(mut self, hash: String) -> io::Result<Rollout> {
        self.settle(None)?;
        if self.log.session_id.is_none() {
            return Err(invalid("missing_session_id"));
        }
        if let Some(body) = self.terminal.take() {
            self.answer(&body)?;
        }
        self.log.sha256 = hash;
        Ok(Rollout {
            log: self.log,
            audio: RolloutAudio::Hashed {
                first_event: self.first_event,
                windows: self.windows,
            },
        })
    }
}
