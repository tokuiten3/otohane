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
    pub first_event: Option<String>,
    pub windows: Vec<antigravity::Window>,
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

pub(super) fn read_rollout(path: &Path) -> io::Result<Rollout> {
    let mut reader = BufReader::with_capacity(1 << 20, fs::File::open(path)?);
    let mut hasher = Sha256::new();
    let mut parser = astra::Parser::default();
    let mut transcript = None;
    let mut started = false;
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
        if entry.get("step_index").is_some() || entry.get("source").is_some() {
            if !started {
                transcript = Some(antigravity::Parser::new(format!(
                    "{:x}",
                    Sha256::digest(&line)
                )));
            }
            if transcript.is_none() {
                return Err(invalid("mixed log formats"));
            }
        }
        started = true;
        if let Some(client) = &mut transcript {
            client.entry(&entry)?;
        } else {
            parser.entry(&entry);
        }
    }
    let hash = format!("{:x}", hasher.finalize());
    match transcript {
        Some(client) => client.finish(hash),
        None => Ok(parser.finish(hash)),
    }
}
