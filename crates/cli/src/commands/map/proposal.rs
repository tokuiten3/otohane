use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::script::{LineKind, Script};
use otohane_perception::dialogue::kana::fold_text;
use otohane_plan::{
    decisions::{DiscoveryGroupKindInput, Id},
    edit_v3::{
        DropContent, DropReasonV3, EditLedgerV3, SegmentAnnotationV3, SegmentKindV3, SegmentV3,
    },
    edit_v4::SegmentAllocation,
    interval::{DisjointSpans, SourceRange},
};
use serde::Serialize;

use super::{
    archive::{Archive, ArchivedCandidate},
    audio::Envelope,
    planning::{
        boundary_ids, crosses_marker, draft_id, draft_segments, dropped, frames, id, quiet_waits,
        range_key, source_range, unique_line_text, Plan, DISTANT_TAKE_SECONDS,
    },
    Span,
};
use crate::pass::facts::FactClass;
use crate::util::{invalid, InvalidResultExt};

const COMPLETE_TAKE_PERCENT: usize = 80;
const PARTIAL_READING_CHARS: usize = 4;

pub(super) struct Proposal {
    pub ledger: EditLedgerV3,
    pub allocations: Vec<SegmentAllocation>,
    pub segments_before_merge: usize,
    pub segments_after_merge: usize,
    pub adopted_lines: Vec<String>,
    pub unadopted_lines: Vec<UnadoptedLine>,
    pub retake_drops: usize,
    pub unreviewed_segments: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum UnadoptedReason {
    CoverageNotMatched,
    NoVerifiedTake,
    LastTakeIncomplete,
    LastTakeCrossesMarker,
    LastTakeEdgeNotIssued,
    TakesOverlap,
    OutOfScriptOrder,
    IsolatedBeforeUnboundSpeech,
}

#[derive(Debug, Serialize)]
pub(super) struct UnadoptedLine {
    pub line_id: String,
    pub reason: UnadoptedReason,
}

#[derive(Clone, Copy)]
struct Take {
    range: SourceRange,
    complete: bool,
}

fn spoken_completely(line: &str, heard: &str) -> bool {
    let line: Vec<char> = line.chars().collect();
    let heard: Vec<char> = heard.chars().collect();
    let width = heard.len() + 1;
    let mut table = vec![0usize; (line.len() + 1) * width];
    for (i, a) in line.iter().enumerate() {
        for (j, b) in heard.iter().enumerate() {
            table[(i + 1) * width + j + 1] = if a == b {
                table[i * width + j] + 1
            } else {
                table[i * width + j + 1].max(table[(i + 1) * width + j])
            };
        }
    }
    let (mut i, mut j) = (line.len(), heard.len());
    let mut matched = Vec::new();
    while i > 0 && j > 0 {
        if line[i - 1] == heard[j - 1] {
            matched.push(i - 1);
            i -= 1;
            j -= 1;
        } else if table[(i - 1) * width + j] >= table[i * width + j - 1] {
            i -= 1;
        } else {
            j -= 1;
        }
    }
    let (Some(&last), Some(&first)) = (matched.first(), matched.last()) else {
        return false;
    };
    first == 0
        && last == line.len() - 1
        && matched.len() * 100 >= line.len() * COMPLETE_TAKE_PERCENT
}

fn shares_reading(line: &str, heard: &str) -> bool {
    line.chars().count().min(heard.chars().count()) >= PARTIAL_READING_CHARS
        && (line.contains(heard) || heard.contains(line))
}

fn line_takes(archive: &Archive, script: &Script) -> io::Result<BTreeMap<String, Vec<Take>>> {
    let source = &archive.source;
    let by_text = unique_line_text(script);
    let text_of: BTreeMap<&str, String> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line.id.as_str(), fold_text(text))),
            _ => None,
        })
        .collect();
    let complete = |line: &str, heard: &str| {
        text_of
            .get(line)
            .is_some_and(|text| spoken_completely(text, &fold_text(heard)))
    };
    let mut takes: BTreeMap<String, Vec<Take>> = BTreeMap::new();
    let mut add = |line: &str, take: Take| {
        let entry = takes.entry(line.to_owned()).or_default();
        if !entry
            .iter()
            .any(|known| known.range.intersects(take.range).unwrap_or(true))
        {
            entry.push(take);
        }
    };
    for read in &archive.refined {
        let held = read.retained.or(read.lexical).unwrap_or(read.coarse);
        let retained = match (read.retained, read.lexical) {
            (Some([a, b]), Some([c, d])) => a <= c && d <= b,
            _ => false,
        };
        let heard = read
            .asr_indices
            .iter()
            .map(|index| {
                let position = archive
                    .asr
                    .binary_search_by_key(index, |seg| seg.asr_index)
                    .ok()?;
                let seg = &archive.asr[position];
                seg.position_verified.then_some(seg.text.as_str())
            })
            .collect::<Option<String>>();
        let complete = retained && heard.is_some_and(|heard| complete(&read.dialogue_id, &heard));
        add(
            &read.dialogue_id,
            Take {
                range: source_range(source, held)?,
                complete,
            },
        );
    }
    let mut candidates = BTreeMap::new();
    for candidate in archive.candidates() {
        let ArchivedCandidate { id, range, .. } = candidate?;
        candidates.insert(id, range);
    }
    for group in &archive.discovery.candidate_groups {
        let (DiscoveryGroupKindInput::Take {
            dialogue_id,
            candidate_ids,
        }
        | DiscoveryGroupKindInput::DialogueKeep {
            dialogue_id,
            candidate_ids,
        }) = &group.kind
        else {
            continue;
        };
        for range in candidate_ids
            .iter()
            .filter_map(|id| candidates.get(id.as_str()).copied())
        {
            let heard: String = archive
                .asr
                .iter()
                .filter(|seg| {
                    seg.position_verified
                        && range.start().value() <= seg.range.start().value()
                        && seg.range.end().value() <= range.end().value()
                })
                .map(|seg| seg.text.as_str())
                .collect();
            if !heard.is_empty() {
                let complete = complete(dialogue_id, &heard);
                add(dialogue_id, Take { range, complete });
            }
        }
    }
    for seg in &archive.asr {
        let heard = fold_text(&seg.text);
        let line = seg
            .dialogue_id
            .as_deref()
            .or(seg.raw_dialogue_id.as_deref())
            .or_else(|| by_text.get(&heard).copied().flatten());
        if let Some(line) = line {
            add(
                line,
                Take {
                    range: seg.range,
                    complete: seg.position_verified && complete(line, &seg.text),
                },
            );
            continue;
        }
        for (line, _) in text_of
            .iter()
            .filter(|(_, text)| shares_reading(text, &heard))
        {
            add(
                line,
                Take {
                    range: seg.range,
                    complete: false,
                },
            );
        }
    }
    for takes in takes.values_mut() {
        takes.sort_unstable_by_key(|take| range_key(take.range));
    }
    Ok(takes)
}

fn in_script_order(starts: &[i64]) -> Vec<bool> {
    let count = starts.len();
    let mut before = vec![1usize; count];
    let mut after = vec![1usize; count];
    for i in 0..count {
        for j in 0..i {
            if starts[j] < starts[i] {
                before[i] = before[i].max(before[j] + 1);
            }
        }
    }
    for i in (0..count).rev() {
        for j in i + 1..count {
            if starts[i] < starts[j] {
                after[i] = after[i].max(after[j] + 1);
            }
        }
    }
    let longest = before.iter().copied().max().unwrap_or(0);
    let on_longest = |i: usize| before[i] + after[i] == longest + 1;
    let mut ranks = vec![0usize; longest + 1];
    for i in (0..count).filter(|&i| on_longest(i)) {
        ranks[before[i]] += 1;
    }
    (0..count)
        .map(|i| on_longest(i) && ranks[before[i]] == 1)
        .collect()
}

fn issued(edges: &BTreeMap<i64, Id>, range: SourceRange) -> bool {
    edges.contains_key(&range.start().value()) && edges.contains_key(&range.end().value())
}

struct Adoption<'a> {
    takes: Vec<(&'a Id, SourceRange)>,
    unadopted: Vec<UnadoptedLine>,
}

fn adopt_last_takes<'a>(
    plan: &'a Plan,
    archive: &Archive,
    script: &Script,
    takes: &BTreeMap<String, Vec<Take>>,
    edges: &BTreeMap<i64, Id>,
) -> Adoption<'a> {
    let mut unadopted = Vec::new();
    let mut refuse = |line: &Id, reason| {
        unadopted.push(UnadoptedLine {
            line_id: line.as_str().to_owned(),
            reason,
        });
    };
    let mut last_takes = Vec::new();
    for line in &plan.evidence.dialogue_lines {
        match takes.get(line.as_str()).and_then(|takes| takes.last()) {
            Some(&last) => last_takes.push((line, last)),
            None => refuse(line, UnadoptedReason::NoVerifiedTake),
        }
    }
    let starts: Vec<i64> = last_takes
        .iter()
        .map(|(_, take)| take.range.start().value())
        .collect();
    let mut adopted: Vec<(&Id, SourceRange)> = Vec::with_capacity(last_takes.len());
    for ((line, Take { range, complete }), in_order) in
        last_takes.into_iter().zip(in_script_order(&starts))
    {
        let reason = if !archive.matching_lines.contains(line.as_str()) {
            UnadoptedReason::CoverageNotMatched
        } else if !complete {
            UnadoptedReason::LastTakeIncomplete
        } else if crosses_marker(&plan.marker_points, range) {
            UnadoptedReason::LastTakeCrossesMarker
        } else if !issued(edges, range) {
            UnadoptedReason::LastTakeEdgeNotIssued
        } else if !in_order {
            UnadoptedReason::OutOfScriptOrder
        } else if adopted
            .last()
            .is_some_and(|(_, last)| last.end().value() > range.start().value())
        {
            UnadoptedReason::TakesOverlap
        } else {
            adopted.push((line, range));
            continue;
        };
        refuse(line, reason);
    }
    let isolated = isolated_prefix(&adopted, archive, script, takes);
    for (line, _) in adopted.drain(..isolated) {
        refuse(line, UnadoptedReason::IsolatedBeforeUnboundSpeech);
    }
    Adoption {
        takes: adopted,
        unadopted,
    }
}

fn isolated_prefix(
    adopted: &[(&Id, SourceRange)],
    archive: &Archive,
    script: &Script,
    takes: &BTreeMap<String, Vec<Take>>,
) -> usize {
    let distant = DISTANT_TAKE_SECONDS * i64::from(archive.source.clock().rate().hz());
    let script_index: BTreeMap<&str, usize> = script
        .lines
        .iter()
        .enumerate()
        .map(|(index, line)| (line.id.as_str(), index))
        .collect();
    let performed = |left: &Id, right: &Id| {
        script_index
            .get(left.as_str())
            .zip(script_index.get(right.as_str()))
            .is_some_and(|(&left, &right)| {
                script.lines[left..right]
                    .iter()
                    .any(|line| matches!(line.kind, LineKind::Performance(_)))
            })
    };
    let bound: Vec<SourceRange> = takes.values().flatten().map(|take| take.range).collect();
    let unbound_speech = |from: i64, to: i64| {
        archive.asr.iter().any(|seg| {
            from <= seg.range.start().value()
                && seg.range.end().value() <= to
                && !bound
                    .iter()
                    .any(|known| known.intersects(seg.range).unwrap_or(false))
        })
    };
    adopted
        .windows(2)
        .rposition(|pair| {
            let [(left, before), (right, after)] = pair else {
                return false;
            };
            let (from, to) = (before.end().value(), after.start().value());
            to - from >= distant && !performed(left, right) && unbound_speech(from, to)
        })
        .map(|index| index + 1)
        .filter(|&prefix| prefix * 2 < adopted.len())
        .unwrap_or(0)
}

fn heard_kind(class: FactClass) -> Option<SegmentKindV3> {
    let drop = |reason, content| {
        Some(dropped(
            reason,
            Some(content),
            "区間の聴取記録に基づく不採用案",
        ))
    };
    match class {
        FactClass::Silence => drop(DropReasonV3::Wait, DropContent::Silence),
        FactClass::Noise => drop(DropReasonV3::Noise, DropContent::Noise),
        FactClass::Staff => drop(DropReasonV3::Staff, DropContent::Staff),
        FactClass::Breath => drop(DropReasonV3::Noise, DropContent::Breath),
        FactClass::Performance => Some(SegmentKindV3::Unreviewed {
            note: Some("演技として聴取済み。採否を決める".into()),
        }),
        FactClass::Unknown => None,
    }
}

pub(super) fn propose(
    plan: &Plan,
    archive: &Archive,
    script: &Script,
    envelope: &Envelope,
    slots: Option<&BTreeMap<Id, usize>>,
    cached: &BTreeMap<Span, FactClass>,
) -> io::Result<Proposal> {
    let source = &archive.source;
    let clock = source.clock();
    let end = source.frame_count();
    let edges = boundary_ids(&plan.boundaries)?;
    let takes = line_takes(archive, script)?;
    let Adoption {
        takes: adopted,
        unadopted,
    } = adopt_last_takes(plan, archive, script, &takes, &edges);

    let mut occupied = DisjointSpans::new(clock, adopted.iter().map(|&(_, range)| range).collect())
        .or_invalid()?;
    let mut claim = |range| -> io::Result<bool> {
        if occupied.intersects(range).or_invalid()? {
            return Ok(false);
        }
        occupied = occupied
            .union(&DisjointSpans::new(clock, vec![range]).or_invalid()?)
            .or_invalid()?;
        Ok(true)
    };
    let mut pieces: Vec<(SourceRange, SegmentKindV3)> = Vec::new();
    let mut readings: Vec<(&Id, SourceRange, &str)> = Vec::new();
    for &(line, range) in &adopted {
        readings.push((line, range, "dialogue_ctc"));
        pieces.push((
            range,
            SegmentKindV3::Use {
                order: None,
                attenuation_db: None,
                lines: vec![line.clone()],
                performance_lines: vec![],
                note: Some("最終完全テイク自動採用案".into()),
            },
        ));
    }
    for &(line, _) in &adopted {
        for &Take { range, .. } in takes[line.as_str()].iter().rev().skip(1) {
            if !issued(&edges, range)
                || crosses_marker(&plan.marker_points, range)
                || !claim(range)?
            {
                continue;
            }
            readings.push((line, range, "retake_ctc"));
            pieces.push((
                range,
                SegmentKindV3::Drop {
                    reason: DropReasonV3::Retake,
                    content: None,
                    heard: None,
                    replaced_by: Some(line.clone()),
                    in_place: false,
                    lines: vec![line.clone()],
                    performance_lines: vec![],
                    note: Some("最終テイクで置換された先行テイク".into()),
                },
            ));
        }
    }
    let mut evidenced: BTreeSet<Id> = BTreeSet::new();
    for (&span, &class) in cached {
        let range = source_range(source, span)?;
        let Some(kind) = heard_kind(class) else {
            continue;
        };
        if issued(&edges, range) && claim(range)? {
            evidenced.insert(draft_id(span)?);
            pieces.push((range, kind));
        }
    }
    let extent = SourceRange::from_values(clock, 0, end).or_invalid()?;
    let full = DisjointSpans::new(clock, vec![extent]).or_invalid()?;
    pieces.extend(quiet_waits(
        &full.difference(&occupied).or_invalid()?,
        envelope,
        &plan.evidence.audible_spans,
        &edges.keys().copied().collect(),
    )?);

    let raw_segments = draft_segments(end, &edges, pieces, &BTreeSet::new())?;
    let segments_before_merge = raw_segments.len();
    let mut segments = coalesce_segments(raw_segments, &evidenced, slots)?;
    let segments_after_merge = segments.len();

    let uses: BTreeMap<Id, Id> = segments
        .iter()
        .filter_map(|seg| match &seg.kind {
            SegmentKindV3::Use { lines, .. } => Some((lines, &seg.id)),
            _ => None,
        })
        .flat_map(|(lines, segment)| {
            lines
                .iter()
                .map(move |line| (line.clone(), segment.clone()))
        })
        .collect();
    let mut retake_drops = 0usize;
    let mut unreviewed_segments = 0usize;
    for seg in &mut segments {
        match &mut seg.kind {
            SegmentKindV3::Drop {
                reason: DropReasonV3::Retake,
                replaced_by,
                ..
            } => {
                retake_drops += 1;
                if let Some(segment) = replaced_by.as_ref().and_then(|line| uses.get(line)) {
                    *replaced_by = Some(segment.clone());
                }
            }
            SegmentKindV3::Unreviewed { .. } => unreviewed_segments += 1,
            _ => {}
        }
    }
    let allocations = adopted
        .iter()
        .map(|&(line, range)| {
            Ok(SegmentAllocation {
                segment: uses
                    .get(line)
                    .cloned()
                    .ok_or_else(|| invalid("採用した台詞の区間がありません"))?,
                utterance_id: line.clone(),
                source: range,
            })
        })
        .collect::<io::Result<_>>()?;

    let ledger = EditLedgerV3::new(
        source.clone(),
        archive.marker.clone(),
        plan.draft.boundaries().clone(),
        segments,
        vec![],
    )
    .or_invalid()?;
    let annotations = readings
        .into_iter()
        .filter_map(|(line, range, kind)| {
            let (segment, _) = ledger
                .resolved_segments()
                .find(|(_, held)| held.contains(range).unwrap_or(false))?;
            Some(SegmentAnnotationV3 {
                line_id: line.clone(),
                segment_id: segment.id.clone(),
                source_frames: frames(range),
                kind: Some(kind.into()),
            })
        })
        .collect();

    Ok(Proposal {
        ledger: ledger.with_annotations(annotations).or_invalid()?,
        allocations,
        segments_before_merge,
        segments_after_merge,
        adopted_lines: adopted
            .iter()
            .map(|(line, _)| line.as_str().to_owned())
            .collect(),
        unadopted_lines: unadopted,
        retake_drops,
        unreviewed_segments,
    })
}

fn push_unique(target: &mut Vec<Id>, items: Vec<Id>) {
    for item in items {
        if !target.contains(&item) {
            target.push(item);
        }
    }
}

fn coalesce_segments(
    segments: Vec<SegmentV3>,
    evidenced: &BTreeSet<Id>,
    slots: Option<&BTreeMap<Id, usize>>,
) -> io::Result<Vec<SegmentV3>> {
    let contiguous = |left: &[Id], right: &[Id]| {
        let (Some(slots), Some(left), Some(right)) = (slots, left.last(), right.first()) else {
            return true;
        };
        matches!((slots.get(left), slots.get(right)), (Some(a), Some(b)) if a.abs_diff(*b) <= 1)
    };
    let mut previous_evidenced = false;
    let mut merged: Vec<SegmentV3> = Vec::with_capacity(segments.len());
    for seg in segments {
        let bounded = evidenced.contains(&seg.id);
        let across_evidence = std::mem::replace(&mut previous_evidenced, bounded) || bounded;
        let can_merge = !across_evidence
            && match (merged.last(), &seg.kind) {
                (
                    Some(SegmentV3 {
                        kind:
                            SegmentKindV3::Use {
                                order: None,
                                attenuation_db: a,
                                lines: left,
                                ..
                            },
                        ..
                    }),
                    SegmentKindV3::Use {
                        order: None,
                        attenuation_db: b,
                        lines: right,
                        ..
                    },
                ) => a == b && contiguous(left, right),
                (
                    Some(SegmentV3 {
                        kind:
                            SegmentKindV3::Drop {
                                reason: r1,
                                content: c1,
                                heard: None,
                                replaced_by: rb1,
                                in_place: ip1,
                                performance_lines: p1,
                                ..
                            },
                        ..
                    }),
                    SegmentKindV3::Drop {
                        reason: r2,
                        content: c2,
                        heard: None,
                        replaced_by: rb2,
                        in_place: ip2,
                        performance_lines: p2,
                        ..
                    },
                ) => {
                    r1 == r2
                        && c1 == c2
                        && rb1 == rb2
                        && ip1 == ip2
                        && p1.is_empty()
                        && p2.is_empty()
                }
                (
                    Some(SegmentV3 {
                        kind: SegmentKindV3::Unreviewed { .. },
                        ..
                    }),
                    SegmentKindV3::Unreviewed { .. },
                ) => true,
                _ => false,
            };
        if can_merge {
            let last = merged.last_mut().expect("nonempty merged");
            last.end = seg.end;
            match (&mut last.kind, seg.kind) {
                (
                    SegmentKindV3::Use {
                        lines: l1,
                        performance_lines: p1,
                        ..
                    },
                    SegmentKindV3::Use {
                        lines: l2,
                        performance_lines: p2,
                        ..
                    },
                ) => {
                    push_unique(l1, l2);
                    push_unique(p1, p2);
                }
                (SegmentKindV3::Drop { lines: l1, .. }, SegmentKindV3::Drop { lines: l2, .. }) => {
                    push_unique(l1, l2);
                }
                _ => {}
            }
        } else {
            merged.push(seg);
        }
    }
    for (idx, seg) in merged.iter_mut().enumerate() {
        seg.id = id(format!("seg-{:04}", idx + 1))?;
    }
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::map::planning::recovery_tests::{archive, script};
    use otohane_plan::time::{Clock, SampleRate, Source};

    #[test]
    fn a_take_is_complete_only_when_both_ends_of_the_line_were_read() {
        let line = "はじめのことばをよみます";
        for (heard, expected) in [
            (line, true),
            ("はじめのことばよみます", true),
            ("はじめのことばを", false),
            ("ことばをよみます", false),
            ("じめのことばをよみます", false),
            ("はじめのことばをよみま", false),
            ("べつのはなし", false),
            ("", false),
        ] {
            assert_eq!(spoken_completely(line, heard), expected, "{heard}");
        }
        assert!(shares_reading(line, "はじめのこと"));
        assert!(!shares_reading(line, "はじ"));
    }

    #[test]
    fn a_refined_read_is_complete_only_when_its_recognized_text_is() {
        let line = "はじめのことばをよみます";
        let script = script(line);
        let last = |text: &str, verified: bool, indices: Vec<usize>| {
            let mut archive = archive(None);
            archive.asr[0].text = text.into();
            archive.asr[0].dialogue_id = None;
            archive.asr[0].raw_dialogue_id = None;
            archive.asr[0].position_verified = verified;
            archive.refined[0].asr_indices = indices;
            let takes = line_takes(&archive, &script).unwrap();
            takes["L2"].last().unwrap().complete
        };
        assert!(last(line, true, vec![0]));
        assert!(!last(line, false, vec![0]));
        assert!(!last(line, true, vec![]));
        assert!(!last(line, true, vec![0, 9]));
        for clipped in ["じめのことばをよみます", "はじめのことばをよみま"] {
            assert!(!last(clipped, true, vec![0]), "{clipped}");
        }
    }

    #[test]
    fn only_takes_that_every_script_ordering_keeps_are_adopted() {
        for (starts, expected) in [
            (&[10, 20, 30][..], &[true, true, true][..]),
            (&[10, 20, 5, 30, 40], &[true, true, false, true, true]),
            (&[30, 5], &[false, false]),
            (&[], &[]),
        ] {
            assert_eq!(in_script_order(starts), expected, "{starts:?}");
        }
    }

    #[test]
    fn segments_merge_neither_across_evidence_nor_across_another_speaker() {
        let clock = Clock::<Source>::new(7, SampleRate::new(48_000).unwrap()).unwrap();
        let edges: BTreeMap<i64, Id> = (0..=4)
            .map(|frame| (frame, Id::parse(format!("b{frame}")).unwrap()))
            .collect();
        let line = |name: &str| Id::parse(name.to_owned()).unwrap();
        let pieces = |kinds: Vec<SegmentKindV3>| {
            let pieces = kinds
                .into_iter()
                .zip(0..)
                .map(|(kind, at)| (SourceRange::from_values(clock, at, at + 1).unwrap(), kind))
                .collect();
            draft_segments(4, &edges, pieces, &BTreeSet::new()).unwrap()
        };
        let wait = SegmentKindV3::Drop {
            reason: DropReasonV3::Wait,
            content: None,
            heard: None,
            replaced_by: None,
            in_place: false,
            lines: vec![],
            performance_lines: vec![],
            note: None,
        };
        let waits = pieces(vec![wait; 4]);
        let evidenced = BTreeSet::from([draft_id([1, 2]).unwrap()]);
        for (evidenced, expected) in [(&BTreeSet::new(), 1), (&evidenced, 3)] {
            let merged = coalesce_segments(waits.clone(), evidenced, None).unwrap();
            assert_eq!(merged.len(), expected);
        }

        let uses = pieces(
            ["L1", "L2", "L3", "L4"]
                .map(|name| SegmentKindV3::Use {
                    order: None,
                    attenuation_db: None,
                    lines: vec![line(name)],
                    performance_lines: vec![],
                    note: None,
                })
                .into(),
        );
        let slots = BTreeMap::from([
            (line("L1"), 0),
            (line("L2"), 1),
            (line("L3"), 3),
            (line("L4"), 4),
        ]);
        for (slots, expected) in [(None, 1), (Some(&slots), 2)] {
            let merged = coalesce_segments(uses.clone(), &BTreeSet::new(), slots).unwrap();
            assert_eq!(merged.len(), expected);
        }
    }

    #[test]
    fn only_a_minority_prefix_far_before_unbound_speech_is_isolated() {
        let mut archive = archive(None);
        let clock = archive.source.clock();
        let seconds = |start: i64, end: i64| {
            SourceRange::from_values(clock, start * 48_000, end * 48_000).unwrap()
        };
        archive.asr[0].range = seconds(30, 31);
        let mut script = script("台詞");
        let ids = ["L1", "L2", "L3"].map(|name| Id::parse(name.to_owned()).unwrap());
        script.lines = ids
            .iter()
            .map(|id| otohane_io::script::Line {
                id: id.as_str().into(),
                line_number: 1,
                kind: LineKind::Dialogue("台詞".into()),
            })
            .collect();
        let near = [
            (&ids[0], seconds(0, 1)),
            (&ids[1], seconds(60, 61)),
            (&ids[2], seconds(62, 63)),
        ];
        let mut far = near;
        far[1].1 = seconds(61, 62);
        let unbound = BTreeMap::new();
        let bound = BTreeMap::from([(
            "L1".to_owned(),
            vec![Take {
                range: seconds(30, 31),
                complete: false,
            }],
        )]);
        for (adopted, takes, expected) in [
            (&far[..], &unbound, 1),
            (&far[..2], &unbound, 0),
            (&near[..], &unbound, 0),
            (&far[..], &bound, 0),
        ] {
            assert_eq!(isolated_prefix(adopted, &archive, &script, takes), expected);
        }
        script.lines[0].kind = LineKind::Performance("動作".into());
        assert_eq!(isolated_prefix(&far, &archive, &script, &unbound), 0);
    }
}
