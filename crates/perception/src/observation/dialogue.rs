use super::align_ctc;
use crate::Result;
use otohane_plan::discovery::{CandidateInput, DiscoveryGroupInput};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{CtcEmissions, MarkerPulse, Observation};
use otohane_plan::snapshot::InputSnapshot;
use otohane_plan::time::Source;
use std::ops::Range;

mod alignment;
mod analysis;
mod boundaries;
mod discovery;
mod inside;
mod marker_recovery;
mod markers;
mod midline;
mod occurrences;
mod ranges;
mod recovered_reads;
mod restart;
mod words;

pub use alignment::ctc_labels_supported;
use alignment::{lexical_range, local_alignment};
pub use analysis::analyze_dialogue;
pub use marker_recovery::MarkerRecoveryEvidence;
pub use ranges::{DialogueBoundary, DialogueSourceRange};
pub use restart::RestartSplit;

pub struct DialogueOccurrence<'a> {
    pub dialogue_id: &'a str,
    pub segments: &'a [usize],
    pub labels: &'a [&'a str],
}

pub struct RestartWord<'a> {
    pub text: Range<usize>,
    pub pronunciation: &'a str,
    pub labels: &'a [&'a str],
}

pub struct RestartTarget<'a> {
    pub segment: usize,
    pub words: &'a [RestartWord<'a>],
}

#[derive(Clone, Copy)]
struct ReadingEvidence<'a> {
    input: &'a DialogueInput<'a>,
    transcript: &'a otohane_plan::observation::AsrTranscript,
    measured: &'a DisjointSpans<Source>,
    quiet: &'a DisjointSpans<Source>,
    project_config: &'a otohane_foundation::config::ProjectConfig,
}

#[derive(Clone, Copy)]
pub struct ScriptLine<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub labels: &'a [&'a str],
    pub kana_count: Option<usize>,
}

#[derive(Clone, Copy)]
pub struct DialogueInput<'a> {
    pub snapshot: &'a InputSnapshot,
    pub asr: &'a Observation,
    pub emissions: &'a Observation,
    pub envelope: &'a Observation,
    pub marker: Option<&'a Observation>,
    pub audible: &'a DisjointSpans<Source>,
    pub protected: &'a DisjointSpans<Source>,
    pub occurrences: &'a [DialogueOccurrence<'a>],
    pub restart_targets: &'a [RestartTarget<'a>],
    pub script: &'a [ScriptLine<'a>],
    pub pickup_segments: &'a [usize],
}

impl<'a> DialogueInput<'a> {
    pub(super) fn script_position(&self, id: &str) -> Option<usize> {
        self.script.iter().position(|line| line.id == id)
    }

    fn other_lines<'b>(&'b self, id: &'b str) -> impl Iterator<Item = &'a [&'a str]> + 'b {
        self.script
            .iter()
            .filter(move |line| line.id != id)
            .map(|line| line.labels)
    }

    pub(super) fn emission_data(&self) -> Option<(&'a Observation, &'a CtcEmissions)> {
        let emission = self.emissions;
        Some((emission, emission.ctc_emissions()?))
    }

    pub(super) fn has_local_script_bindings(&self) -> bool {
        !self.script.is_empty()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogueRead {
    pub dialogue_id: String,
    pub segments: Vec<usize>,
    pub coarse: SourceRange,
    pub lexical: Option<SourceRange>,
    pub retained: Option<SourceRange>,
    pub alignment_index: Option<usize>,
    pub marker_recovery: Option<MarkerRecoveryEvidence>,
    boundary_issues: Vec<TakeBoundaryIssue>,
    inside: InsideRead,
    resolution: SourceResolution,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SourceResolution {
    Coarse,
    ResolvedParts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum InsideRead {
    #[default]
    Whole,
    Edit {
        range: SourceRange,
        kind: InsideEditKind,
        lexical: Option<SourceRange>,
    },
    Neighbor {
        side: Side,
        range: SourceRange,
        lexical: Option<SourceRange>,
    },
}

impl InsideRead {
    fn ranges(self) -> impl Iterator<Item = SourceRange> {
        match self {
            Self::Whole => [None, None],
            Self::Edit { range, lexical, .. } | Self::Neighbor { range, lexical, .. } => {
                [lexical, Some(range)]
            }
        }
        .into_iter()
        .flatten()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Before,
    After,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InsideEditKind {
    Cue,
    Restart,
    ExtraSpeech,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TakeBoundaryReason {
    UnmeasuredAudio,
    MissingPronunciation,
    CrossesDialogueBoundary,
    NoAudibleRead,
    ProtectedAudio,
    MissingQuietBefore,
    MissingQuietAfter,
    OverlapsOtherSpeech,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakeBoundaryIssue {
    pub range: SourceRange,
    pub reason: TakeBoundaryReason,
}

impl DialogueRead {
    fn coarse(dialogue_id: String, segments: Vec<usize>, coarse: SourceRange) -> Self {
        Self {
            dialogue_id,
            segments,
            coarse,
            lexical: None,
            retained: None,
            alignment_index: None,
            marker_recovery: None,
            boundary_issues: Vec::new(),
            inside: InsideRead::default(),
            resolution: SourceResolution::Coarse,
        }
    }

    pub fn ctc_recovered(
        dialogue_id: String,
        segments: Vec<usize>,
        coarse: SourceRange,
        lexical: SourceRange,
        retained: SourceRange,
        alignment_index: Option<usize>,
        marker_recovery: MarkerRecoveryEvidence,
    ) -> Self {
        Self {
            lexical: Some(lexical),
            retained: Some(retained),
            alignment_index,
            marker_recovery: Some(marker_recovery),
            ..Self::coarse(dialogue_id, segments, coarse)
        }
    }

    pub fn boundary_issues(&self) -> &[TakeBoundaryIssue] {
        &self.boundary_issues
    }

    pub(super) fn held_range(&self) -> SourceRange {
        if let Some(retained) = self.retained {
            return retained;
        }
        self.boundary_issues
            .iter()
            .find(|issue| issue.reason != TakeBoundaryReason::OverlapsOtherSpeech)
            .map_or(self.coarse, |issue| issue.range)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MarkerRelation {
    CorroboratedRestart { restart_at: i64 },
    PossibleSlate,
    Uncorroborated,
    Unmeasured,
}

impl MarkerRelation {
    pub fn restart_at(self) -> Option<i64> {
        match self {
            Self::CorroboratedRestart { restart_at } => Some(restart_at),
            Self::PossibleSlate | Self::Uncorroborated | Self::Unmeasured => None,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct MarkerMatch {
    pub pulse: MarkerPulse,
    pub relation: MarkerRelation,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DialogueMarkers {
    Unavailable,
    Observed(Vec<MarkerMatch>),
}

#[derive(Debug)]
pub struct DialogueAnalysis {
    pub reads: Vec<DialogueRead>,
    pub source_ranges: Vec<DialogueSourceRange>,
    pub source_boundaries: Vec<DialogueBoundary>,
    pub alignments: Vec<Observation>,
    pub restarts: Vec<RestartSplit>,
    pub protected: DisjointSpans<Source>,
    pub markers: DialogueMarkers,
    pub candidates: Vec<CandidateInput>,
    pub candidate_groups: Vec<DiscoveryGroupInput>,
}

impl DialogueAnalysis {
    fn new(protected: DisjointSpans<Source>) -> Self {
        Self {
            reads: Vec::new(),
            source_ranges: Vec::new(),
            source_boundaries: Vec::new(),
            alignments: Vec::new(),
            restarts: Vec::new(),
            protected,
            markers: DialogueMarkers::Unavailable,
            candidates: Vec::new(),
            candidate_groups: Vec::new(),
        }
    }

    pub(super) fn push_span(&mut self, id: String, range: SourceRange) {
        self.candidates.push(candidate(&id, range));
        self.candidate_groups.push(DiscoveryGroupInput {
            id: format!("group-{id}"),
            kind: otohane_plan::discovery::DiscoveryGroupKindInput::Span {
                candidate_id: id,
                take_candidate_id: None,
            },
        });
    }
}

fn candidate(id: &str, range: SourceRange) -> CandidateInput {
    CandidateInput {
        id: id.to_owned(),
        start: range.start().value(),
        end: range.end().value(),
    }
}

fn padded(lexical: SourceRange) -> (i64, i64) {
    let rate = i64::from(lexical.clock().rate().hz());
    (
        lexical.start().value().saturating_sub((rate + 5) / 10),
        lexical.end().value().saturating_add((rate + 2) / 5),
    )
}

struct MidlinePiece {
    dialogue_id: String,
    prefix: SourceRange,
    original_suffix: Option<SourceRange>,
    reread: SourceRange,
}

fn is_tail_pickup(segments: &[usize], pickup_segments: &[usize]) -> bool {
    matches!(segments, [segment] if pickup_segments.contains(segment))
}

fn point_span(spans: &DisjointSpans<Source>, point: i64) -> Option<SourceRange> {
    spans
        .spans()
        .get(spans.spans().partition_point(|r| r.end().value() <= point))
        .copied()
        .filter(|r| r.start().value() <= point)
}

fn extend_sound(range: SourceRange, audible: &DisjointSpans<Source>) -> Result<SourceRange> {
    let runs = audible.spans();
    let start = runs.partition_point(|r| r.end().value() < range.start().value());
    let end = runs.partition_point(|r| r.start().value() <= range.end().value());
    match runs.get(start..end).filter(|runs| !runs.is_empty()) {
        Some(runs) => cover(
            cover(range, runs[0])?,
            *runs.last().expect("nonempty audible runs"),
        ),
        None => Ok(range),
    }
}

fn cover(a: SourceRange, b: SourceRange) -> Result<SourceRange> {
    SourceRange::from_values(
        a.clock(),
        a.start().value().min(b.start().value()),
        a.end().value().max(b.end().value()),
    )
    .map_err(Into::into)
}

pub(super) fn envelope_coverage(envelope: &Observation) -> Result<DisjointSpans<Source>> {
    let extent = envelope.subject().range;
    let Some(value) = envelope.envelope() else {
        return Ok(DisjointSpans::empty(extent.clock()));
    };
    Ok(DisjointSpans::covering(
        extent.clock(),
        value.windows.iter().map(|w| w.range).collect(),
    )?)
}

#[cfg(test)]
mod tests;
