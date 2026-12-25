use super::boundaries::{dialogue_limits, held_boundary_issues, neighbor_limits, occurrence_range};
use super::discovery::words_and_outside;
use super::{
    cover, extend_sound, inside, is_tail_pickup, local_alignment, midline, plan_error, point_span,
    ranges, DialogueAnalysis, DialogueInput, DialogueOccurrence, DialogueRead, InsideRead,
    MidlinePiece, TakeBoundaryReason,
};
use crate::Result;
use otohane_foundation::config::ProjectConfig;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{AsrPositionEvidence, AsrTranscript};
use otohane_plan::time::Source;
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
        input: &DialogueInput<'_>,
        transcript: &AsrTranscript,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        output: &mut DialogueAnalysis,
        project_config: &ProjectConfig,
    ) -> Result<()> {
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
            let resolved = ranges::resolve(
                input,
                transcript,
                measured,
                &mut output.alignments,
                &valleys,
            )?;
            replaced = resolved.replaced;
            output.source_ranges = resolved.parts;
            output.source_boundaries = resolved.boundaries;
            output.reads = resolved.reads;
            prepared_reads = midline::discover(
                input,
                transcript,
                measured,
                &replaced,
                &mut output.alignments,
                project_config,
            )?
            .into_iter()
            .map(|read| (read.occurrence, read))
            .collect();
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
                    input,
                    transcript,
                    read,
                    &bound_segments,
                    &mut self.unbound_ranges,
                    project_config,
                )?;
                self.protections.push(read.held_range());
            }
        }

        // Refine body reads first: a word-level split may supply the anchor
        // even when the coarse alignment had no occurrence for that line.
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
            self.refine_occurrence(
                input,
                transcript,
                measured,
                quiet,
                output,
                &valleys,
                index,
                occurrence,
                project_config,
            )?;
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
            ..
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
            self.protections
                .push(read.retained.unwrap_or(read.held_range()));
            output.reads.push(read);
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Refinement joins independent evidence from the prepared recording and transcript"
    )]
    fn refine_occurrence(
        &mut self,
        input: &DialogueInput<'_>,
        transcript: &AsrTranscript,
        measured: &DisjointSpans<Source>,
        quiet: &DisjointSpans<Source>,
        output: &mut DialogueAnalysis,
        valleys: &ranges::Valleys,
        index: usize,
        occurrence: &DialogueOccurrence<'_>,
        project_config: &ProjectConfig,
    ) -> Result<()> {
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
        let verified = transcript.coverage.contains(coarse).map_err(plan_error)?
            && occurrence.segments.iter().all(|&index| {
                transcript.segments[index].position == AsrPositionEvidence::ProviderVerified
            });
        let (alignment_index, lexical) = local_alignment(
            input,
            &mut output.alignments,
            format!("dialogue-ctc-{index}"),
            coarse,
            if verified { occurrence.labels } else { &[] },
            true,
        )?;
        let inside = if verified {
            inside::analyze(
                input,
                transcript,
                occurrence,
                index,
                coarse,
                measured,
                output,
                project_config,
            )?
        } else {
            InsideRead::default()
        };
        let measured_read = point_span(measured, coarse.start().value())
            .filter(|m| m.end().value() >= coarse.end().value());
        let (left, right) = dialogue_limits(transcript, occurrence.segments, coarse, extent);
        let boundary = match (lexical, measured_read) {
            (Some(lexical), Some(measured)) => {
                let rate = i64::from(clock.rate().hz());
                let padded = SourceRange::from_values(
                    clock,
                    lexical
                        .start()
                        .value()
                        .saturating_sub((rate + 5) / 10)
                        .max(measured.start().value())
                        .max(left),
                    lexical
                        .end()
                        .value()
                        .saturating_add((rate + 2) / 5)
                        .min(measured.end().value())
                        .min(right),
                )
                .map_err(plan_error)?;
                cover(coarse, padded)?
            }
            _ => coarse,
        };
        let held = extend_sound(boundary, input.audible)?;
        let held = if pickup {
            SourceRange::from_values(
                clock,
                held.start().value().max(left),
                held.end().value().min(right),
            )
            .map_err(plan_error)?
        } else {
            held
        };
        let (prot_start, prot_end) =
            neighbor_limits(coarse, held, self.unbound_ranges.iter().copied());
        let boundary_issues = held_boundary_issues(
            input,
            transcript,
            measured,
            quiet,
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
        if pickup
            && (!verified
                || retained.is_none()
                || inside.neighbor_before.is_some()
                || inside.neighbor_after.is_some()
                || !inside.edits.is_empty())
        {
            self.unbound_ranges.push(coarse);
            return Ok(());
        }
        self.protections
            .push(SourceRange::from_values(clock, prot_start, prot_end).map_err(plan_error)?);
        let mut read = DialogueRead {
            dialogue_id: occurrence.dialogue_id.to_owned(),
            segments: occurrence.segments.to_vec(),
            coarse,
            lexical,
            retained,
            alignment_index,
            marker_recovery: None,
            boundary_issues,
            inside,
            resolution: super::SourceResolution::Coarse,
        };
        let reread_onset = if pickup {
            None
        } else {
            ranges::reread_onset(
                input,
                transcript,
                &output.reads,
                &read,
                valleys,
                project_config,
            )?
        };
        if let Some(boundary) = reread_onset {
            let range =
                SourceRange::from_values(clock, boundary.frame, read.held_range().end().value())
                    .map_err(plan_error)?;
            read.retained = Some(range);
            self.protections.push(range);
            output.source_boundaries.push(boundary);
        }
        if let Some((_, outside)) = words_and_outside(&read)? {
            let held = self.protections.pop().expect("this read's protection");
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
                    SourceRange::from_values(clock, start, end).map_err(plan_error)
                })
                .collect::<Result<_>>()?;
            let kept = DisjointSpans::new(clock, vec![held])
                .map_err(plan_error)?
                .difference(&DisjointSpans::new(clock, outside).map_err(plan_error)?)
                .map_err(plan_error)?;
            self.protections.extend(kept.spans().iter().copied());
        }
        output.reads.push(read);
        Ok(())
    }
}
