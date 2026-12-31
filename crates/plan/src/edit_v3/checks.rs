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

impl CheckEvidence {
    pub(super) fn require_clock(&self, clock: Clock<Source>) -> crate::Result<()> {
        let mut ranges = self
            .dialogue_ranges
            .values()
            .chain(self.known_clips.iter().flat_map(|clips| clips.values()))
            .flatten();
        if self.audible_spans.clock() != clock
            || ranges.any(|range| range.clock() != clock)
            || self
                .marker_points
                .iter()
                .any(|point| point.clock() != clock)
            || self
                .loud_splice_edges
                .values()
                .any(|edge| edge.point.clock() != clock)
        {
            return Err(crate::Error::ClockMismatch);
        }
        Ok(())
    }
}

impl SegmentKindV3 {
    pub(super) fn is_use(&self) -> bool {
        matches!(self, Self::Use { .. })
    }
    fn is_drop(&self) -> bool {
        matches!(self, Self::Drop { .. })
    }
    pub(super) fn attributed_lines(&self) -> Option<(&[Id], &[Id])> {
        match self {
            Self::Use {
                lines,
                performance_lines,
                ..
            }
            | Self::Drop {
                lines,
                performance_lines,
                ..
            } => Some((lines, performance_lines)),
            Self::Unreviewed { .. } => None,
        }
    }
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
        heard: Id,
    },
    InadequateHeardClip {
        segment_id: Id,
        heard: Id,
        expected_short_clips: Vec<String>,
    },
    UnverifiedHeard {
        segment_id: Id,
        heard: Id,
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

type Clips<'a> = BTreeMap<&'a str, DisjointSpans<Source>>;
fn clip_coverage(
    clips: &BTreeMap<String, Vec<SourceRange>>,
    clock: Clock<Source>,
) -> crate::Result<Clips<'_>> {
    clips
        .iter()
        .map(|(id, ranges)| Ok((id.as_str(), DisjointSpans::covering(clock, ranges.clone())?)))
        .collect()
}
struct RetainedUses<'a> {
    by_segment: BTreeMap<&'a Id, (&'a [Id], &'a [Id])>,
    adopted: BTreeSet<&'a Id>,
}
impl<'a> RetainedUses<'a> {
    fn new(ledger: &'a EditLedgerV3) -> Self {
        let mut by_segment = BTreeMap::new();
        let mut adopted = BTreeSet::new();
        for segment in ledger.segments().iter().filter(|s| s.kind.is_use()) {
            if let Some((lines, performances)) = segment.kind.attributed_lines() {
                by_segment.insert(&segment.id, (lines, performances));
                adopted.extend(lines.iter().chain(performances));
            }
        }
        Self {
            by_segment,
            adopted,
        }
    }
}

fn clip_reaches(clips: Option<&Clips<'_>>, heard: &Id, range: SourceRange) -> bool {
    clips.is_none_or(|clips| {
        clips
            .get(heard.as_str())
            .is_some_and(|spans| spans.intersects(range) == Ok(true))
    })
}

fn check_heard_lines(ledger: &EditLedgerV3, clips: Option<&Clips<'_>>) -> Vec<CheckFinding> {
    use CheckFinding::*;
    let mut findings = Vec::new();
    let use_ranges: BTreeMap<&Id, SourceRange> = ledger
        .resolved_segments()
        .filter(|(segment, _)| segment.kind.is_use())
        .map(|(segment, range)| (&segment.id, range))
        .collect();
    for entry in ledger.heard_lines() {
        if let Some(&range) = use_ranges.get(&entry.segment_id) {
            if !clip_reaches(clips, &entry.heard, range) {
                findings.push(InvalidHeardReference {
                    segment_id: entry.segment_id.clone(),
                    heard: entry.heard.clone(),
                });
            }
        }
    }

    findings
}
fn check_marker_points(ledger: &EditLedgerV3, points: &[SourceFrame]) -> Vec<CheckFinding> {
    use CheckFinding::*;
    let mut findings = Vec::new();
    for &point in points {
        let index = segment_at(ledger, point.value());
        if let Some(segment) = ledger.segments.get(index) {
            if segment.kind.is_use() && ledger.ranges[index].start().value() < point.value() {
                findings.push(MarkerInsideUse {
                    segment_id: segment.id.clone(),
                    point,
                });
            }
        }
    }

    findings
}
fn check_se_anchors(ledger: &EditLedgerV3) -> Vec<CheckFinding> {
    use CheckFinding::*;
    let mut findings = Vec::new();
    let retained_boundaries: Vec<_> = ledger
        .resolved_segments()
        .filter(|(segment, _)| segment.kind.is_use())
        .flat_map(|(segment, range)| {
            [
                (range.start().value(), &segment.start),
                (range.end().value(), &segment.end),
            ]
        })
        .collect();
    for anchor in &ledger.se_anchors {
        let frame = ledger.boundaries.points[&anchor.boundary_id].frame.value();
        if ledger.retained_anchor(anchor).is_none() {
            let nearest_retained_boundary = retained_boundaries
                .iter()
                .map(|&(edge, id)| (frame.abs_diff(edge), edge, id))
                .min()
                .map(|(_, _, id)| id.clone());
            findings.push(SeAnchorInsideDrop {
                anchor: anchor.clone(),
                nearest_retained_boundary,
            });
        }
    }

    findings
}
fn check_loud_splices(
    ledger: &EditLedgerV3,
    edges: &BTreeMap<i64, LoudSpliceEvidence>,
) -> Vec<CheckFinding> {
    use CheckFinding::*;
    let mut findings = Vec::new();
    for edge in ledger.splice_edges() {
        let frame = edge.boundary.frame.value();
        let Some(acoustics) = edges.get(&frame) else {
            continue;
        };
        if acoustics.point != edge.boundary.frame {
            continue;
        }
        findings.push(LoudSpliceEdge {
            edge,
            acoustics: acoustics.clone(),
        });
    }

    findings
}
fn check_drop(
    ledger: &EditLedgerV3,
    evidence: &CheckEvidence,
    index: usize,
    range: SourceRange,
    retained: &RetainedUses<'_>,
    clips: Option<&Clips<'_>>,
    short_clips: &[(&&str, &DisjointSpans<Source>)],
) -> crate::Result<Vec<CheckFinding>> {
    use CheckFinding::*;
    let mut findings = Vec::new();
    let segment = &ledger.segments()[index];
    let segment_id = || segment.id.clone();
    let SegmentKindV3::Drop {
        lines,
        performance_lines,
        heard,
        replaced_by,
        note,
        reason,
        content,
        ..
    } = &segment.kind
    else {
        return Ok(findings);
    };
    let audible = evidence.audible_spans.intersects(range)?;
    let note_missing = note.as_ref().is_none_or(|note| note.trim().is_empty());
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
    let needs_proof = needs_heard || drop_clip.is_some() || proof == Some(DropProof::Unresolved);
    if needs_proof && !confirmed {
        findings.push(match heard {
            Some(heard) => UnverifiedHeard {
                segment_id: segment_id(),
                heard: heard.clone(),
            },
            None => MissingHeard {
                segment_id: segment_id(),
            },
        });
    }
    if let (Some(clips), Some(heard)) = (clips, heard) {
        let name = heard.as_str();
        let covers_drop = drop_clip.is_some()
            || clips
                .get(name)
                .is_some_and(|spans| spans.contains(range) == Ok(true));
        if !covers_drop {
            findings.push(InvalidHeardReference {
                segment_id: segment_id(),
                heard: heard.clone(),
            });
        }
        if needs_heard && (name.starts_with("chapter-") || name.starts_with("take-")) {
            findings.push(InadequateHeardClip {
                segment_id: segment_id(),
                heard: heard.clone(),
                expected_short_clips: short_clips
                    .iter()
                    .filter(|(_, spans)| spans.contains(range) == Ok(true))
                    .map(|(id, _)| id.to_string())
                    .collect(),
            });
        }
    }
    if needs_heard && content.is_none() {
        findings.push(MissingDropContent {
            segment_id: segment_id(),
        });
    }
    if reason.is_wait_or_noise() && *content == Some(DropContent::Performance) {
        findings.push(PerformanceDroppedAsWaitOrNoise {
            segment_id: segment_id(),
        });
    }
    if !performance_lines.is_empty() && note_missing {
        findings.push(MissingPerformanceDropNote {
            segment_id: segment_id(),
        });
    }
    if *reason == DropReasonV3::DirectorCut && note_missing {
        findings.push(MissingDirectorCutNote {
            segment_id: segment_id(),
        });
    }
    let performed = *content == Some(DropContent::Performance);
    let owner_director_cut = *reason == DropReasonV3::DirectorCut
        && proof == Some(DropProof::OwnerConfirmed)
        && replaced_by.is_none();
    let replaced = replaced_by.as_ref().is_some_and(|target| {
        let adopted = retained.by_segment.get(target).or_else(|| {
            retained.by_segment.values().find(|(lines, performances)| {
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
        && lines.iter().any(|line| !retained.adopted.contains(line));
    let unexplained = performed && !reason.is_wait_or_noise();
    if !replaced
        && !owner_director_cut
        && (replaced_by.is_some()
            || unexplained
            || unadopted_retake
            || *reason == DropReasonV3::DirectorCut)
    {
        findings.push(UniquePerformance {
            segment_id: segment_id(),
            replaced_by: replaced_by.clone(),
        });
    }

    Ok(findings)
}
pub fn check_ledger(ledger: &EditLedgerV3, evidence: &CheckEvidence) -> crate::Result<CheckReport> {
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
        non_lexical_drops: non_lexical_drops(ledger, evidence)?,
    };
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
        .map(|clips| clip_coverage(clips, clock))
        .transpose()?;
    let heard_lines: BTreeMap<(&Id, &Id), &Id> = ledger
        .heard_lines()
        .iter()
        .map(|entry| ((&entry.line_id, &entry.segment_id), &entry.heard))
        .collect();
    report
        .findings
        .extend(check_heard_lines(ledger, clips.as_ref()));
    let short_clips: Vec<_> = clips
        .iter()
        .flatten()
        .filter(|(id, _)| id.starts_with("short-"))
        .collect();
    let retained = RetainedUses::new(ledger);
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
                    && segments[index - 1].kind.is_drop()
                    && segments[index + 1].kind.is_drop()
                {
                    report.findings.push(OrphanShortUse {
                        segment_id: segment_id(),
                        range,
                    });
                }
                (
                    lines,
                    performance_lines,
                    PerformanceAttribution::Use(segment_id()),
                )
            }
            SegmentKindV3::Drop {
                lines,
                performance_lines,
                ..
            } => {
                report.findings.extend(check_drop(
                    ledger,
                    evidence,
                    index,
                    range,
                    &retained,
                    clips.as_ref(),
                    &short_clips,
                )?);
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
                        !readings.is_empty()
                            && !readings
                                .iter()
                                .any(|reading| reading.intersects(range) == Ok(true))
                    }) {
                        let heard_verified = heard_lines
                            .get(&(line, &segment.id))
                            .is_some_and(|heard| clip_reaches(clips.as_ref(), heard, range));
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
    report
        .findings
        .extend(check_marker_points(ledger, &evidence.marker_points));
    report.findings.extend(check_se_anchors(ledger));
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
    report
        .findings
        .extend(check_loud_splices(ledger, &evidence.loud_splice_edges));
    Ok(report)
}
