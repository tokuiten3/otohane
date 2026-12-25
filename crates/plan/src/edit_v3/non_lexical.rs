use super::{
    segment_at, CheckEvidence, DropContent, DropReasonV3, EditLedgerV3, NonLexicalDrop,
    ScriptLineCheck, SeAnchorRole, SegmentKindV3,
};
use crate::{decisions::Id, interval::SourceRange};
use std::collections::{BTreeMap, BTreeSet};

pub fn non_lexical_drops(ledger: &EditLedgerV3, evidence: &CheckEvidence) -> Vec<NonLexicalDrop> {
    if !evidence.script_lines.iter().any(|line| line.non_lexical) {
        return Vec::new();
    }
    let mut kept = BTreeMap::<&Id, Vec<usize>>::new();
    let mut dropped = BTreeMap::<&Id, Vec<usize>>::new();
    for (index, segment) in ledger.segments.iter().enumerate() {
        let (target, lines, performances) = match &segment.kind {
            SegmentKindV3::Use {
                lines,
                performance_lines,
                ..
            } => (&mut kept, lines, performance_lines),
            SegmentKindV3::Drop {
                lines,
                performance_lines,
                ..
            } => (&mut dropped, lines, performance_lines),
            SegmentKindV3::Unreviewed { .. } => continue,
        };
        for line in lines.iter().chain(performances) {
            target.entry(line).or_default().push(index);
        }
    }
    let clock = ledger.binding.clock();
    let readings = |id: &Id| {
        evidence
            .dialogue_ranges
            .get(id)
            .into_iter()
            .flatten()
            .copied()
    };
    let nearest_edge = |line: &ScriptLineCheck, before: bool| {
        let edge = |range: SourceRange| {
            if before {
                range.end().value()
            } else {
                range.start().value()
            }
        };
        let select = |left: i64, right: i64| {
            if before {
                left.max(right)
            } else {
                left.min(right)
            }
        };
        if let Some(indices) = kept.get(&line.id) {
            let ranges = indices.iter().map(|&index| ledger.ranges[index]);
            ranges
                .clone()
                .flat_map(|kept| {
                    readings(&line.id)
                        .filter_map(move |read| read.intersection(kept).ok().flatten())
                })
                .map(edge)
                .reduce(select)
                .or_else(|| ranges.map(edge).reduce(select))
        } else {
            readings(&line.id)
                .filter(|range| range.clock() == clock)
                .map(edge)
                .reduce(select)
        }
    };
    let anchors: Vec<_> = ledger
        .se_anchors
        .iter()
        .filter(|anchor| anchor.role == SeAnchorRole::Point)
        .map(|anchor| {
            (
                anchor,
                ledger.boundaries.points[&anchor.boundary_id].frame.value(),
            )
        })
        .collect();
    let mut out = Vec::new();
    for (index, line) in evidence
        .script_lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.non_lexical)
    {
        let retained = kept.get(&line.id).map_or(&[][..], Vec::as_slice);
        let removed = dropped.get(&line.id).map_or(&[][..], Vec::as_slice);
        let mut candidates: BTreeSet<_> = retained
            .iter()
            .flat_map(|&index| [index.checked_sub(1), Some(index + 1)])
            .flatten()
            .chain(removed.iter().copied())
            .collect();
        if retained.is_empty() && removed.is_empty() {
            let mut expected: Vec<_> = readings(&line.id)
                .filter(|range| range.clock() == clock)
                .collect();
            if expected.is_empty() {
                let before = evidence.script_lines[..index]
                    .iter()
                    .rev()
                    .find_map(|line| nearest_edge(line, true));
                let after = evidence.script_lines[index + 1..]
                    .iter()
                    .find_map(|line| nearest_edge(line, false));
                if before.is_some() || after.is_some() {
                    expected.extend(SourceRange::from_values(
                        clock,
                        before.unwrap_or(0),
                        after.unwrap_or(ledger.binding.frame_count()),
                    ));
                }
            }
            for range in expected {
                let first = segment_at(ledger, range.start().value());
                let end = segment_at(ledger, range.end().value() - 1);
                candidates.extend(first..=end);
            }
        }
        for index in candidates {
            let Some(segment) = ledger.segments.get(index) else {
                continue;
            };
            let SegmentKindV3::Drop {
                reason, content, ..
            } = &segment.kind
            else {
                continue;
            };
            if !reason.is_wait_or_noise()
                && (*reason != DropReasonV3::Retake || removed.contains(&index))
            {
                continue;
            }
            let range = ledger.ranges[index];
            let source_audible = evidence.audible_spans.intersects(range) == Ok(true);
            let verified_non_performance = !removed.contains(&index)
                && matches!(
                    content,
                    Some(
                        DropContent::Silence
                            | DropContent::Breath
                            | DropContent::Noise
                            | DropContent::Staff
                    )
                )
                && evidence
                    .drop_proofs
                    .get(&segment.id)
                    .is_some_and(|proof| proof.is_confirmed());
            let se_anchor_ids = anchors
                .iter()
                .filter(|(anchor, frame)| {
                    (range.start().value()..=range.end().value()).contains(frame)
                        || line.adjacent_se_keys.contains(&anchor.se_key)
                })
                .map(|(anchor, _)| anchor.se_key.clone())
                .collect();
            out.push(NonLexicalDrop {
                line_id: line.id.clone(),
                segment_id: segment.id.clone(),
                source_range: range,
                se_anchor_ids,
                reason: *reason,
                source_audible,
                non_quiet: evidence.non_quiet_drop_segments.contains(&segment.id),
                verified_non_performance,
                claimed_silence: *content == Some(DropContent::Silence),
            });
        }
    }
    out.sort_by_key(|drop| !drop.non_quiet);
    out
}
