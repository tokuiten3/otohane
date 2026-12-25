use super::occurrences::ReadDiscovery;
use super::{
    boundaries::recovered_boundary_issues, marker_recovery, plan_error, DialogueAnalysis,
    DialogueInput, DialogueRead, DialogueSourceRange, TakeBoundaryIssue, TakeBoundaryReason,
};
use crate::{Error, Result};
use otohane_plan::interval::DisjointSpans;
use otohane_plan::observation::AsrTranscript;
use otohane_plan::time::Source;

pub(super) fn apply_recoveries(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    output: &mut DialogueAnalysis,
    discovery: &mut ReadDiscovery,
    proposals: Vec<marker_recovery::RecoveryProposal>,
) -> Result<()> {
    for proposal in proposals {
        let alignment_index = output.alignments.len();
        output.alignments.push(proposal.alignment);
        let mut read = DialogueRead::ctc_recovered(
            proposal.dialogue_id.clone(),
            Vec::new(),
            proposal.coarse,
            proposal.lexical,
            proposal.retained,
            Some(alignment_index),
            proposal.evidence,
        );
        if let Some(index) = proposal.replace_read_index {
            let original = output
                .reads
                .get(index)
                .ok_or_else(|| Error::value("marker recovery lost its source read"))?;
            read.segments = original.segments.clone();
            read.inside = original.inside.clone();
            read.boundary_issues = original
                .boundary_issues
                .iter()
                .filter(|issue| issue.reason == TakeBoundaryReason::MissingPronunciation)
                .map(|issue| TakeBoundaryIssue {
                    range: proposal.retained,
                    reason: issue.reason,
                })
                .collect();
        }
        read.boundary_issues.extend(recovered_boundary_issues(
            input, transcript, measured, quiet, &read,
        )?);
        if !read.boundary_issues.is_empty() {
            read.retained = None;
        }
        match proposal.replace_read_index {
            Some(index) => output.reads[index] = read,
            None => output.reads.push(read),
        }
        output.source_ranges.push(DialogueSourceRange {
            asr_index: None,
            text: None,
            range: proposal.missing,
            dialogue_id: Some(proposal.dialogue_id),
            lexical: Some(proposal.missing),
            pickup: false,
        });
        discovery.protections.push(proposal.retained);
        let mut still_unbound = Vec::with_capacity(discovery.unbound_ranges.len());
        for range in discovery.unbound_ranges.drain(..) {
            if !range.intersects(proposal.missing).map_err(plan_error)? {
                still_unbound.push(range);
            }
        }
        discovery.unbound_ranges = still_unbound;
    }
    output.reads.sort_by_key(|read| {
        (
            read.coarse.start().value(),
            read.coarse.end().value(),
            read.segments.first().copied(),
            read.dialogue_id.clone(),
        )
    });
    output
        .source_ranges
        .sort_by_key(|part| part.range.start().value());
    Ok(())
}
