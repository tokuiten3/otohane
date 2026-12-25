use super::{align_ctc, plan_error};
use crate::Result;
use otohane_plan::decisions::{CandidateInput, DiscoveryGroupInput};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{
    CtcEmissions, MarkerPulse, Observation, ObservationState, ObservationValue,
};
use otohane_plan::restart::RestartSplit;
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
mod words;

pub(super) use alignment::ctc_labels_supported;
use alignment::{lexical_range, local_alignment};
pub use analysis::analyze_dialogue;
pub use marker_recovery::{MarkerRecoveryEvidence, MarkerRecoveryKind};
pub use ranges::{DialogueBoundary, DialogueSourceRange};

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
pub struct DialogueInput<'a> {
    pub snapshot: &'a InputSnapshot,
    pub asr: &'a Observation,
    pub emissions: Option<&'a Observation>,
    pub envelope: &'a Observation,
    pub marker: Option<&'a Observation>,
    pub audible: &'a DisjointSpans<Source>,
    pub protected: &'a DisjointSpans<Source>,
    pub occurrences: &'a [DialogueOccurrence<'a>],
    pub restart_targets: &'a [RestartTarget<'a>],
    pub script: &'a [&'a str],
    pub script_readings: &'a [(&'a str, &'a [&'a str])],
    /// Kana counts in `script_readings` order, used to bound CTC reading speed.
    pub script_kana_counts: &'a [Option<usize>],
    pub pickup_segments: &'a [usize],
}

impl<'a> DialogueInput<'a> {
    fn emission_data(&self) -> Option<(&'a Observation, &'a CtcEmissions)> {
        let emission = self.emissions?;
        match emission.state() {
            ObservationState::Observed(ObservationValue::CtcEmissions(data)) => {
                Some((emission, data))
            }
            _ => None,
        }
    }

    pub(super) fn has_local_script_bindings(&self) -> bool {
        !self.script.is_empty() && self.emissions.is_some()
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

#[derive(Clone, Debug, Default, PartialEq, Eq)]
struct InsideRead {
    lexical: Option<SourceRange>,
    neighbor_before: Option<SourceRange>,
    neighbor_after: Option<SourceRange>,
    edits: Vec<InsideEdit>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InsideEdit {
    range: SourceRange,
    kind: InsideEditKind,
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
            dialogue_id,
            segments,
            coarse,
            lexical: Some(lexical),
            retained: Some(retained),
            alignment_index,
            marker_recovery: Some(marker_recovery),
            boundary_issues: Vec::new(),
            inside: InsideRead::default(),
            resolution: SourceResolution::Coarse,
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
    CorroboratedRestart,
    PossibleSlate,
    Uncorroborated,
    Unmeasured,
}

#[derive(Debug, PartialEq, Eq)]
pub struct MarkerMatch {
    pub pulse: MarkerPulse,
    pub relation: MarkerRelation,
    pub restart_at: Option<i64>,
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
        self.candidates.push(CandidateInput {
            id: id.clone(),
            start: range.start().value(),
            end: range.end().value(),
        });
        self.candidate_groups.push(DiscoveryGroupInput {
            id: format!("group-{id}"),
            kind: otohane_plan::decisions::DiscoveryGroupKindInput::Span {
                candidate_id: id,
                take_candidate_id: None,
            },
        });
    }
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
    .map_err(plan_error)
}

pub(super) fn envelope_coverage(envelope: &Observation) -> Result<DisjointSpans<Source>> {
    let extent = envelope.subject().range;
    let ObservationState::Observed(ObservationValue::Envelope(value)) = envelope.state() else {
        return Ok(DisjointSpans::empty(extent.clock()));
    };
    merged(extent, value.windows.iter().map(|w| w.range).collect())
}

pub(super) fn merged(
    extent: SourceRange,
    mut ranges: Vec<SourceRange>,
) -> Result<DisjointSpans<Source>> {
    ranges.sort_by_key(|r| r.start().value());
    let mut spans: Vec<SourceRange> = Vec::new();
    for range in ranges {
        if let Some(last) = spans
            .last_mut()
            .filter(|last| last.end().value() >= range.start().value())
        {
            *last = cover(*last, range)?;
        } else {
            spans.push(range);
        }
    }
    DisjointSpans::new(extent.clock(), spans).map_err(plan_error)
}

#[cfg(test)]
mod tests;
