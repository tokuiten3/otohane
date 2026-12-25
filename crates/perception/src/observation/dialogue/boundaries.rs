use super::{
    cover, plan_error, point_span, DialogueInput, DialogueOccurrence, DialogueRead,
    TakeBoundaryIssue, TakeBoundaryReason,
};
use crate::{Error, Result};
use otohane_plan::decisions::Id;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::AsrTranscript;
use otohane_plan::time::Source;

pub(super) fn recovered_boundary_issues(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    read: &DialogueRead,
) -> Result<Vec<TakeBoundaryIssue>> {
    let extent = input.snapshot.bundle().extent();
    let held = read.held_range();
    let lexical = read.lexical.unwrap_or(read.coarse);
    let limits = dialogue_limits(transcript, &read.segments, read.coarse, extent);
    held_boundary_issues(
        input,
        transcript,
        measured,
        quiet,
        &read.segments,
        held,
        lexical,
        limits,
        false,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "The caller supplies independent acoustic and transcript evidence for the same held range"
)]
pub(super) fn held_boundary_issues(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    segments: &[usize],
    held: SourceRange,
    lexical: SourceRange,
    (left, right): (i64, i64),
    missing_pronunciation: bool,
) -> Result<Vec<TakeBoundaryIssue>> {
    let extent = input.snapshot.bundle().extent();
    let mut issues: Vec<_> = [
        (
            TakeBoundaryReason::MissingPronunciation,
            missing_pronunciation,
        ),
        (
            TakeBoundaryReason::CrossesDialogueBoundary,
            held.start().value() < left || held.end().value() > right,
        ),
        (
            TakeBoundaryReason::UnmeasuredAudio,
            !measured.contains(held).map_err(plan_error)?,
        ),
        (
            TakeBoundaryReason::NoAudibleRead,
            !input.audible.intersects(lexical).map_err(plan_error)?,
        ),
        (
            TakeBoundaryReason::ProtectedAudio,
            input.protected.intersects(held).map_err(plan_error)?,
        ),
        (
            TakeBoundaryReason::MissingQuietBefore,
            held.start() != extent.start() && point_span(quiet, held.start().value() - 1).is_none(),
        ),
        (
            TakeBoundaryReason::MissingQuietAfter,
            held.end() != extent.end() && point_span(quiet, held.end().value()).is_none(),
        ),
    ]
    .into_iter()
    .filter_map(|(reason, failed)| {
        failed.then_some(TakeBoundaryIssue {
            range: held,
            reason,
        })
    })
    .collect();
    for (index, segment) in transcript.segments.iter().enumerate() {
        if segments.contains(&index) {
            continue;
        }
        if let Some(range) = held.intersection(segment.range).map_err(plan_error)? {
            issues.push(TakeBoundaryIssue {
                range,
                reason: TakeBoundaryReason::OverlapsOtherSpeech,
            });
        }
    }
    Ok(issues)
}

pub(super) fn occurrence_range(
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
) -> Result<SourceRange> {
    let mut range = None;
    if Id::parse(occurrence.dialogue_id.to_owned()).is_err()
        || !occurrence.segments.windows(2).all(|p| p[0] < p[1])
    {
        return Err(Error::value(
            "dialogue occurrence is missing a line or has unordered ASR segments",
        ));
    }
    for &index in occurrence.segments {
        let segment = transcript
            .segments
            .get(index)
            .ok_or_else(|| Error::value("dialogue occurrence has invalid ASR segment"))?;
        range = Some(match range {
            None => segment.range,
            Some(previous) => cover(previous, segment.range)?,
        });
    }
    range.ok_or_else(|| Error::value("dialogue occurrence needs at least one ASR segment"))
}

pub(super) fn dialogue_limits(
    transcript: &AsrTranscript,
    segments: &[usize],
    coarse: SourceRange,
    extent: SourceRange,
) -> (i64, i64) {
    neighbor_limits(
        coarse,
        extent,
        transcript
            .segments
            .iter()
            .enumerate()
            .filter(|(index, _)| !segments.contains(index))
            .map(|(_, segment)| segment.range),
    )
}

pub(super) fn neighbor_limits(
    coarse: SourceRange,
    bounds: SourceRange,
    neighbors: impl IntoIterator<Item = SourceRange>,
) -> (i64, i64) {
    let mut left = bounds.start().value();
    let mut right = bounds.end().value();
    for neighbor in neighbors {
        let start = neighbor.start().value();
        let end = neighbor.end().value();
        if end <= coarse.start().value() {
            left = left.max(end + (coarse.start().value() - end) / 2);
        } else if start >= coarse.end().value() {
            right = right.min(coarse.end().value() + (start - coarse.end().value()) / 2);
        }
    }
    (left, right)
}
