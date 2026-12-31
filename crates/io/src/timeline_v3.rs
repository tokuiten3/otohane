mod decode;
mod events;
mod lane;
mod place;
mod plan;
mod projection;
mod spacing;
pub use projection::{FadeSide, ProjectedCrossfade, Projection};
#[cfg(test)]
mod tests;

use crate::{invalid, script::cue_key, timeline::Span};
use otohane_plan::{edit_v4::VoiceLedger, se::Playback, snapshot::ContentHash};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io};

pub const SCHEMA: &str = "otohane.timeline.v3";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipRole {
    Lead,
    Peer,
    Overlay,
}

impl ClipRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lead => "lead",
            Self::Peer => "peer",
            Self::Overlay => "overlay",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Clip {
    pub segment: String,
    pub utterance_id: String,
    pub block_id: String,
    pub role: ClipRole,
    #[serde(default)]
    pub fade_in: i64,
    /// Confirmed ASR speech positions on the source clock.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub speech: Vec<Span>,
    /// Measured non-quiet source ranges inside the retained clip, when measured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acoustic: Option<Vec<Span>>,
    #[serde(default)]
    pub fade_out: i64,
    pub source: Span,
    pub program: Span,
}

impl Clip {
    fn protected_ranges(&self) -> impl Iterator<Item = &Span> {
        self.speech.iter().chain(self.acoustic.iter().flatten())
    }
    pub fn placement_ranges(&self) -> &[Span] {
        self.acoustic.as_deref().unwrap_or(&self.speech)
    }
    pub fn program_frame(&self, source: i64) -> i64 {
        self.program[0] + (source - self.source[0])
    }
    fn program_at(&self, source: i64) -> Option<i64> {
        (self.source[0] <= source && source < self.source[1]).then(|| self.program_frame(source))
    }
    fn source_frame(&self, program: i64) -> i64 {
        self.source[0] + (program - self.program[0])
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Crossfade {
    pub program: Span,
    pub left_read: Span,
    pub right_read: Span,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Lane {
    pub source: String,
    pub sha256: String,
    pub snapshot_sha256: String,
    #[serde(default)]
    pub analysis_id: String,
    pub frames: i64,
    pub sample_rate: u32,
    pub clock_id: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub quiet: Vec<Span>,
    pub clips: Vec<Clip>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub crossfades: BTreeMap<usize, Crossfade>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timeline {
    pub schema: String,
    pub program_clock: u32,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub projected_lines: BTreeMap<usize, String>,
    pub program_frames: i64,
    pub lanes: BTreeMap<String, Lane>,
    pub blocks: BTreeMap<String, Span>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub se_anchors: BTreeMap<String, i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pans: BTreeMap<String, f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub se: Vec<Effect>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spacing_blocks: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Effect {
    pub id: String,
    #[serde(rename = "asset_id", alias = "asset")]
    pub asset: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub playback: Option<Playback>,
    #[serde(default)]
    pub fade_in_frames: i64,
    #[serde(default)]
    pub fade_out_frames: i64,
    pub source: Span,
    pub program: Span,
    pub gain_db: f64,
    pub pan: f64,
}

pub type EdgeEvidence = [otohane_plan::interval::DisjointSpans<otohane_plan::time::Source>; 3];

pub struct LaneInput<'a> {
    pub quiet: Vec<Span>,
    pub edges: Option<EdgeEvidence>,
    pub ir: Option<otohane_plan::timeline::TimelineIr>,
    pub ledger: &'a VoiceLedger,
    pub snapshot: ContentHash,
    pub analysis_id: ContentHash,
    pub speech: BTreeMap<String, Vec<Span>>,
    pub cue_candidates: BTreeMap<String, Vec<i64>>,
}

impl LaneInput<'_> {
    fn cue_points(&self, utterance: &str, cue: &str) -> Option<&[i64]> {
        self.cue_candidates
            .get(&cue_key(utterance, cue))
            .map(Vec::as_slice)
    }
}

fn single_frame(mut frames: impl Iterator<Item = i64>) -> Option<i64> {
    let first = frames.next()?;
    frames.all(|frame| frame == first).then_some(first)
}

fn add(a: i64, b: i64) -> io::Result<i64> {
    a.checked_add(b).ok_or_else(|| invalid("timeline overflow"))
}

fn shifted([start, end]: Span, by: i64) -> io::Result<Span> {
    Ok([add(start, by)?, add(end, by)?])
}

fn frames(seconds: f64, rate: u32) -> io::Result<i64> {
    let n = seconds * f64::from(rate);
    if !n.is_finite() || n.abs() >= i64::MAX as f64 {
        return Err(invalid("timeline duration overflow"));
    }
    Ok(n.round_ties_even() as i64)
}
