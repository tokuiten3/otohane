use super::boundaries::{dialogue_limits, held_boundary_issues, neighbor_limits, occurrence_range};
use super::discovery::words_and_outside;
use super::{
    cover, extend_sound, inside, is_tail_pickup, local_alignment, midline, point_span, ranges,
    DialogueAnalysis, DialogueOccurrence, DialogueRead, InsideRead, MidlinePiece,
    TakeBoundaryReason,
};
use crate::Result;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::AsrPositionEvidence;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
pub(super) struct ReadDiscovery {
    pub(super) protections: Vec<SourceRange>,
    pub(super) unbound_ranges: Vec<SourceRange>,
    pub(super) handled_midline: BTreeSet<String>,
    pub(super) midline_pieces: Vec<MidlinePiece>,
    pub(super) extra_outside: Vec<(String, SourceRange)>,
}

impl ReadDiscovery {
    pub(super) fn collect(
        &mut self,
        ctx: super::ReadingEvidence<'_>,
        output: &mut DialogueAnalysis,
    ) -> Result<()> {
        let super::ReadingEvidence {
            input,
            transcript,
            project_config,
            ..
        } = ctx;
        let mut prepared_reads: BTreeMap<usize, midline::PreparedRead> = BTreeMap::new();
        let valleys = ranges::Valleys::new(input.envelope);
        let mut replaced = BTreeSet::new();
        if !input.has_local_script_bindings() {
            for segment in transcript
                .segments
                .iter()
                .filter(|s| s.position == AsrPositionEvidence::ProviderVerified)
            {
                self.protections
                    .push(extend_sound(segment.range, input.audible)?);
            }
        } else {
            let resolved = ranges::resolve(ctx, &mut output.alignments, &valleys)?;
            replaced = resolved.replaced;
            output.source_ranges = resolved.parts;
            output.source_boundaries = resolved.boundaries;
            output.reads = resolved.reads;
            prepared_reads = midline::discover(ctx, &replaced, &mut output.alignments)?;
            let reread_segments: Vec<usize> = prepared_reads
                .values()
                .filter_map(|read| read.reread.as_ref())
                .flat_map(|reread| reread.read.segments.iter().copied())
                .collect();
            let bound_segments: BTreeSet<usize> = input
                .occurrences
                .iter()
                .flat_map(|occurrence| occurrence.segments.iter().copied())
                .chain(reread_segments)
                .chain(replaced.iter().copied())
                .collect();
            self.unbound_ranges = transcript
                .segments
                .iter()
                .enumerate()
                .filter(|(index, segment)| {
                    !bound_segments.contains(index)
                        && (segment.position == AsrPositionEvidence::ProviderVerified
                            || crate::dialogue::retake::is_unbound_speech_or_retake_cue(
                                &segment.text,
                                project_config,
                            ))
                })
                .map(|(_, segment)| segment.range)
                .collect();
            for read in &mut output.reads {
                ranges::attach_performed_head(
                    ctx,
                    read,
                    &bound_segments,
                    &mut self.unbound_ranges,
                )?;
                self.protections.push(read.held_range());
            }
        }

        let occurrences = input.occurrences.iter().enumerate();
        let tail = |occurrence: &DialogueOccurrence<'_>| {
            is_tail_pickup(occurrence.segments, input.pickup_segments)
        };
        for (index, occurrence) in occurrences
            .clone()
            .filter(|(_, occurrence)| !tail(occurrence))
            .chain(occurrences.filter(|(_, occurrence)| tail(occurrence)))
        {
            if occurrence
                .segments
                .iter()
                .any(|segment| replaced.contains(segment))
            {
                continue;
            }

            if let Some(prepared) = prepared_reads.remove(&index) {
                self.push_prepared(output, prepared);
                continue;
            }
            self.refine_occurrence(ctx, output, &valleys, index, occurrence)?;
        }
        output.reads.sort_by_key(|read| {
            (
                read.coarse.start().value(),
                read.coarse.end().value(),
                read.segments.first().copied(),
            )
        });
        Ok(())
    }

    fn push_prepared(&mut self, output: &mut DialogueAnalysis, prepared: midline::PreparedRead) {
        let midline::PreparedRead {
            first,
            outside,
            reread,
        } = prepared;
        if let Some(reread) = &reread {
            self.handled_midline.insert(first.dialogue_id.clone());
            self.midline_pieces.push(MidlinePiece {
                dialogue_id: first.dialogue_id.clone(),
                prefix: reread.prefix,
                original_suffix: reread.original_suffix,
                reread: reread.read.held_range(),
            });
        }
        if let Some(outside) = outside {
            self.extra_outside
                .push((first.dialogue_id.clone(), outside));
        }
        for read in [Some(first), reread.map(|reread| reread.read)]
            .into_iter()
            .flatten()
        {
            self.protections.push(read.held_range());
            output.reads.push(read);
        }
    }

    fn refine_occurrence(
        &mut self,
        ctx: super::ReadingEvidence<'_>,
        output: &mut DialogueAnalysis,
        valleys: &ranges::Valleys,
        index: usize,
        occurrence: &DialogueOccurrence<'_>,
    ) -> Result<()> {
        let super::ReadingEvidence {
            input, transcript, ..
        } = ctx;
        let extent = input.snapshot.bundle().extent();
        let clock = extent.clock();
        let coarse = occurrence_range(transcript, occurrence)?;
        let pickup = is_tail_pickup(occurrence.segments, input.pickup_segments);
        if pickup
            && !output.reads.iter().any(|read| {
                read.dialogue_id == occurrence.dialogue_id
                    && !is_tail_pickup(&read.segments, input.pickup_segments)
                    && read.coarse.end().value() <= coarse.start().value()
            })
        {
            self.unbound_ranges.push(coarse);
            return Ok(());
        }
        let verified = transcript.coverage.contains(coarse)?
            && occurrence.segments.iter().all(|&index| {
                transcript.segments[index].position == AsrPositionEvidence::ProviderVerified
            });
        let alignment = local_alignment(
            input,
            format!("dialogue-ctc-{index}"),
            coarse,
            if verified { occurrence.labels } else { &[] },
            true,
        )?;
        let (alignment_index, lexical) = if let Some(alignment) = alignment {
            let lexical = super::alignment::aligned_lexical(input, &alignment)?;
            let index = output.alignments.len();
            output.alignments.push(alignment);
            (Some(index), lexical)
        } else {
            (None, None)
        };
        let inside = if verified {
            inside::analyze(ctx, occurrence, index, coarse, output)?
        } else {
            InsideRead::default()
        };
        let (left, right) = dialogue_limits(transcript, occurrence.segments, coarse, extent);
        let held = held_sound(ctx, coarse, lexical, (left, right), pickup)?;
        let (prot_start, prot_end) =
            neighbor_limits(coarse, held, self.unbound_ranges.iter().copied());
        let boundary_issues = held_boundary_issues(
            ctx,
            occurrence.segments,
            held,
            lexical.unwrap_or(coarse),
            (left, right),
            occurrence.labels.is_empty(),
        )?;
        let retained = boundary_issues
            .iter()
            .all(|issue| {
                pickup
                    && matches!(
                        issue.reason,
                        TakeBoundaryReason::MissingQuietBefore
                            | TakeBoundaryReason::MissingQuietAfter
                    )
            })
            .then_some(held);
        if pickup && (!verified || retained.is_none() || inside != InsideRead::Whole) {
            self.unbound_ranges.push(coarse);
            return Ok(());
        }
        let protection = SourceRange::from_values(clock, prot_start, prot_end)?;
        let mut read = DialogueRead {
            lexical,
            retained,
            alignment_index,
            boundary_issues,
            inside,
            ..DialogueRead::coarse(
                occurrence.dialogue_id.to_owned(),
                occurrence.segments.to_vec(),
                coarse,
            )
        };
        let reread_onset = if pickup {
            None
        } else {
            ranges::reread_onset(ctx, &output.reads, &read, valleys)?
        };
        if let Some((_, outside)) = words_and_outside(&read)? {
            self.protections
                .extend(kept_after_outside(protection, coarse, outside)?);
        } else {
            self.protections.push(protection);
            if let Some(boundary) = reread_onset {
                let range = SourceRange::from_values(
                    clock,
                    boundary.frame,
                    read.held_range().end().value(),
                )?;
                read.retained = Some(range);
                self.protections.push(range);
                output.source_boundaries.push(boundary);
            }
        }
        output.reads.push(read);
        Ok(())
    }
}

fn held_sound(
    ctx: super::ReadingEvidence<'_>,
    coarse: SourceRange,
    lexical: Option<SourceRange>,
    (left, right): (i64, i64),
    pickup: bool,
) -> Result<SourceRange> {
    let clock = coarse.clock();
    let measured_read = point_span(ctx.measured, coarse.start().value())
        .filter(|m| m.end().value() >= coarse.end().value());
    let boundary = match (lexical, measured_read) {
        (Some(lexical), Some(measured)) => {
            let (start, end) = super::padded(lexical);
            let padded = SourceRange::from_values(
                clock,
                start.max(measured.start().value()).max(left),
                end.min(measured.end().value()).min(right),
            )?;
            cover(coarse, padded)?
        }
        _ => coarse,
    };
    let held = extend_sound(boundary, ctx.input.audible)?;
    let held = if pickup {
        SourceRange::from_values(
            clock,
            held.start().value().max(left),
            held.end().value().min(right),
        )?
    } else {
        held
    };
    Ok(held)
}

fn kept_after_outside(
    held: SourceRange,
    coarse: SourceRange,
    outside: Vec<SourceRange>,
) -> Result<Vec<SourceRange>> {
    let clock = held.clock();
    let outside: Vec<_> = outside
        .into_iter()
        .map(|piece| {
            let (start, end) = (piece.start().value(), piece.end().value());
            let start = if start == coarse.start().value() {
                held.start().value().min(start)
            } else {
                start
            };
            let end = if end == coarse.end().value() {
                held.end().value().max(end)
            } else {
                end
            };
            SourceRange::from_values(clock, start, end).map_err(Into::into)
        })
        .collect::<Result<_>>()?;
    let kept =
        DisjointSpans::new(clock, vec![held])?.difference(&DisjointSpans::new(clock, outside)?)?;
    Ok(kept.spans().to_vec())
}
