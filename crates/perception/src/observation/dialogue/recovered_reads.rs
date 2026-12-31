use super::occurrences::ReadDiscovery;
use super::{
    boundaries::{dialogue_limits, held_boundary_issues},
    marker_recovery, DialogueAnalysis, DialogueRead, DialogueSourceRange, TakeBoundaryReason,
};
use crate::{Error, Result};

pub(super) fn apply_recoveries(
    ctx: super::ReadingEvidence<'_>,
    output: &mut DialogueAnalysis,
    discovery: &mut ReadDiscovery,
    proposals: Vec<marker_recovery::RecoveryProposal>,
) -> Result<()> {
    for proposal in proposals {
        let lexical = proposal.evidence.recovered_lexical;
        let missing = proposal.evidence.missing_lexical;
        let alignment_index = output.alignments.len();
        output.alignments.push(proposal.alignment);
        let mut read = DialogueRead::ctc_recovered(
            proposal.dialogue_id.clone(),
            Vec::new(),
            proposal.coarse,
            lexical,
            proposal.retained,
            Some(alignment_index),
            proposal.evidence,
        );
        let missing_pronunciation = if let Some(index) = proposal.replace_read_index {
            let original = output
                .reads
                .get(index)
                .ok_or_else(|| Error::value("marker recovery lost its source read"))?;
            read.segments = original.segments.clone();
            read.inside = original.inside;
            original
                .boundary_issues
                .iter()
                .any(|issue| issue.reason == TakeBoundaryReason::MissingPronunciation)
        } else {
            false
        };
        let limits = dialogue_limits(
            ctx.transcript,
            &read.segments,
            read.coarse,
            ctx.input.snapshot.bundle().extent(),
        );
        read.boundary_issues = held_boundary_issues(
            ctx,
            &read.segments,
            proposal.retained,
            lexical,
            limits,
            missing_pronunciation,
        )?;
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
            range: missing,
            dialogue_id: Some(proposal.dialogue_id),
            lexical: Some(missing),
            pickup: false,
        });
        discovery.protections.push(proposal.retained);
        let mut still_unbound = Vec::with_capacity(discovery.unbound_ranges.len());
        for range in discovery.unbound_ranges.drain(..) {
            if !range.intersects(missing)? {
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
