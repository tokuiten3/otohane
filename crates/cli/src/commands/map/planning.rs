use crate::commands::util::InvalidResultExt;
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::script::{LineKind, Script};
use otohane_perception::dialogue::kana::fold_text;
use otohane_plan::{
    decisions::{DiscoveryGroupKindInput, Id},
    edit_v3::{
        check_ledger, BoundaryCatalog, BoundaryOrigin, BoundaryPoint, CheckEvidence, CheckFinding,
        DropContent, DropReasonV3, EditLedgerV3, SegmentAnnotationV3, SegmentKindV3, SegmentV3,
    },
    edit_v4::SegmentAllocation,
    interval::{DisjointSpans, SourceRange},
    time::Source,
};
use serde::{Deserialize, Serialize};

use crate::pass::facts::FactClass;

use super::{
    archive::{Archive, ArchivedCandidate, CandidateKind},
    audio::{Envelope, ValleyContext, ValleyMethod},
    invalid, Span,
};

const LONG_UNVERIFIED_SECONDS: i64 = 5;
const DISTANT_TAKE_SECONDS: i64 = 60;
const SHORT_SECONDS: i64 = 8;
const SHORT_PREROLL_SECONDS: i64 = 1;
const COMPLETE_TAKE_PERCENT: usize = 80;
const PARTIAL_READING_CHARS: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Origin {
    CandidateEdge,
    Marker,
    QuietValley,
    ReadingEdge,
    SourceEdge,
}

impl Origin {
    fn name(self) -> &'static str {
        match self {
            Self::CandidateEdge => "candidate_edge",
            Self::Marker => "marker",
            Self::QuietValley => "quiet_valley",
            Self::ReadingEdge => "reading_edge",
            Self::SourceEdge => "source_edge",
        }
    }

    fn planning(self) -> BoundaryOrigin {
        match self {
            Self::CandidateEdge => BoundaryOrigin::CandidateEdge,
            Self::Marker => BoundaryOrigin::Marker,
            Self::QuietValley => BoundaryOrigin::QuietValley,
            Self::ReadingEdge => BoundaryOrigin::ReadingEdge,
            Self::SourceEdge => BoundaryOrigin::SourceEdge,
        }
    }
}

#[derive(PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Boundary {
    pub id: String,
    pub frame: i64,
    origin: Origin,
}

impl Boundary {
    pub fn matches(&self, point: &BoundaryPoint) -> bool {
        self.id == point.id.as_str()
            && self.frame == point.frame.value()
            && self.origin.planning() == point.origin
    }

    pub(super) fn origin_name(&self) -> &'static str {
        self.origin.name()
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum ReadBasis {
    Retained,
    VerifiedAsr,
    UnresolvedRefinement,
    ExplicitCandidate,
    ListeningCandidate,
}

struct Read {
    range: SourceRange,
    basis: ReadBasis,
}

impl Read {
    fn verified(&self) -> bool {
        matches!(self.basis, ReadBasis::Retained | ReadBasis::VerifiedAsr)
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum ShortReason {
    NonAsrAudible,
    Unverified,
    QuietWithAudible,
}

pub(super) struct ShortRequest {
    pub range: SourceRange,
    pub reasons: Vec<ShortReason>,
}

pub(super) struct Plan {
    pub boundaries: Vec<Boundary>,
    pub marker_points: Vec<i64>,
    pub takes: Vec<(String, Vec<SourceRange>)>,
    pub short: Vec<ShortRequest>,
    pub draft: EditLedgerV3,
    pub dialogue_ranges: BTreeMap<Id, Vec<SourceRange>>,
}

fn add_edges(points: &mut BTreeSet<(i64, Origin)>, range: SourceRange, origin: Origin) {
    points.extend(frames(range).map(|frame| (frame, origin)));
}

pub(super) fn frames(range: SourceRange) -> Span {
    [range.start().value(), range.end().value()]
}

fn range_key(range: SourceRange) -> (i64, i64) {
    (range.start().value(), range.end().value())
}

fn source_range(
    binding: &otohane_plan::decisions::SourceBinding,
    [start, end]: Span,
) -> io::Result<SourceRange> {
    if end > binding.frame_count() {
        return Err(invalid("解析の根拠区間が原音の範囲外です"));
    }
    SourceRange::from_values(binding.clock(), start, end).or_invalid()
}

struct CandidateRanges<'a> {
    candidates: BTreeMap<&'a str, SourceRange>,
    search: Vec<SourceRange>,
    quiet: Vec<SourceRange>,
    unverified: Vec<SourceRange>,
    explicit: BTreeMap<&'a str, Vec<SourceRange>>,
    unresolved: Vec<SourceRange>,
}

fn candidate_ranges<'a>(
    archive: &'a Archive,
    points: &mut BTreeSet<(i64, Origin)>,
    check: impl Fn(&str, SourceRange) -> io::Result<()>,
) -> io::Result<CandidateRanges<'a>> {
    let mut candidates = BTreeMap::new();
    let mut quiet = Vec::new();
    let mut unverified = Vec::new();
    points.extend(
        archive
            .discovery
            .candidate_edges
            .iter()
            .map(|&frame| (frame, Origin::CandidateEdge)),
    );
    let search = archive
        .discovery
        .candidate_ranges
        .iter()
        .map(|&range| source_range(&archive.source, range))
        .collect::<io::Result<Vec<_>>>()?;
    for &range in &search {
        add_edges(points, range, Origin::CandidateEdge);
    }
    for candidate in archive.candidates() {
        let ArchivedCandidate { id, range, kind } = candidate?;
        candidates.insert(id, range);
        add_edges(points, range, Origin::CandidateEdge);
        if let CandidateKind::Gap {
            quiet: is_quiet,
            unverified: is_unverified,
        } = kind
        {
            if is_quiet {
                quiet.push(range);
            }
            if is_unverified {
                unverified.push(range);
            }
        }
    }

    let mut explicit = BTreeMap::<&str, Vec<SourceRange>>::new();
    let mut unresolved = Vec::new();
    let ranges = |ids: &[String]| {
        ids.iter()
            .map(|id| candidates[id.as_str()])
            .collect::<Vec<_>>()
    };
    for group in &archive.discovery.candidate_groups {
        match &group.kind {
            DiscoveryGroupKindInput::Take {
                dialogue_id,
                candidate_ids,
            }
            | DiscoveryGroupKindInput::DialogueKeep {
                dialogue_id,
                candidate_ids,
            } => {
                let takes = ranges(candidate_ids);
                for &range in &takes {
                    check(dialogue_id, range)?;
                }
                unresolved.extend(&takes);
                explicit.entry(dialogue_id).or_default().extend(takes);
            }
            DiscoveryGroupKindInput::Span { candidate_id, .. } => {
                unresolved.push(candidates[candidate_id.as_str()]);
            }
            DiscoveryGroupKindInput::SpanGroup {
                candidate_ids,
                evidence,
            } => {
                add_edges(points, evidence.range, Origin::CandidateEdge);
                unresolved.extend(ranges(candidate_ids));
            }
            DiscoveryGroupKindInput::MoveBefore {
                candidate_ids,
                before_candidate_ids,
            } => {
                unresolved.extend(ranges(candidate_ids));
                unresolved.extend(ranges(before_candidate_ids));
            }
        }
    }

    Ok(CandidateRanges {
        candidates,
        search,
        quiet,
        unverified,
        explicit,
        unresolved,
    })
}

struct ReadingRanges<'a> {
    reads: BTreeMap<&'a str, Vec<Read>>,
    asr_ranges: Vec<SourceRange>,
    bound_asr: Vec<SourceRange>,
    unbound_asr: Vec<SourceRange>,
    local_excluded: Vec<SourceRange>,
}

fn reading_ranges<'a>(
    archive: &'a Archive,
    script: &'a Script,
    rate: i64,
    points: &mut BTreeSet<(i64, Origin)>,
    unverified: &mut Vec<SourceRange>,
    explicit: BTreeMap<&'a str, Vec<SourceRange>>,
    check: impl Fn(&str, SourceRange) -> io::Result<()>,
) -> io::Result<ReadingRanges<'a>> {
    let RecoveredReadingEdges {
        superseded: superseded_onsets,
        lexical: recovered_lexical,
    } = recovered_reading_edges(archive)?;
    let mut asr_ranges = Vec::new();
    let mut bound_asr = Vec::new();
    for (line, span) in recovered_lexical {
        check(line, span)?;
        add_edges(points, span, Origin::ReadingEdge);
        bound_asr.push(span);
    }
    let mut unbound_asr = Vec::new();
    let mut unbound_exact = BTreeMap::<&str, Vec<SourceRange>>::new();
    let script_text = unique_line_text(script);
    let mut coarse = BTreeMap::<&str, Vec<SourceRange>>::new();
    for segment in &archive.asr {
        let range = segment.range;
        asr_ranges.push(range);
        if segment.position_verified {
            if !superseded_onsets.contains(&segment.asr_index) {
                points.insert((range.start().value(), Origin::ReadingEdge));
            }
            points.insert((range.end().value(), Origin::ReadingEdge));
            if let Some(line) = segment.dialogue_id.as_deref() {
                check(line, range)?;
                bound_asr.push(range);
                coarse.entry(line).or_default().push(range);
            } else {
                unbound_asr.push(range);
                if let Some(&Some(line)) = script_text.get(&fold_text(&segment.text)) {
                    unbound_exact.entry(line).or_default().push(range);
                }
            }
        } else {
            unverified.push(range);
        }
    }
    if let Some(gaps) = &archive.gaps {
        for reading in &gaps.readings {
            let range = source_range(&archive.source, reading.range)?;
            check(&reading.dialogue_id, range)?;
            add_edges(points, range, Origin::ReadingEdge);
            coarse.entry(&reading.dialogue_id).or_default().push(range);
        }
        for &range in &gaps.nonlexical {
            unbound_asr.push(source_range(&archive.source, range)?);
        }
    }

    let mut reads = BTreeMap::<&str, Vec<Read>>::new();
    let mut refined_bounds = BTreeMap::<&str, Vec<SourceRange>>::new();
    let mut local_excluded = Vec::new();
    for read in &archive.refined {
        let line = read.dialogue_id.as_str();
        let bind = |range| source_range(&archive.source, range);
        let coarse = bind(read.coarse)?;
        let lexical = read.lexical.map(bind).transpose()?;
        let retained = read.retained.map(bind).transpose()?;
        for range in [Some(coarse), lexical, retained].into_iter().flatten() {
            check(line, range)?;
            add_edges(points, range, Origin::ReadingEdge);
        }
        refined_bounds.entry(line).or_default().push(coarse);
        let (range, basis) = if let Some(retained) = retained {
            (retained, ReadBasis::Retained)
        } else {
            unverified.push(coarse);
            (coarse, ReadBasis::UnresolvedRefinement)
        };
        reads.entry(line).or_default().push(Read { range, basis });
        local_excluded.push(lexical.unwrap_or(coarse));
    }
    for (line, ranges) in &coarse {
        let refined = refined_bounds.get(line).map_or(&[][..], Vec::as_slice);
        let uncovered = ranges.iter().copied().filter(|&range| {
            !refined
                .iter()
                .any(|&other| range.intersects(other).unwrap_or(false))
        });
        local_excluded.extend(uncovered.clone());
        let missed = uncovered.filter(|&range| {
            !reads.get(line).is_some_and(|reads| {
                reads
                    .iter()
                    .any(|read| read.range.intersects(range).unwrap_or(false))
            })
        });
        let missed =
            DisjointSpans::covering(archive.source.clock(), missed.collect()).or_invalid()?;
        reads
            .entry(line)
            .or_default()
            .extend(missed.spans().iter().copied().map(|range| Read {
                range,
                basis: ReadBasis::VerifiedAsr,
            }));
    }
    for (line, mut takes) in explicit {
        takes.sort_unstable_by_key(|&range| range_key(range));
        takes.dedup();
        let reads = reads.entry(line).or_default();
        reads.retain(|read| {
            !takes
                .iter()
                .any(|&take| read.range.intersects(take).unwrap_or(false))
        });
        reads.extend(takes.into_iter().map(|range| Read {
            range,
            basis: ReadBasis::ExplicitCandidate,
        }));
    }
    for (line, ranges) in unbound_exact {
        let reads = reads.entry(line).or_default();
        let alternatives: Vec<_> = ranges
            .into_iter()
            .filter(|&range| {
                !reads
                    .iter()
                    .any(|read| read.range.intersects(range).unwrap_or(false))
            })
            .collect();
        let mut starts = alternatives
            .iter()
            .copied()
            .chain(reads.iter().map(|read| read.range))
            .map(|range| range.start().value());
        if let Some(first) = starts.next() {
            let (first, last) = starts.fold((first, first), |(first, last), start| {
                (first.min(start), last.max(start))
            });
            if last - first >= DISTANT_TAKE_SECONDS * rate {
                reads.extend(alternatives.into_iter().map(|range| Read {
                    range,
                    basis: ReadBasis::ListeningCandidate,
                }));
            }
        }
    }
    for reads in reads.values_mut() {
        reads.sort_by_key(|read| (range_key(read.range), read.basis));
        reads.dedup_by_key(|read| read.range);
    }

    Ok(ReadingRanges {
        reads,
        asr_ranges,
        bound_asr,
        unbound_asr,
        local_excluded,
    })
}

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

pub(super) struct ProposalInputs<'a> {
    pub slots: Option<&'a BTreeMap<Id, usize>>,
    pub cached: &'a BTreeMap<Span, FactClass>,
}

/// Whether `heard` reads the whole line: its first and last characters, and most of what is between.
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

/// Takes shared by every longest run that follows the script order.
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

impl Plan {
    #[expect(
        clippy::too_many_arguments,
        reason = "pass the immutable project alongside the existing analysis inputs"
    )]
    pub fn propose_from_archive(
        archive: &Archive,
        script: &Script,
        dialogue: &[Id],
        performance: &[Id],
        envelope: &Envelope,
        valley_method: ValleyMethod,
        activity_boundaries: bool,
        project_config: &ProjectConfig,
        inputs: &ProposalInputs<'_>,
    ) -> io::Result<Proposal> {
        let base = Self::from_archive(
            archive,
            script,
            dialogue,
            performance,
            envelope,
            valley_method,
            activity_boundaries,
            project_config,
        )?;
        let source = &archive.source;
        let end = source.frame_count();
        let clock = source.clock();
        let rate = i64::from(clock.rate().hz());
        let extent = SourceRange::from_values(clock, 0, end).or_invalid()?;
        let audible = DisjointSpans::covering(
            clock,
            envelope
                .audible
                .iter()
                .map(|&range| source_range(source, range))
                .collect::<io::Result<_>>()?,
        )
        .or_invalid()?;
        let edges: BTreeMap<i64, Id> = base
            .boundaries
            .iter()
            .map(|b| Ok((b.frame, id(b.id.clone())?)))
            .collect::<io::Result<_>>()?;
        let issued = |r: SourceRange| {
            edges.contains_key(&r.start().value()) && edges.contains_key(&r.end().value())
        };
        let crosses_marker = |r: SourceRange| {
            base.marker_points
                .get(
                    base.marker_points
                        .partition_point(|&f| f <= r.start().value()),
                )
                .is_some_and(|&f| f < r.end().value())
        };

        let takes = line_takes(archive, script)?;
        let mut unadopted_lines = Vec::new();
        let mut refuse = |line: &str, reason| {
            unadopted_lines.push(UnadoptedLine {
                line_id: line.to_owned(),
                reason,
            });
        };
        let mut last_takes: Vec<(&str, Take)> = Vec::new();
        for line in dialogue.iter().map(Id::as_str) {
            match takes.get(line).and_then(|takes| takes.last()) {
                Some(last) => last_takes.push((line, *last)),
                None => refuse(line, UnadoptedReason::NoVerifiedTake),
            }
        }
        let starts: Vec<i64> = last_takes
            .iter()
            .map(|(_, take)| take.range.start().value())
            .collect();
        let mut ordered: Vec<(&str, SourceRange)> = Vec::with_capacity(last_takes.len());
        for ((line, Take { range, complete }), in_order) in
            last_takes.into_iter().zip(in_script_order(&starts))
        {
            let reason = if !archive.matching_lines.contains(line) {
                UnadoptedReason::CoverageNotMatched
            } else if !complete {
                UnadoptedReason::LastTakeIncomplete
            } else if crosses_marker(range) {
                UnadoptedReason::LastTakeCrossesMarker
            } else if !issued(range) {
                UnadoptedReason::LastTakeEdgeNotIssued
            } else if !in_order {
                UnadoptedReason::OutOfScriptOrder
            } else if ordered
                .last()
                .is_some_and(|(_, last)| last.end().value() > range.start().value())
            {
                UnadoptedReason::TakesOverlap
            } else {
                ordered.push((line, range));
                continue;
            };
            refuse(line, reason);
        }

        let script_index: BTreeMap<&str, usize> = script
            .lines
            .iter()
            .enumerate()
            .map(|(index, line)| (line.id.as_str(), index))
            .collect();
        let bound: Vec<SourceRange> = takes.values().flatten().map(|take| take.range).collect();
        let isolated = |left: &(&str, SourceRange), right: &(&str, SourceRange)| {
            let (from, to) = (left.1.end().value(), right.1.start().value());
            let performed = script_index
                .get(left.0)
                .zip(script_index.get(right.0))
                .is_some_and(|(&a, &b)| {
                    script.lines[a..b]
                        .iter()
                        .any(|line| matches!(line.kind, LineKind::Performance(_)))
                });
            to - from >= DISTANT_TAKE_SECONDS * rate
                && !performed
                && archive.asr.iter().any(|seg| {
                    from <= seg.range.start().value()
                        && seg.range.end().value() <= to
                        && !bound
                            .iter()
                            .any(|known| known.intersects(seg.range).unwrap_or(false))
                })
        };
        let suspect = ordered
            .windows(2)
            .rposition(|pair| matches!(pair, [left, right] if isolated(left, right)))
            .filter(|&index| (index + 1) * 2 < ordered.len())
            .map_or(0, |index| index + 1);
        for (line, _) in ordered.drain(..suspect) {
            refuse(line, UnadoptedReason::IsolatedBeforeUnboundSpeech);
        }

        let mut occupied =
            DisjointSpans::new(clock, ordered.iter().map(|(_, r)| *r).collect()).or_invalid()?;
        let claim = |occupied: &mut DisjointSpans<Source>, range| -> io::Result<bool> {
            if occupied.intersects(range).or_invalid()? {
                return Ok(false);
            }
            *occupied = occupied
                .union(&DisjointSpans::new(clock, vec![range]).or_invalid()?)
                .or_invalid()?;
            Ok(true)
        };
        let mut pieces: Vec<(SourceRange, SegmentKindV3)> = Vec::new();
        let mut raw_annotations: Vec<(&str, Span, &'static str)> = Vec::new();
        for &(line, range) in &ordered {
            raw_annotations.push((line, frames(range), "dialogue_ctc"));
            pieces.push((
                range,
                SegmentKindV3::Use {
                    order: None,
                    attenuation_db: None,
                    lines: vec![id(line.to_owned())?],
                    performance_lines: vec![],
                    note: Some("最終完全テイク自動採用案".into()),
                },
            ));
        }
        for &(line, _) in &ordered {
            for earlier in takes.get(line).into_iter().flatten().rev().skip(1) {
                if !issued(earlier.range)
                    || crosses_marker(earlier.range)
                    || !claim(&mut occupied, earlier.range)?
                {
                    continue;
                }
                raw_annotations.push((line, frames(earlier.range), "retake_ctc"));
                pieces.push((
                    earlier.range,
                    SegmentKindV3::Drop {
                        reason: DropReasonV3::Retake,
                        content: None,
                        heard: None,
                        replaced_by: Some(id(line.to_owned())?),
                        in_place: false,
                        lines: vec![id(line.to_owned())?],
                        performance_lines: vec![],
                        note: Some("最終テイクで置換された先行テイク".into()),
                    },
                ));
            }
        }

        let mut evidenced: BTreeSet<Id> = BTreeSet::new();
        for (&span, &class) in inputs.cached {
            let range = source_range(source, span)?;
            let drop = |reason, content| SegmentKindV3::Drop {
                reason,
                content: Some(content),
                heard: None,
                replaced_by: None,
                in_place: false,
                lines: vec![],
                performance_lines: vec![],
                note: Some("区間の聴取記録に基づく不採用案".into()),
            };
            let kind = match class {
                FactClass::Silence => drop(DropReasonV3::Wait, DropContent::Silence),
                FactClass::Noise => drop(DropReasonV3::Noise, DropContent::Noise),
                FactClass::Staff => drop(DropReasonV3::Staff, DropContent::Staff),
                FactClass::Breath => drop(DropReasonV3::Noise, DropContent::Breath),
                FactClass::Performance => SegmentKindV3::Unreviewed {
                    note: Some("演技として聴取済み。採否を決める".into()),
                },
                FactClass::Unknown => continue,
            };
            if issued(range) && claim(&mut occupied, range)? {
                evidenced.insert(draft_id(span)?);
                pieces.push((range, kind));
            }
        }

        let full = DisjointSpans::new(clock, vec![extent]).or_invalid()?;
        let vacant = full.difference(&occupied).or_invalid()?;
        for &range in vacant.spans() {
            if !envelope.wait_quiet(frames(range)) || audible.intersects(range).or_invalid()? {
                continue;
            }
            let mut available = edges
                .range(range.start().value()..=range.end().value())
                .map(|(&frame, _)| frame);
            if let (Some(start), Some(stop)) = (available.next(), available.next_back()) {
                pieces.push((
                    SourceRange::from_values(clock, start, stop).or_invalid()?,
                    SegmentKindV3::Drop {
                        reason: DropReasonV3::Wait,
                        content: None,
                        heard: None,
                        replaced_by: None,
                        in_place: false,
                        lines: vec![],
                        performance_lines: vec![],
                        note: Some("20 ms 包絡で静かな待機".into()),
                    },
                ));
            }
        }

        let raw_segments = draft_segments(end, &edges, pieces, &BTreeSet::new())?;
        let segments_before_merge = raw_segments.len();
        let mut coalesced = coalesce_segments(raw_segments, &evidenced, inputs.slots)?;
        let segments_after_merge = coalesced.len();

        let frame_of: BTreeMap<&str, i64> = base
            .boundaries
            .iter()
            .map(|b| (b.id.as_str(), b.frame))
            .collect();
        let uses: BTreeMap<Id, Id> = coalesced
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
        for seg in &mut coalesced {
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

        let mut annotations = Vec::with_capacity(raw_annotations.len());
        for (line, [start, stop], kind) in raw_annotations {
            if let Some(seg) = coalesced.iter().find(|seg| {
                frame_of[seg.start.as_str()] <= start && stop <= frame_of[seg.end.as_str()]
            }) {
                annotations.push(SegmentAnnotationV3 {
                    line_id: id(line.to_owned())?,
                    segment_id: seg.id.clone(),
                    source_frames: [start, stop],
                    kind: Some(kind.into()),
                });
            }
        }
        let allocations = ordered
            .iter()
            .map(|&(line, range)| {
                let line = id(line.to_owned())?;
                Ok(SegmentAllocation {
                    segment: uses
                        .get(&line)
                        .cloned()
                        .ok_or_else(|| invalid("採用した台詞の区間がありません"))?,
                    utterance_id: line,
                    source: range,
                })
            })
            .collect::<io::Result<_>>()?;

        let points = base
            .boundaries
            .iter()
            .map(|point| {
                Ok(BoundaryPoint {
                    id: id(point.id.clone())?,
                    frame: clock.at(point.frame).or_invalid()?,
                    origin: point.origin.planning(),
                })
            })
            .collect::<io::Result<_>>()?;
        let catalog = BoundaryCatalog::new(source, points).or_invalid()?;
        let ledger = EditLedgerV3::new(
            source.clone(),
            archive.marker.clone(),
            catalog,
            coalesced,
            vec![],
        )
        .and_then(|l| l.with_annotations(annotations))
        .or_invalid()?;

        Ok(Proposal {
            ledger,
            allocations,
            segments_before_merge,
            segments_after_merge,
            adopted_lines: ordered.iter().map(|(line, _)| (*line).to_owned()).collect(),
            unadopted_lines,
            retake_drops,
            unreviewed_segments,
        })
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "pass the immutable project alongside the existing analysis inputs"
    )]
    pub fn from_archive(
        archive: &Archive,
        script: &Script,
        dialogue: &[Id],
        performance: &[Id],
        envelope: &Envelope,
        valley_method: ValleyMethod,
        activity_boundaries: bool,
        project_config: &ProjectConfig,
    ) -> io::Result<Self> {
        let source = &archive.source;
        let end = source.frame_count();
        let rate = i64::from(source.clock().rate().hz());
        let clock = source.clock();
        let extent = SourceRange::from_values(clock, 0, end).or_invalid()?;
        let line_ids: BTreeSet<_> = dialogue.iter().map(Id::as_str).collect();
        let check = |line: &str, range: SourceRange| {
            if !line_ids.contains(line) || !extent.contains(range).or_invalid()? {
                return Err(invalid(
                    "解析の読みが指定台本または原音の範囲と一致しません",
                ));
            }
            Ok(())
        };
        let mut points = BTreeSet::new();
        add_edges(&mut points, extent, Origin::SourceEdge);
        let mut marker_points: Vec<_> = archive.pulses.iter().map(|pulse| pulse.at).collect();
        marker_points.sort_unstable();
        marker_points.dedup();
        points.extend(marker_points.iter().map(|&frame| (frame, Origin::Marker)));

        let CandidateRanges {
            candidates,
            search,
            quiet,
            mut unverified,
            explicit,
            mut unresolved,
        } = candidate_ranges(archive, &mut points, check)?;

        let ReadingRanges {
            reads,
            asr_ranges,
            bound_asr,
            unbound_asr,
            local_excluded,
        } = reading_ranges(
            archive,
            script,
            rate,
            &mut points,
            &mut unverified,
            explicit,
            check,
        )?;
        let takes = reads
            .iter()
            .filter(|(_, reads)| reads.len() > 1)
            .map(|(&line, reads)| {
                (
                    line.to_owned(),
                    reads.iter().map(|read| read.range).collect(),
                )
            })
            .collect();
        let cover = |ranges| DisjointSpans::covering(clock, ranges).or_invalid();
        let read_ranges = cover(reads.values().flatten().map(|read| read.range).collect())?;
        let full = DisjointSpans::new(clock, vec![extent]).or_invalid()?;
        let reading_gaps = full.difference(&read_ranges).or_invalid()?;
        let performance_ranges = performance_ranges(script, &reads, extent)?;
        let pulse_ranges = archive
            .pulses
            .iter()
            .map(|pulse| source_range(source, [pulse.start, pulse.end]))
            .collect::<io::Result<Vec<_>>>()?;
        let local_excluded = cover(
            local_excluded
                .into_iter()
                .chain(unverified.iter().copied())
                .chain(unbound_asr.iter().copied())
                .chain(performance_ranges.iter().copied())
                .chain(pulse_ranges.iter().copied())
                .collect(),
        )?;
        let local_excluded: Vec<_> = local_excluded.spans().iter().copied().map(frames).collect();
        let reading_gap_ranges: Vec<_> = reading_gaps.spans().iter().copied().map(frames).collect();
        let context = ValleyContext {
            local_excluded: &local_excluded,
            reading_gaps: &reading_gap_ranges,
        };
        for range in candidates
            .values()
            .copied()
            .chain(search)
            .chain(reading_gaps.spans().iter().copied())
        {
            if let Some(valley) =
                envelope.valley_with_method(frames(range), valley_method, &context)
            {
                points.insert((valley, Origin::QuietValley));
            }
        }

        let audible = cover(
            envelope
                .audible
                .iter()
                .map(|&range| source_range(source, range))
                .collect::<io::Result<_>>()?,
        )?;
        let verified = cover(
            reads
                .values()
                .flatten()
                .filter(|read| read.verified())
                .map(|read| read.range)
                .collect(),
        )?;
        let bound_asr = cover(bound_asr)?;
        let non_asr = audible.difference(&bound_asr).or_invalid()?;
        let interior = verified.difference(&bound_asr).or_invalid()?;
        let mut interior_sound = Vec::new();
        for &range in interior.spans() {
            if range.len() >= rate / 2
                && verified.spans().iter().any(|read| {
                    read.start().value() < range.start().value()
                        && range.end().value() < read.end().value()
                })
                && audible.intersects(range).or_invalid()?
            {
                interior_sound.push(range);
            }
        }
        let non_asr = non_asr.union(&cover(interior_sound)?).or_invalid()?;
        let quiet = cover(quiet)?;
        let quiet_leak = audible.intersection(&quiet).or_invalid()?;
        let unverified = cover(unverified)?;
        let long_unverified = cover(
            unverified
                .spans()
                .iter()
                .copied()
                .filter(|range| range.len() >= LONG_UNVERIFIED_SECONDS * rate)
                .collect(),
        )?;
        let short = short_requests(
            extent,
            rate,
            &[
                (ShortReason::NonAsrAudible, &non_asr),
                (ShortReason::Unverified, &long_unverified),
                (ShortReason::QuietWithAudible, &quiet_leak),
            ],
        )?;

        unresolved.extend(performance_ranges);
        unresolved.extend(unverified.spans());
        unresolved.extend(unbound_asr);
        unresolved.extend(pulse_ranges);
        for &range in quiet.spans() {
            if audible.intersects(range).or_invalid()? {
                unresolved.push(range);
            }
        }
        let unresolved = cover(unresolved)?;

        let reads_index =
            crate::commands::util::IntervalIndex::new(reads.iter().flat_map(|(line, reads)| {
                reads.iter().map(move |read| (frames(read.range), *line))
            }));
        let read_by_other = |line: &str, range| {
            reads_index
                .overlapping(frames(range))
                .any(|(_, other)| *other != line)
        };
        let mut pieces = Vec::new();
        for (line, reads_for_line) in &reads {
            if let [read] = reads_for_line.as_slice() {
                let start = read.range.start().value();
                let end = read.range.end().value();
                if read.verified()
                    && archive.matching_lines.contains(*line)
                    && !unresolved.intersects(read.range).or_invalid()?
                    && !non_asr.intersects(read.range).or_invalid()?
                    && !marker_points
                        .get(marker_points.partition_point(|&frame| frame <= start))
                        .is_some_and(|&frame| frame < end)
                    && !read_by_other(line, read.range)
                {
                    pieces.push((
                        read.range,
                        SegmentKindV3::Use {
                            order: None,
                            attenuation_db: None,
                            lines: vec![id((*line).to_owned())?],
                            performance_lines: vec![],
                            note: Some("単一の検証済み台詞".into()),
                        },
                    ));
                }
            }
        }
        let issued_frames: BTreeSet<_> = points.iter().map(|(frame, _)| *frame).collect();
        let blocked = cover(
            unresolved
                .spans()
                .iter()
                .copied()
                .chain(asr_ranges.iter().copied())
                .chain(read_ranges.spans().iter().copied())
                .chain(short.iter().map(|clip| clip.range))
                .collect(),
        )?;
        let vacant = full.difference(&blocked).or_invalid()?;
        for &range in vacant.spans() {
            if envelope.wait_quiet(frames(range)) && !audible.intersects(range).or_invalid()? {
                let mut available =
                    issued_frames.range(range.start().value()..=range.end().value());
                if let (Some(&start), Some(&end)) = (available.next(), available.next_back()) {
                    pieces.push((
                        SourceRange::from_values(clock, start, end).or_invalid()?,
                        SegmentKindV3::Drop {
                            reason: DropReasonV3::Wait,
                            content: None,
                            heard: None,
                            replaced_by: None,
                            in_place: false,
                            lines: vec![],
                            performance_lines: vec![],
                            note: Some("20 ms 包絡で静かな待機".into()),
                        },
                    ));
                }
            }
        }
        let mut splits: BTreeSet<_> = asr_ranges
            .iter()
            .copied()
            .flat_map(frames)
            .filter(|frame| issued_frames.contains(frame))
            .collect();
        if activity_boundaries && dialogue.is_empty() {
            let short_reads = cover(
                asr_ranges
                    .iter()
                    .copied()
                    .filter(|range| range.len() <= rate * SHORT_SECONDS)
                    .collect(),
            )?;
            let other_sound = audible.difference(&short_reads).or_invalid()?;
            let activity = activity_splits(&other_sound, &short, &short_reads, rate)?;
            for frame in activity
                .into_iter()
                .chain(asr_ranges.into_iter().flat_map(frames))
            {
                splits.insert(frame);
                if !issued_frames.contains(&frame) {
                    points.insert((frame, Origin::CandidateEdge));
                }
            }
        }
        let boundaries: Vec<_> = points
            .into_iter()
            .map(|(frame, origin)| Boundary {
                id: format!("b:{}:{}:{frame}", source.sha256(), origin.name()),
                frame,
                origin,
            })
            .collect();
        let mut edges = BTreeMap::new();
        for point in &boundaries {
            edges.insert(point.frame, id(point.id.clone())?);
        }

        let points = boundaries
            .iter()
            .map(|point| {
                Ok(BoundaryPoint {
                    id: id(point.id.clone())?,
                    frame: clock.at(point.frame).or_invalid()?,
                    origin: point.origin.planning(),
                })
            })
            .collect::<io::Result<_>>()?;
        let catalog = BoundaryCatalog::new(source, points).or_invalid()?;
        let segments = draft_segments(end, &edges, pieces, &splits)?;
        let draft = EditLedgerV3::new(
            source.clone(),
            archive.marker.clone(),
            catalog,
            segments,
            vec![],
        )
        .or_invalid()?;
        let evidence = CheckEvidence {
            dialogue_lines: dialogue.to_vec(),
            dialogue_ranges: archive.v3_dialogue_ranges(script, project_config)?,
            performance_lines: performance.to_vec(),
            script_lines: Vec::new(),
            audible_spans: audible,
            non_quiet_drop_segments: BTreeSet::new(),
            loud_splice_edges: BTreeMap::new(),
            marker_points: marker_points
                .iter()
                .map(|&frame| clock.at(frame).or_invalid())
                .collect::<io::Result<_>>()?,
            known_clips: None,
            drop_proofs: BTreeMap::new(),
        };
        let report = check_ledger(&draft, &evidence);
        if let Some(finding) = report.findings.iter().find(|finding| {
            !matches!(
                finding,
                CheckFinding::Unreviewed { .. }
                    | CheckFinding::MissingDialogueLine { .. }
                    | CheckFinding::UnassignedPerformanceLine { .. }
            )
        }) {
            return Err(invalid(format!(
                "下書き台帳の検査に失敗しました: {finding:?}"
            )));
        }
        Ok(Self {
            boundaries,
            marker_points,
            takes,
            short,
            draft,
            dialogue_ranges: evidence.dialogue_ranges,
        })
    }
}

struct RecoveredReadingEdges<'a> {
    superseded: BTreeSet<usize>,
    lexical: Vec<(&'a str, SourceRange)>,
}

fn recovered_reading_edges(archive: &Archive) -> io::Result<RecoveredReadingEdges<'_>> {
    let mut superseded = BTreeSet::new();
    let mut lexical = Vec::new();
    for read in &archive.refined {
        if let Some(recovery) = &read.marker_recovery {
            if recovery.kind == "prefix" {
                let [start, end] = recovery.lexical;
                let indices = if recovery.original_asr_indices.is_empty() {
                    &read.asr_indices
                } else {
                    &recovery.original_asr_indices
                };
                for &index in indices {
                    if let Ok(at) = archive.asr.binary_search_by_key(&index, |s| s.asr_index) {
                        let segment = &archive.asr[at];
                        let edge = segment.range.start().value();
                        if start < edge && edge < end {
                            superseded.insert(index);
                        }
                    }
                }
            }
            lexical.push((
                read.dialogue_id.as_str(),
                source_range(&archive.source, recovery.lexical)?,
            ));
        }
    }
    Ok(RecoveredReadingEdges {
        superseded,
        lexical,
    })
}

fn unique_line_text(script: &Script) -> BTreeMap<String, Option<&str>> {
    let mut lines = BTreeMap::new();
    for line in &script.lines {
        if let LineKind::Dialogue(text) = &line.kind {
            let text = fold_text(text);
            if !text.is_empty() {
                lines
                    .entry(text)
                    .and_modify(|id| *id = None)
                    .or_insert(Some(line.id.as_str()));
            }
        }
    }
    lines
}

fn performance_ranges(
    script: &Script,
    reads: &BTreeMap<&str, Vec<Read>>,
    extent: SourceRange,
) -> io::Result<Vec<SourceRange>> {
    let mut previous = extent.start().value();
    let mut performance = false;
    let mut ranges = Vec::new();
    for line in &script.lines {
        match &line.kind {
            LineKind::Performance(_) => performance = true,
            LineKind::Dialogue(_) => {
                let Some(reads) = reads.get(line.id.as_str()) else {
                    continue;
                };
                let Some((start, end)) = reads
                    .iter()
                    .map(|read| range_key(read.range))
                    .reduce(|(a, b), (c, d)| (a.max(c), b.min(d)))
                else {
                    continue;
                };
                if performance && previous < start {
                    ranges.push(
                        SourceRange::from_values(extent.clock(), previous, start).or_invalid()?,
                    );
                }
                previous = end;
                performance = false;
            }
            _ => (),
        }
    }
    if performance && previous < extent.end().value() {
        ranges.push(
            SourceRange::from_values(extent.clock(), previous, extent.end().value())
                .or_invalid()?,
        );
    }
    Ok(ranges)
}

fn activity_splits(
    audible: &DisjointSpans<Source>,
    short: &[ShortRequest],
    short_reads: &DisjointSpans<Source>,
    rate: i64,
) -> io::Result<Vec<i64>> {
    let clock = audible.clock();
    let mut groups: Vec<SourceRange> = Vec::new();
    for &range in audible.spans() {
        match groups.last_mut() {
            Some(last)
                if range.start().value() - last.end().value() < rate * SHORT_PREROLL_SECONDS =>
            {
                *last = SourceRange::new(last.start(), range.end()).or_invalid()?;
            }
            _ => groups.push(range),
        }
    }
    let groups = DisjointSpans::new(clock, groups).or_invalid()?;
    let mut edges = Vec::new();
    for clip in short {
        let end = clip.range.end().value();
        let before = SourceRange::from_values(clock, end - 1, end).or_invalid()?;
        if groups.intersects(before).or_invalid()?
            && !short_reads.intersects(before).or_invalid()?
        {
            edges.push(end);
        }
    }
    edges.extend(groups.spans().iter().copied().flat_map(frames));
    Ok(edges)
}

fn short_requests(
    extent: SourceRange,
    rate: i64,
    evidence: &[(ShortReason, &DisjointSpans<Source>)],
) -> io::Result<Vec<ShortRequest>> {
    let combined = DisjointSpans::covering(
        extent.clock(),
        evidence
            .iter()
            .flat_map(|(_, spans)| spans.spans().iter().copied())
            .collect(),
    )
    .or_invalid()?;
    let duration = (SHORT_SECONDS * rate).min(extent.len());
    let mut covered = extent.start().value();
    let mut short = Vec::new();
    for span in combined.spans() {
        let mut focus = span.start().value().max(covered);
        while focus < span.end().value() {
            let start = (focus - SHORT_PREROLL_SECONDS * rate)
                .clamp(extent.start().value(), extent.end().value() - duration);
            let range =
                SourceRange::from_values(extent.clock(), start, start + duration).or_invalid()?;
            let mut reasons = Vec::new();
            for (reason, spans) in evidence {
                if spans.intersects(range).or_invalid()? {
                    reasons.push(*reason);
                }
            }
            short.push(ShortRequest { range, reasons });
            covered = range.end().value();
            focus = covered;
        }
    }
    Ok(short)
}

fn id(text: String) -> io::Result<Id> {
    Id::parse(text).map_err(|error| invalid(format!("{error:?}")))
}

fn draft_id([start, end]: Span) -> io::Result<Id> {
    id(format!("draft:{start}:{end}"))
}

fn draft_segments(
    end: i64,
    edges: &BTreeMap<i64, Id>,
    mut pieces: Vec<(SourceRange, SegmentKindV3)>,
    splits: &BTreeSet<i64>,
) -> io::Result<Vec<SegmentV3>> {
    pieces.sort_by_key(|(range, _)| range_key(*range));
    let mut segments = Vec::new();
    let mut cursor = 0;
    let mut push = |[start, end]: Span, kind| {
        segments.push(SegmentV3 {
            id: draft_id([start, end])?,
            start: edges[&start].clone(),
            end: edges[&end].clone(),
            kind,
        });
        Ok::<_, io::Error>(())
    };
    let gap = |[start, end]: Span, push: &mut dyn FnMut(Span, SegmentKindV3) -> io::Result<()>| {
        let mut from = start;
        for &at in splits.range(start + 1..end).chain([&end]) {
            push(
                [from, at],
                SegmentKindV3::Unreviewed {
                    note: Some("原音と台本を聴取して確認".into()),
                },
            )?;
            from = at;
        }
        Ok::<_, io::Error>(())
    };
    for (range, kind) in pieces {
        let [start, end] = frames(range);
        if cursor < start {
            gap([cursor, start], &mut push)?;
        }
        push([start, end], kind)?;
        cursor = end;
    }
    if cursor < end {
        gap([cursor, end], &mut push)?;
    }
    Ok(segments)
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
mod recovery_tests {
    use super::*;
    use crate::commands::map::archive::RecoveredReadReference;
    use crate::commands::map::archive::RefinedRead;
    use otohane_io::analysis::SourceAsrSegment;
    use otohane_plan::{
        decisions::BindingInput,
        time::{Clock, SampleRate, Source},
    };

    fn archive(recovery: Option<(&str, Vec<usize>)>) -> Archive {
        let clock = Clock::<Source>::new(7, SampleRate::new(48_000).unwrap()).unwrap();
        let raw = BindingInput {
            work_id: "work".into(),
            track_id: "track".into(),
            source_id: "source".into(),
            sha256: "ab".repeat(32),
            clock,
            frame_count: 600_000,
        };
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        Archive {
            asr: vec![SourceAsrSegment {
                asr_index: 0,
                id: "asr-1".into(),
                range: range(408_000, 508_800),
                text: "後半".into(),
                dialogue_id: Some("L2".into()),
                raw_dialogue_id: Some("L2".into()),
                position_verified: true,
            }],
            refined: vec![RefinedRead {
                dialogue_id: "L2".into(),
                asr_indices: vec![0],
                coarse: [336_000, 504_000],
                lexical: Some([336_000, 504_000]),
                retained: Some([324_000, 513_600]),
                alignment_observation_id: None,
                marker_recovery: recovery.map(|(kind, original_asr_indices)| {
                    RecoveredReadReference {
                        kind: kind.into(),
                        lexical: [336_000, 504_000],
                        original_asr_indices,
                    }
                }),
            }],
            ..Archive::fixture(raw)
        }
    }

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
    fn a_completed_prefix_suppresses_only_the_displaced_reading_edge() {
        let with_recovery = archive(Some(("prefix", vec![0])));
        let RecoveredReadingEdges {
            superseded,
            lexical,
        } = recovered_reading_edges(&with_recovery).unwrap();
        assert_eq!(superseded, BTreeSet::from([0]));
        assert_eq!(
            lexical,
            [(
                "L2",
                source_range(&with_recovery.source, [336_000, 504_000]).unwrap()
            )]
        );

        let without_recovery = archive(None);
        let RecoveredReadingEdges {
            superseded,
            lexical,
        } = recovered_reading_edges(&without_recovery).unwrap();
        assert!(superseded.is_empty() && lexical.is_empty());
    }

    fn script(dialogue: &str) -> Script {
        Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: "cd".repeat(32),
            lines: vec![otohane_io::script::Line {
                id: "L2".into(),
                line_number: 1,
                kind: LineKind::Dialogue(dialogue.into()),
            }],
        }
    }

    fn plan(archive: &Archive, project_config: &ProjectConfig) -> Plan {
        let script = script("おしてもむだです");
        let levels = (0..625)
            .map(|index| {
                if (350..525).contains(&index) {
                    -20.0
                } else {
                    -80.0
                }
            })
            .collect();
        let envelope = Envelope::from_dbfs(levels, 960, 600_000).unwrap();
        Plan::from_archive(
            archive,
            &script,
            &[Id::parse("L2".to_owned()).unwrap()],
            &[],
            &envelope,
            ValleyMethod::LocalV2,
            false,
            project_config,
        )
        .unwrap()
    }

    #[test]
    fn draft_requires_matching_coverage_and_no_non_asr_audio() {
        let mut archive = archive(None);
        let clock = archive.source.clock();
        let bound = SourceRange::from_values(clock, 336_000, 508_800).unwrap();
        archive.asr[0].range = bound;
        archive.dialogue_positions.insert("L2".into(), vec![bound]);
        let retained = archive.refined[0].retained.unwrap();
        let snapshot_sha256 = archive.snapshot.to_hex();
        let script_sha256 = "cd".repeat(32);
        let source_sha256 = archive.source.sha256().to_owned();
        let coverage = |status, reason| {
            let document = serde_json::json!({
                "schema": "otohane.line-coverage.v1",
                "snapshot_sha256": snapshot_sha256.as_str(),
                "script_sha256": script_sha256.as_str(),
                "source_sha256": source_sha256.as_str(),
                "sample_rate": 48_000,
                "rows": [{
                    "line_number": 1,
                    "line_id": "L2",
                    "kind": "dialogue",
                    "expected_text": "おしてもむだです",
                    "text_occurrence": 1,
                    "status": status,
                    "reason": reason,
                    "takes": [],
                    "adopted_source_frames": null,
                    "final_voice": "unmeasured",
                    "observations": []
                }]
            });
            crate::pass::LineCoverageEvidence::decode(&serde_json::to_vec(&document).unwrap())
                .unwrap()
                .matching_lines
        };
        let assert_draft = |plan: &Plan, expect_use: bool| {
            if !expect_use {
                assert!(plan
                    .draft
                    .resolved_segments()
                    .filter(|(_, range)| {
                        range.start().value() < retained[1] && range.end().value() > retained[0]
                    })
                    .all(|(segment, _)| matches!(segment.kind, SegmentKindV3::Unreviewed { .. })));
                return;
            }
            let (segment, range) = plan
                .draft
                .resolved_segments()
                .find(|(_, range)| {
                    range.start().value() <= retained[0] && range.end().value() >= retained[1]
                })
                .expect("one draft segment contains the retained reading");
            assert_eq!(frames(range), retained);
            assert!(matches!(&segment.kind, SegmentKindV3::Use { lines, .. }
                if lines.len() == 1 && lines[0].as_str() == "L2"));
        };
        assert_draft(&plan(&archive, &Default::default()), false);
        for (status, reason) in [
            ("mismatch", "misread_take"),
            ("partial", "partial_take"),
            ("uncertain", "position_unverified"),
            ("missing", "asr_unbound_ctc_no_match"),
            ("covered", "not_matching_take"),
            ("covered", "matching_take"),
        ] {
            archive.matching_lines = coverage(status, reason);
            assert_draft(
                &plan(&archive, &Default::default()),
                reason == "matching_take",
            );
        }
        archive.asr[0].range = SourceRange::from_values(clock, 336_960, 508_800).unwrap();
        let with_breath = plan(&archive, &Default::default());
        assert_draft(&with_breath, false);
        assert!(with_breath.short.iter().any(|clip| clip
            .reasons
            .iter()
            .any(|reason| { matches!(reason, ShortReason::NonAsrAudible) })));
    }

    fn reading_edges(plan: &Plan) -> Vec<i64> {
        plan.boundaries
            .iter()
            .filter(|boundary| boundary.origin == Origin::ReadingEdge)
            .map(|boundary| boundary.frame)
            .collect()
    }

    #[test]
    fn the_map_offers_the_recovered_onset_and_keeps_the_asr_end() {
        let edges = reading_edges(&plan(
            &archive(Some(("prefix", vec![0]))),
            &Default::default(),
        ));
        assert!(edges.contains(&336_000), "{edges:?}");
        assert!(edges.contains(&508_800), "the ASR end stays: {edges:?}");
        assert!(
            !edges.contains(&408_000),
            "the mid-word ASR onset is not offered: {edges:?}"
        );

        let edges = reading_edges(&plan(&archive(None), &Default::default()));
        assert!(edges.contains(&408_000), "{edges:?}");
        assert!(edges.contains(&508_800), "{edges:?}");
    }

    #[test]
    fn a_whole_line_recovery_does_not_suppress_an_asr_onset() {
        let with_entire = archive(Some(("entire_reading", Vec::new())));
        let RecoveredReadingEdges {
            superseded,
            lexical,
        } = recovered_reading_edges(&with_entire).unwrap();
        assert!(superseded.is_empty());
        assert_eq!(
            lexical,
            [(
                "L2",
                source_range(&with_entire.source, [336_000, 504_000]).unwrap()
            )]
        );
    }
}

#[cfg(test)]
mod tests {

    use otohane_io::script::Line;
    use otohane_plan::{
        decisions::BindingInput,
        snapshot::ContentHash,
        time::{Clock, SampleRate},
    };

    use super::super::archive::RefinedRead;
    use super::*;

    const WINDOW: i64 = 960;

    #[test]
    fn local_valley_uses_lexical_words_not_the_retained_breath_tail() {
        let hash = ContentHash::parse_hex(&"a".repeat(64)).unwrap();
        let clock = Clock::new(7, SampleRate::new(48_000).unwrap()).unwrap();
        let binding = BindingInput {
            work_id: "synthetic".into(),
            track_id: "Tr1".into(),
            source_id: "source".into(),
            sha256: hash.to_hex(),
            clock,
            frame_count: 40 * WINDOW,
        };
        let read = |id: &str, lexical: Span, retained: Span| RefinedRead {
            dialogue_id: id.into(),
            asr_indices: Vec::new(),
            coarse: lexical,
            lexical: Some(lexical),
            retained: Some(retained),
            alignment_observation_id: None,
            marker_recovery: None,
        };
        let mut archive = Archive::fixture(binding);
        archive
            .discovery
            .candidate_ranges
            .push([10 * WINDOW, 30 * WINDOW]);
        archive.refined = vec![
            read("line-a", [0, 10 * WINDOW], [0, 30 * WINDOW]),
            read(
                "line-b",
                [30 * WINDOW, 40 * WINDOW],
                [30 * WINDOW, 40 * WINDOW],
            ),
        ];
        let script = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: hash.to_hex(),
            lines: ["line-a", "line-b"]
                .into_iter()
                .enumerate()
                .map(|(index, id)| Line {
                    id: id.into(),
                    line_number: index + 1,
                    kind: LineKind::Dialogue(format!("台詞{index}")),
                })
                .collect(),
        };
        let dialogue = [
            Id::parse("line-a".into()).unwrap(),
            Id::parse("line-b".into()).unwrap(),
        ];
        let levels = [(10, -35.0), (20, -64.0), (10, -35.0)]
            .into_iter()
            .flat_map(|(count, level)| std::iter::repeat_n(level, count))
            .collect();
        let envelope = Envelope::synthetic(levels, WINDOW);
        let valleys = |method| {
            Plan::from_archive(
                &archive,
                &script,
                &dialogue,
                &[],
                &envelope,
                method,
                false,
                &Default::default(),
            )
            .unwrap()
            .boundaries
            .into_iter()
            .filter(|boundary| boundary.origin == Origin::QuietValley)
            .map(|boundary| boundary.frame)
            .collect::<Vec<_>>()
        };
        assert_eq!(valleys(ValleyMethod::LocalV2), [39 * WINDOW / 2]);
        assert!(valleys(ValleyMethod::Legacy).is_empty());
    }
}
