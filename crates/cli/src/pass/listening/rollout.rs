use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, BufRead, BufReader},
    path::Path,
};

use serde::Serialize;
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::util::invalid;

mod antigravity;
mod astra;
pub(super) use antigravity::Window;

pub(super) fn answer_json(answer: &str) -> &str {
    let body = answer.trim();
    body.strip_prefix("```json")
        .or_else(|| body.strip_prefix("```"))
        .and_then(|body| body.strip_suffix("```"))
        .unwrap_or(body)
        .trim()
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub(super) struct Rejection {
    pub reason: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_id: Option<String>,
    pub detail: String,
}

impl Rejection {
    pub(super) fn new(
        reason: &'static str,
        media_id: Option<&str>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            reason,
            media_id: media_id.map(str::to_owned),
            detail: detail.into(),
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
pub(super) struct RolloutLog {
    pub sha256: String,
    pub session_id: Option<String>,
    pub models: BTreeSet<String>,
    pub compactions: usize,
    pub rate_limited_calls: usize,
    pub failed_calls: usize,
    pub undelivered_views: usize,

    pub final_answer: Option<String>,
}

pub(super) enum RolloutAudio {
    Delivered {
        sources: BTreeMap<String, SourceMedia>,
        heard: Vec<HeardAudio>,
        rejections: Vec<Rejection>,
    },
    Hashed {
        first_event: String,
        windows: Vec<Window>,
    },
}

pub(super) struct Rollout {
    pub log: RolloutLog,
    pub audio: RolloutAudio,
}

enum Parser {
    Astra(astra::Parser),
    Antigravity(antigravity::Parser),
}

pub(super) fn read_rollout(path: &Path) -> io::Result<Rollout> {
    let mut reader = BufReader::with_capacity(1 << 20, fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut parser = None;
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
        let tagged = entry.get("step_index").is_some() || entry.get("source").is_some();
        let parser = parser.get_or_insert_with(|| {
            if tagged {
                Parser::Antigravity(antigravity::Parser::new(format!(
                    "{:x}",
                    Sha256::digest(&line)
                )))
            } else {
                Parser::Astra(astra::Parser::default())
            }
        });
        match parser {
            Parser::Astra(_) if tagged => return Err(invalid("mixed log formats")),
            Parser::Astra(parser) => parser.entry(&entry),
            Parser::Antigravity(parser) => parser.entry(&entry)?,
        }
    }
    let hash = format!("{:x}", hasher.finalize());
    match parser {
        Some(Parser::Antigravity(parser)) => parser.finish(hash),
        Some(Parser::Astra(parser)) => Ok(parser.finish(hash)),
        None => Ok(astra::Parser::default().finish(hash)),
    }
}
