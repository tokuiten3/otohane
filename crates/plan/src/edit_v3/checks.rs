use super::{
    non_lexical_drops, segment_at, DropContent, DropReasonV3, EditLedgerV3, LoudSpliceEvidence,
    SeAnchorV3, SegmentKindV3, SpliceEdge,
};
use crate::{
    decisions::Id,
    interval::{DisjointSpans, SourceRange},
    time::{Clock, Source, SourceFrame},
};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone)]
pub struct CheckEvidence {
    pub dialogue_lines: Vec<Id>,
    pub dialogue_ranges: BTreeMap<Id, Vec<SourceRange>>,
    pub performance_lines: Vec<Id>,
    pub script_lines: Vec<ScriptLineCheck>,
    pub audible_spans: DisjointSpans<Source>,
    pub non_quiet_drop_segments: BTreeSet<Id>,
    pub loud_splice_edges: BTreeMap<i64, LoudSpliceEvidence>,
    pub marker_points: Vec<SourceFrame>,
    pub known_clips: Option<BTreeMap<String, Vec<SourceRange>>>,
    pub drop_proofs: BTreeMap<Id, DropProof>,
}

/// What independently proves that a drop was listened to. The ledger text and its map clips never do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DropProof {
    LogVerified,
    OwnerConfirmed,
    Unresolved,
}

impl DropProof {
    pub fn is_confirmed(self) -> bool {
        self != Self::Unresolved
    }
}

#[derive(Debug, Clone)]
pub struct ScriptLineCheck {
    pub id: Id,
    pub non_lexical: bool,
    pub adjacent_se_keys: BTreeSet<Id>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NonLexicalDrop {
    pub line_id: Id,
    pub segment_id: Id,
    pub source_range: SourceRange,
    pub se_anchor_ids: Vec<Id>,
    pub reason: DropReasonV3,
    pub source_audible: bool,
    pub non_quiet: bool,
    pub verified_non_performance: bool,
    pub claimed_silence: bool,
}

impl NonLexicalDrop {
    pub fn is_blocking(&self) -> bool {
        self.is_blocking_at_level(self.non_quiet)
    }

    pub fn is_blocking_at_level(&self, non_quiet: bool) -> bool {
        self.reason.is_wait_or_noise()
            && (!self.verified_non_performance || (non_quiet && self.claimed_silence))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PerformanceAttribution {
    Use(Id),
    Drop(Id),
    Unassigned,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckFinding {
    Unreviewed {
        segment_id: Id,
    },
    OrphanShortUse {
        segment_id: Id,
        range: SourceRange,
    },
    UnknownDialogueLine {
        line_id: Id,
        segment_id: Option<Id>,
    },
    DialogueLineOutsideUse {
        line_id: Id,
        segment_id: Id,
    },
    MissingDialogueLine {
        line_id: Id,
    },
    DuplicateDialogueLine {
        line_id: Id,
        count: usize,
    },
    MissingOmittedLineNote {
        line_id: Id,
    },
    UnknownPerformanceLine {
        line_id: Id,
        segment_id: Id,
    },
    UnassignedPerformanceLine {
        line_id: Id,
    },
    ConflictingPerformanceLine {
        line_id: Id,
        first: PerformanceAttribution,
        other: PerformanceAttribution,
    },
    MissingHeard {
        segment_id: Id,
    },
    InvalidHeardReference {
        segment_id: Id,
        heard: String,
    },
    InadequateHeardClip {
        segment_id: Id,
        heard: String,
        expected_short_clips: Vec<String>,
    },
    UnverifiedHeard {
        segment_id: Id,
        heard: String,
    },
    MissingDropContent {
        segment_id: Id,
    },
    PerformanceDroppedAsWaitOrNoise {
        segment_id: Id,
    },
    UniquePerformance {
        segment_id: Id,
        replaced_by: Option<Id>,
    },
    NonLexicalLineAdjacentDrop(NonLexicalDrop),
    MissingPerformanceDropNote {
        segment_id: Id,
    },
    MissingDirectorCutNote {
        segment_id: Id,
    },
    AudibleSpansClockMismatch,
    DialogueRangeClockMismatch {
        line_id: Id,
        range: SourceRange,
    },
    SpliceEvidenceClockMismatch {
        boundary_id: Id,
        point: SourceFrame,
    },
    MarkerPointClockMismatch {
        point: SourceFrame,
    },
    MarkerInsideUse {
        segment_id: Id,
        point: SourceFrame,
    },
    SeAnchorInsideDrop {
        anchor: SeAnchorV3,
        nearest_retained_boundary: Option<Id>,
    },
    LoudSpliceEdge {
        edge: SpliceEdge,
        acoustics: LoudSpliceEvidence,
    },
}

impl CheckFinding {
    pub fn is_blocking(&self) -> bool {
        match self {
            Self::MarkerInsideUse { .. }
            | Self::OrphanShortUse { .. }
            | Self::LoudSpliceEdge { .. } => false,
            Self::NonLexicalLineAdjacentDrop(drop) => drop.is_blocking(),
            _ => true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckReport {
    pub findings: Vec<CheckFinding>,
    pub performance_attributions: BTreeMap<Id, PerformanceAttribution>,
    pub non_lexical_drops: Vec<NonLexicalDrop>,
}

impl CheckReport {
    pub fn is_blocking(&self) -> bool {
        self.findings.iter().any(CheckFinding::is_blocking)
    }
}

fn clip_coverage(
    clips: &BTreeMap<String, Vec<SourceRange>>,
    clock: Clock<Source>,
) -> BTreeMap<&str, DisjointSpans<Source>> {
    clips
        .iter()
        .map(|(id, ranges)| {
            let ranges = ranges
                .iter()
                .copied()
                .filter(|range| range.clock() == clock)
                .collect();
            let spans = DisjointSpans::covering(clock, ranges).expect("matching source clocks");
            (id.as_str(), spans)
        })
        .collect()
}

pub fn check_ledger(ledger: &EditLedgerV3, evidence: &CheckEvidence) -> CheckReport {
    use CheckFinding::*;
    let clock = ledger.binding.clock();
    let mut dialogue: BTreeMap<_, usize> =
        evidence.dialogue_lines.iter().map(|id| (id, 0)).collect();
    let mut report = CheckReport {
        findings: Vec::new(),
        performance_attributions: evidence
            .performance_lines
            .iter()
            .map(|id| (id.clone(), PerformanceAttribution::Unassigned))
            .collect(),
        non_lexical_drops: non_lexical_drops(ledger, evidence),
    };
    let audible_clock_matches = evidence.audible_spans.clock() == clock;
    if !audible_clock_matches {
        report.findings.push(AudibleSpansClockMismatch);
    }
    for (line_id, ranges) in &evidence.dialogue_ranges {
        for &range in ranges.iter().filter(|range| range.clock() != clock) {
            report.findings.push(DialogueRangeClockMismatch {
                line_id: line_id.clone(),
                range,
            });
        }
    }
    let mut retained_boundaries = Vec::new();
    let mut performance_drops = BTreeMap::new();
    let optional_performances: BTreeSet<_> = evidence
        .script_lines
        .iter()
        .filter(|line| line.non_lexical && !dialogue.contains_key(&line.id))
        .map(|line| &line.id)
        .collect();
    let segments = ledger.segments();
    let short_use_limit = (i64::from(clock.rate().hz()) * 3 + 1) / 2;
    let clips = evidence
        .known_clips
        .as_ref()
        .map(|clips| clip_coverage(clips, clock));
    let clip_reaches = |heard: &Id, range| {
        clips.as_ref().is_none_or(|clips| {
            clips
                .get(heard.as_str())
                .is_some_and(|spans| spans.intersects(range) == Ok(true))
        })
    };
    let heard_lines: BTreeMap<(&Id, &Id), &Id> = ledger
        .heard_lines()
        .iter()
        .map(|entry| ((&entry.line_id, &entry.segment_id), &entry.heard))
        .collect();
    let use_ranges: BTreeMap<&Id, SourceRange> = ledger
        .resolved_segments()
        .filter(|(segment, _)| matches!(segment.kind, SegmentKindV3::Use { .. }))
        .map(|(segment, range)| (&segment.id, range))
        .collect();
    for entry in ledger.heard_lines() {
        if let Some(&range) = use_ranges.get(&entry.segment_id) {
            if !clip_reaches(&entry.heard, range) {
                report.findings.push(InvalidHeardReference {
                    segment_id: entry.segment_id.clone(),
                    heard: entry.heard.as_str().into(),
                });
            }
        }
    }
    let short_clips: Vec<_> = clips
        .iter()
        .flatten()
        .filter(|(id, _)| id.starts_with("short-"))
        .collect();
    let mut use_segments: BTreeMap<&Id, (&[Id], &[Id])> = BTreeMap::new();
    let mut adopted_lines: BTreeSet<&Id> = BTreeSet::new();
    for segment in segments {
        if let SegmentKindV3::Use {
            lines,
            performance_lines,
            ..
        } = &segment.kind
        {
            use_segments.insert(
                &segment.id,
                (lines.as_slice(), performance_lines.as_slice()),
            );
            adopted_lines.extend(lines.iter());
            adopted_lines.extend(performance_lines.iter());
        }
    }
    for (index, (segment, range)) in ledger.resolved_segments().enumerate() {
        let segment_id = || segment.id.clone();
        let (lines, performance_lines, attribution) = match &segment.kind {
            SegmentKindV3::Unreviewed { .. } => {
                report.findings.push(Unreviewed {
                    segment_id: segment_id(),
                });
                continue;
            }
            SegmentKindV3::Use {
                lines,
                performance_lines,
                ..
            } => {
                if range.len() < short_use_limit
                    && lines.is_empty()
                    && performance_lines.is_empty()
                    && index > 0
                    && index + 1 < segments.len()
                    && matches!(segments[index - 1].kind, SegmentKindV3::Drop { .. })
                    && matches!(segments[index + 1].kind, SegmentKindV3::Drop { .. })
                {
                    report.findings.push(OrphanShortUse {
                        segment_id: segment_id(),
                        range,
                    });
                }
                retained_boundaries.extend([
                    (range.start().value(), &segment.start),
                    (range.end().value(), &segment.end),
                ]);
                (
                    lines,
                    performance_lines,
                    PerformanceAttribution::Use(segment_id()),
                )
            }
            SegmentKindV3::Drop {
                lines,
                performance_lines,
                heard,
                replaced_by,
                note,
                reason,
                content,
                ..
            } => {
                let audible = audible_clock_matches
                    && evidence
                        .audible_spans
                        .intersects(range)
                        .expect("matching source clocks");
                let needs_heard = audible
                    || !performance_lines.is_empty()
                    || short_clips
                        .iter()
                        .any(|(_, spans)| spans.intersects(range) == Ok(true));
                let proof = evidence.drop_proofs.get(&segment.id).copied();
                let confirmed = proof.is_some_and(DropProof::is_confirmed);
                let drop_clip = heard
                    .as_ref()
                    .map(Id::as_str)
                    .filter(|heard| ledger.is_drop_clip(index, heard));
                let needs_proof =
                    needs_heard || drop_clip.is_some() || proof == Some(DropProof::Unresolved);
                if needs_proof && !confirmed {
                    report.findings.push(match heard {
                        Some(heard) => UnverifiedHeard {
                            segment_id: segment_id(),
                            heard: heard.as_str().into(),
                        },
                        None => MissingHeard {
                            segment_id: segment_id(),
                        },
                    });
                }
                if let (Some(clips), Some(heard)) = (&clips, heard) {
                    let heard = heard.as_str();
                    let covers_drop = drop_clip.is_some()
                        || clips
                            .get(heard)
                            .is_some_and(|spans| spans.contains(range) == Ok(true));
                    if !covers_drop {
                        report.findings.push(InvalidHeardReference {
                            segment_id: segment_id(),
                            heard: heard.into(),
                        });
                    }
                    if needs_heard && (heard.starts_with("chapter-") || heard.starts_with("take-"))
                    {
                        report.findings.push(InadequateHeardClip {
                            segment_id: segment_id(),
                            heard: heard.into(),
                            expected_short_clips: short_clips
                                .iter()
                                .filter(|(_, spans)| spans.contains(range) == Ok(true))
                                .map(|(id, _)| id.to_string())
                                .collect(),
                        });
                    }
                }
                if needs_heard && content.is_none() {
                    report.findings.push(MissingDropContent {
                        segment_id: segment_id(),
                    });
                }
                if reason.is_wait_or_noise() && *content == Some(DropContent::Performance) {
                    report.findings.push(PerformanceDroppedAsWaitOrNoise {
                        segment_id: segment_id(),
                    });
                }
                if !performance_lines.is_empty()
                    && note.as_ref().is_none_or(|note| note.trim().is_empty())
                {
                    report.findings.push(MissingPerformanceDropNote {
                        segment_id: segment_id(),
                    });
                }
                if *reason == DropReasonV3::DirectorCut
                    && note.as_ref().is_none_or(|note| note.trim().is_empty())
                {
                    report.findings.push(MissingDirectorCutNote {
                        segment_id: segment_id(),
                    });
                }
                let performed = *content == Some(DropContent::Performance);
                let owner_director_cut = *reason == DropReasonV3::DirectorCut
                    && proof == Some(DropProof::OwnerConfirmed)
                    && replaced_by.is_none();
                let replaced = replaced_by.as_ref().is_some_and(|target| {
                    let adopted = use_segments.get(target).or_else(|| {
                        use_segments.values().find(|(lines, performances)| {
                            lines.contains(target) || performances.contains(target)
                        })
                    });
                    let spoken_here = |line: &Id| {
                        evidence.dialogue_ranges.get(line).is_some_and(|readings| {
                            readings
                                .iter()
                                .any(|reading| reading.intersects(range) == Ok(true))
                        })
                    };
                    let tagged = !lines.is_empty() && lines.iter().all(spoken_here);
                    *reason == DropReasonV3::Retake
                        && (tagged || !performed || proof == Some(DropProof::OwnerConfirmed))
                        && adopted.is_some_and(|(use_lines, use_performances)| {
                            lines.iter().all(|line| use_lines.contains(line))
                                && performance_lines
                                    .iter()
                                    .all(|line| use_performances.contains(line))
                        })
                });
                let unadopted_retake = *reason == DropReasonV3::Retake
                    && lines.iter().any(|line| !adopted_lines.contains(line));
                let unexplained = performed && !reason.is_wait_or_noise();
                if !replaced
                    && !owner_director_cut
                    && (replaced_by.is_some()
                        || unexplained
                        || unadopted_retake
                        || *reason == DropReasonV3::DirectorCut)
                {
                    report.findings.push(UniquePerformance {
                        segment_id: segment_id(),
                        replaced_by: replaced_by.clone(),
                    });
                }
                (
                    lines,
                    performance_lines,
                    PerformanceAttribution::Drop(segment_id()),
                )
            }
        };
        for line in lines {
            match dialogue.get_mut(line) {
                Some(count) if matches!(attribution, PerformanceAttribution::Use(_)) => {
                    *count += 1;
                    if evidence.dialogue_ranges.get(line).is_some_and(|readings| {
                        let mut same_clock = readings
                            .iter()
                            .filter(|reading| reading.clock() == clock)
                            .peekable();
                        same_clock.peek().is_some()
                            && !same_clock.any(|reading| reading.intersects(range) == Ok(true))
                    }) {
                        let heard_verified = heard_lines
                            .get(&(line, &segment.id))
                            .is_some_and(|heard| clip_reaches(heard, range));
                        if !heard_verified {
                            report.findings.push(DialogueLineOutsideUse {
                                line_id: line.clone(),
                                segment_id: segment_id(),
                            });
                        }
                    }
                }
                Some(_) => (),
                None => report.findings.push(UnknownDialogueLine {
                    line_id: line.clone(),
                    segment_id: Some(segment_id()),
                }),
            }
        }
        for line in performance_lines.iter().collect::<BTreeSet<_>>() {
            use PerformanceAttribution::{Drop, Unassigned, Use};
            if optional_performances.contains(line) {
                report
                    .performance_attributions
                    .entry(line.clone())
                    .or_insert(Unassigned);
            }
            let Some(first) = report.performance_attributions.get_mut(line) else {
                report.findings.push(UnknownPerformanceLine {
                    line_id: line.clone(),
                    segment_id: segment_id(),
                });
                continue;
            };
            if let Drop(_) = attribution {
                let first_drop = *performance_drops.entry(line).or_insert(&segment.id);
                if first_drop != &segment.id {
                    report.findings.push(ConflictingPerformanceLine {
                        line_id: line.clone(),
                        first: Drop(first_drop.clone()),
                        other: attribution.clone(),
                    });
                }
            }
            match (first, &attribution) {
                (first @ Unassigned, _) | (first @ Drop(_), Use(_)) => {
                    *first = attribution.clone();
                }
                (first @ Use(_), Use(_)) => report.findings.push(ConflictingPerformanceLine {
                    line_id: line.clone(),
                    first: first.clone(),
                    other: attribution.clone(),
                }),
                _ => (),
            }
        }
    }
    for omission in ledger.omitted_lines() {
        let line_id = &omission.line_id;
        if omission.note.trim().is_empty() {
            report.findings.push(MissingOmittedLineNote {
                line_id: line_id.clone(),
            });
        }
        match dialogue.get_mut(line_id) {
            Some(count) => *count += 1,
            None => report.findings.push(UnknownDialogueLine {
                line_id: line_id.clone(),
                segment_id: None,
            }),
        }
    }
    for (line, count) in dialogue {
        match count {
            0 => report.findings.push(MissingDialogueLine {
                line_id: line.clone(),
            }),
            1 => (),
            _ => report.findings.push(DuplicateDialogueLine {
                line_id: line.clone(),
                count,
            }),
        }
    }
    for (line, attribution) in &report.performance_attributions {
        if *attribution == PerformanceAttribution::Unassigned {
            report.findings.push(UnassignedPerformanceLine {
                line_id: line.clone(),
            });
        }
    }
    for &point in &evidence.marker_points {
        if point.clock() != clock {
            report.findings.push(MarkerPointClockMismatch { point });
            continue;
        }
        let index = segment_at(ledger, point.value());
        if let Some(segment) = ledger.segments.get(index) {
            if matches!(segment.kind, SegmentKindV3::Use { .. })
                && ledger.ranges[index].start().value() < point.value()
            {
                report.findings.push(MarkerInsideUse {
                    segment_id: segment.id.clone(),
                    point,
                });
            }
        }
    }
    for anchor in &ledger.se_anchors {
        let frame = ledger.boundaries.points[&anchor.boundary_id].frame.value();
        if ledger.retained_anchor(anchor).is_none() {
            let nearest_retained_boundary = retained_boundaries
                .iter()
                .map(|&(edge, id)| (frame.abs_diff(edge), edge, id))
                .min()
                .map(|(_, _, id)| id.clone());
            report.findings.push(SeAnchorInsideDrop {
                anchor: anchor.clone(),
                nearest_retained_boundary,
            });
        }
    }
    report.findings.extend(
        report
            .non_lexical_drops
            .iter()
            .filter(|drop| {
                !drop.claimed_silence || drop.is_blocking() || drop.reason == DropReasonV3::Retake
            })
            .cloned()
            .map(NonLexicalLineAdjacentDrop),
    );
    for edge in ledger.splice_edges() {
        let frame = edge.boundary.frame.value();
        let Some(acoustics) = evidence.loud_splice_edges.get(&frame) else {
            continue;
        };
        if acoustics.point.clock() != clock {
            report.findings.push(SpliceEvidenceClockMismatch {
                boundary_id: edge.boundary.id.clone(),
                point: acoustics.point,
            });
            continue;
        }
        if acoustics.point != edge.boundary.frame {
            continue;
        }
        report.findings.push(LoudSpliceEdge {
            edge,
            acoustics: acoustics.clone(),
        });
    }
    report
}
