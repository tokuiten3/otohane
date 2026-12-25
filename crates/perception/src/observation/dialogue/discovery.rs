use otohane_foundation::config::ProjectConfig;
use std::collections::{BTreeMap, BTreeSet};

use otohane_plan::{
    decisions::{CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput},
    interval::SourceRange,
    observation::AsrTranscript,
};

use super::{
    cover, is_tail_pickup, plan_error, DialogueAnalysis, DialogueRead, InsideEditKind, InsideRead,
    MidlinePiece, TakeBoundaryReason,
};
use crate::{
    dialogue::performed_sound::{classify_sound, SoundKind},
    Result,
};

pub(super) fn words_and_outside(
    read: &DialogueRead,
) -> Result<Option<(SourceRange, Vec<SourceRange>)>> {
    if read.inside != InsideRead::default() {
        return Ok(None);
    }
    let (None, Some(lexical)) = (read.retained, read.lexical) else {
        return Ok(None);
    };
    let clock = lexical.clock();
    let rate = i64::from(clock.rate().hz());
    let (coarse_start, coarse_end) = (read.coarse.start().value(), read.coarse.end().value());
    let start = (lexical.start().value() - (rate + 5) / 10).max(coarse_start);
    let end = (lexical.end().value() + (rate + 2) / 5).min(coarse_end);
    let least = (rate + 5) / 10;
    let mut outside = Vec::new();
    if start - coarse_start >= least {
        outside.push(SourceRange::from_values(clock, coarse_start, start).map_err(plan_error)?);
    }
    if coarse_end - end >= least {
        outside.push(SourceRange::from_values(clock, end, coarse_end).map_err(plan_error)?);
    }
    if outside.is_empty() || start >= end {
        return Ok(None);
    }
    Ok(Some((
        SourceRange::from_values(clock, start, end).map_err(plan_error)?,
        outside,
    )))
}

fn reach(read: &DialogueRead, reads: &[DialogueRead]) -> (i64, i64) {
    let (start, end) = (read.coarse.start().value(), read.coarse.end().value());
    let held = read
        .boundary_issues
        .iter()
        .find(|issue| issue.reason != TakeBoundaryReason::OverlapsOtherSpeech)
        .map_or((start, end), |issue| {
            (issue.range.start().value(), issue.range.end().value())
        });
    let others = reads.iter().filter(|other| !std::ptr::eq(*other, read));
    let floor = others
        .clone()
        .map(|o| o.coarse.end().value())
        .filter(|&e| e <= start)
        .max()
        .map(|e| e + (start - e) / 2);
    let ceiling = others
        .map(|o| o.coarse.start().value())
        .filter(|&s| s >= end)
        .min()
        .map(|s| end + (s - end) / 2);
    (
        held.0.min(start).max(floor.unwrap_or(i64::MIN)),
        held.1.max(end).min(ceiling.unwrap_or(i64::MAX)),
    )
}

pub(super) fn make_outside_groups(
    output: &mut DialogueAnalysis,
    extra: &[(String, SourceRange)],
) -> Result<()> {
    let mut pieces = Vec::new();
    for read in &output.reads {
        if let Some((_, outside)) = words_and_outside(read)? {
            pieces.extend(
                outside
                    .into_iter()
                    .map(|range| (read.dialogue_id.clone(), range)),
            );
        }
    }
    pieces.extend(extra.iter().cloned());
    let mut asked = BTreeSet::new();
    for (line, range) in pieces {
        let (start, end) = (range.start().value(), range.end().value());
        let id = format!("outside-{line}-{start}-{end}");
        if !asked.insert(id.clone()) {
            continue;
        }
        output.push_span(id, range);
    }
    Ok(())
}

pub(super) fn make_midline_groups(
    output: &mut DialogueAnalysis,
    pieces: &[MidlinePiece],
    pickup_segments: &[usize],
) {
    for piece in pieces {
        let line = piece.dialogue_id.as_str();
        let parts = [
            ("prefix", Some(piece.prefix)),
            ("original-suffix", piece.original_suffix),
            ("reread-suffix", Some(piece.reread)),
        ];
        let mut candidate_ids = Vec::new();
        for (kind, range) in parts
            .into_iter()
            .filter_map(|(kind, range)| range.map(|range| (kind, range)))
        {
            let (start, end) = (range.start().value(), range.end().value());
            let id = format!("take-{kind}-{line}-{start}-{end}");
            output.candidates.push(CandidateInput {
                id: id.clone(),
                start,
                end,
            });
            candidate_ids.push(id);
        }
        let prefix_id = candidate_ids[0].clone();
        let body_end = piece
            .original_suffix
            .into_iter()
            .chain([piece.prefix, piece.reread])
            .map(|range| range.end().value())
            .max()
            .expect("midline has a prefix and reread");
        let pickups: Vec<_> = output
            .reads
            .iter()
            .filter(|read| {
                read.dialogue_id == line && is_tail_pickup(&read.segments, pickup_segments)
            })
            .filter_map(|read| read.retained)
            .filter(|range| range.start().value() >= body_end)
            .collect();
        let mut moves = Vec::new();
        for range in pickups {
            let (start, end) = (range.start().value(), range.end().value());
            let id = format!("take-{line}-{start}-{end}");
            output.candidates.push(CandidateInput {
                id: id.clone(),
                start,
                end,
            });
            moves.push(pickup_move_group(&id, &prefix_id));
            candidate_ids.push(id);
        }
        output.candidate_groups.push(DiscoveryGroupInput {
            id: format!("group-take-midline-{line}"),
            kind: DiscoveryGroupKindInput::Take {
                dialogue_id: line.to_owned(),
                candidate_ids,
            },
        });
        output.candidate_groups.extend(moves);
    }
}

fn pickup_move_group(id: &str, anchor_id: &str) -> DiscoveryGroupInput {
    DiscoveryGroupInput {
        id: format!("group-move-{id}"),
        kind: DiscoveryGroupKindInput::MoveBefore {
            candidate_ids: vec![id.to_owned()],
            before_candidate_ids: vec![anchor_id.to_owned()],
        },
    }
}

pub(super) fn make_take_groups(
    output: &mut DialogueAnalysis,
    skip: &BTreeSet<String>,
    pickup_segments: &[usize],
    transcript: Option<&AsrTranscript>,
    project_config: &ProjectConfig,
) -> Result<()> {
    let mut lines = BTreeMap::<&str, Vec<&DialogueRead>>::new();
    for read in &output.reads {
        lines.entry(&read.dialogue_id).or_default().push(read);
    }
    for (line, reads) in lines {
        if reads.len() < 2 || skip.contains(line) {
            continue;
        }
        let ranges: Vec<_> = reads
            .iter()
            .map(
                |read| match (words_and_outside(read)?, read.retained, read.lexical) {
                    (Some((words, _)), ..) => Ok(words),
                    (None, Some(retained), _) => Ok(retained),
                    (None, None, lexical) => {
                        let (low, high) = reach(read, &output.reads);
                        let around = SourceRange::from_values(read.coarse.clock(), low, high)
                            .map_err(plan_error)?;
                        cover(
                            lexical
                                .map_or(Ok(read.coarse), |lexical| cover(read.coarse, lexical))?,
                            around,
                        )
                    }
                },
            )
            .collect::<Result<_>>()?;
        let ranges: Vec<(&DialogueRead, SourceRange)> = reads
            .iter()
            .zip(ranges)
            .filter_map(|(read, range)| {
                clip_take(read, range, transcript, project_config)
                    .transpose()
                    .map(|result| result.map(|range| (*read, range)))
            })
            .collect::<Result<_>>()?;
        let mut overlap = false;
        for pair in ranges.windows(2) {
            overlap |= pair[0].1.intersects(pair[1].1).map_err(plan_error)?;
        }
        let protected = reads
            .iter()
            .flat_map(|read| read.boundary_issues())
            .any(|issue| {
                matches!(
                    issue.reason,
                    TakeBoundaryReason::ProtectedAudio
                        | TakeBoundaryReason::UnmeasuredAudio
                        | TakeBoundaryReason::NoAudibleRead
                )
            });
        if ranges.len() < 2 || overlap || protected {
            continue;
        }
        let is_pickup = |read: &DialogueRead| is_tail_pickup(&read.segments, pickup_segments);
        let candidates: Vec<(String, bool, SourceRange)> = ranges
            .into_iter()
            .map(|(read, range)| {
                let (start, end) = (range.start().value(), range.end().value());
                let id = format!("take-{line}-{start}-{end}");
                output.candidates.push(CandidateInput {
                    id: id.clone(),
                    start,
                    end,
                });
                (id, is_pickup(read), range)
            })
            .collect();
        let candidate_ids: Vec<String> = candidates.iter().map(|(id, _, _)| id.clone()).collect();
        output.candidate_groups.push(DiscoveryGroupInput {
            id: format!("group-take-{line}"),
            kind: DiscoveryGroupKindInput::Take {
                dialogue_id: line.to_owned(),
                candidate_ids,
            },
        });
        let body = candidates
            .iter()
            .find(|candidate| !candidate.1)
            .map(|(id, _, range)| (id.clone(), *range));
        if let Some((body_id, body_range)) = body {
            for (id, pickup, range) in &candidates {
                if *pickup && range.start().value() >= body_range.end().value() {
                    output
                        .candidate_groups
                        .push(pickup_move_group(id, &body_id));
                }
            }
        }
    }
    Ok(())
}

fn clip_take(
    read: &DialogueRead,
    range: SourceRange,
    transcript: Option<&AsrTranscript>,
    project_config: &ProjectConfig,
) -> Result<Option<SourceRange>> {
    let inside = &read.inside;
    let clock = range.clock();
    let rate = i64::from(clock.rate().hz());
    let mut start = range.start().value();
    let mut end = range.end().value();
    if let Some(neighbor) = inside.neighbor_before {
        start = start.max(neighbor.end().value());
        if let Some(lexical) = inside.lexical {
            start = start.max(lexical.start().value().saturating_sub((rate + 5) / 10));
        }
    }
    if let Some(neighbor) = inside.neighbor_after {
        end = end.min(neighbor.start().value());
        if let Some(lexical) = inside.lexical {
            end = end.min(lexical.end().value().saturating_add((rate + 2) / 5));
        }
    }
    if read.resolution == super::SourceResolution::Coarse {
        if let Some(transcript) = transcript {
            for (index, segment) in transcript.segments.iter().enumerate() {
                let (left, right) = (segment.range.start().value(), segment.range.end().value());
                if read.segments.contains(&index)
                    || !(left < start && start < right || left < end && end < right)
                    || classify_sound(&segment.text, project_config) != SoundKind::Words
                {
                    continue;
                }
                if left < start && start < right {
                    start = right;
                }
                if left < end && end < right {
                    end = left;
                }
            }
        }
    }
    if start >= end {
        return Ok(None);
    }
    SourceRange::from_values(clock, start, end)
        .map(Some)
        .map_err(plan_error)
}

pub(super) fn make_inside_groups(output: &mut DialogueAnalysis) -> Result<()> {
    let Some(clock) = output.reads.first().map(|read| read.coarse.clock()) else {
        return Ok(());
    };
    let mut take_ranges: Vec<(String, SourceRange)> = Vec::new();
    for group in &output.candidate_groups {
        let DiscoveryGroupKindInput::Take { candidate_ids, .. } = &group.kind else {
            continue;
        };
        for candidate_id in candidate_ids {
            let Some(CandidateInput { start, end, .. }) = output.candidates.iter().find(
                |candidate| matches!(candidate, CandidateInput { id, .. } if id == candidate_id),
            ) else {
                continue;
            };
            if let Ok(range) = SourceRange::from_values(clock, *start, *end) {
                take_ranges.push((candidate_id.clone(), range));
            }
        }
    }
    let mut ids = std::collections::BTreeSet::new();
    for (read_index, read) in output.reads.iter().enumerate() {
        for edit in &read.inside.edits {
            let blocked = output.reads.iter().enumerate().any(|(other_index, other)| {
                other_index != read_index
                    && std::iter::once(other.held_range())
                        .chain(other.lexical)
                        .chain(other.inside.lexical)
                        .chain(other.inside.neighbor_before)
                        .chain(other.inside.neighbor_after)
                        .chain(other.inside.edits.iter().map(|edit| edit.range))
                        .any(|range| range.intersects(edit.range).unwrap_or(true))
            });
            if blocked {
                continue;
            }
            let (start, end) = (edit.range.start().value(), edit.range.end().value());
            let kind = match edit.kind {
                InsideEditKind::Cue => "cue",
                InsideEditKind::Restart => "restart",
                InsideEditKind::ExtraSpeech => "speech",
            };
            let id = format!("inside-{kind}-{}-{start}-{end}", read.dialogue_id);
            if !ids.insert(id.clone()) {
                continue;
            }
            let hits: Vec<_> = take_ranges
                .iter()
                .filter(|(_, range)| range.intersects(edit.range).unwrap_or(false))
                .collect();
            let kind = match hits.as_slice() {
                [] => DiscoveryGroupKindInput::Span {
                    candidate_id: id.clone(),
                    take_candidate_id: None,
                },
                [(take_id, take_range)]
                    if take_range.contains(edit.range).map_err(plan_error)?
                        && *take_range != edit.range =>
                {
                    DiscoveryGroupKindInput::Span {
                        candidate_id: id.clone(),
                        take_candidate_id: Some(take_id.clone()),
                    }
                }
                _ => continue,
            };
            output.candidates.push(CandidateInput {
                id: id.clone(),
                start,
                end,
            });
            output.candidate_groups.push(DiscoveryGroupInput {
                id: format!("group-{id}"),
                kind,
            });
        }
    }
    Ok(())
}
