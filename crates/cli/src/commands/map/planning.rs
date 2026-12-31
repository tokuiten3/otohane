use crate::util::{invalid, InvalidResultExt};
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::{
    analysis::MarkerRecoveryKind,
    script::{LineKind, Script},
};
use otohane_perception::dialogue::kana::fold_text;
use otohane_plan::{
    decisions::Id,
    discovery::DiscoveryGroupKindInput,
    edit_v3::{
        check_ledger, BoundaryCatalog, BoundaryOrigin, BoundaryPoint, CheckEvidence, CheckFinding,
        DropContent, DropReasonV3, EditLedgerV3, SegmentKindV3, SegmentV3,
    },
    gap_discovery::GapReasonKind,
    interval::{DisjointSpans, SourceRange},
    time::Source,
};
use serde::{Deserialize, Serialize};

use super::{
    archive::{Archive, ArchivedCandidate},
    audio::{Envelope, ValleyContext},
    Span,
};

const LONG_UNVERIFIED_SECONDS: i64 = 5;
pub(super) const DISTANT_TAKE_SECONDS: i64 = 60;
const SHORT_SECONDS: i64 = 8;
const SHORT_PREROLL_SECONDS: i64 = 1;
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Origin {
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
    pub origin: Origin,
}

impl Boundary {
    pub fn matches(&self, point: &BoundaryPoint) -> bool {
        self.id == point.id.as_str()
            && self.frame == point.frame.value()
            && self.origin.planning() == point.origin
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
    pub evidence: CheckEvidence,
}

fn add_edges(points: &mut BTreeSet<(i64, Origin)>, range: SourceRange, origin: Origin) {
    points.extend(frames(range).map(|frame| (frame, origin)));
}

pub(super) fn frames(range: SourceRange) -> Span {
    [range.start().value(), range.end().value()]
}

pub(super) fn range_key(range: SourceRange) -> (i64, i64) {
    (range.start().value(), range.end().value())
}

pub(super) fn source_range(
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
        let ArchivedCandidate { id, range, gap } = candidate?;
        candidates.insert(id, range);
        add_edges(points, range, Origin::CandidateEdge);
        if let Some(gap) = gap {
            if gap.audible == Some(false) {
                quiet.push(range);
            }
            if gap.kind == Some(GapReasonKind::UnverifiedSpeechPosition) {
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

pub(super) fn boundary_ids(boundaries: &[Boundary]) -> io::Result<BTreeMap<i64, Id>> {
    boundaries
        .iter()
        .map(|boundary| Ok((boundary.frame, id(boundary.id.clone())?)))
        .collect()
}

pub(super) fn crosses_marker(marker_points: &[i64], range: SourceRange) -> bool {
    let next = marker_points.partition_point(|&frame| frame <= range.start().value());
    marker_points
        .get(next)
        .is_some_and(|&frame| frame < range.end().value())
}

pub(super) fn dropped(
    reason: DropReasonV3,
    content: Option<DropContent>,
    note: &str,
) -> SegmentKindV3 {
    SegmentKindV3::Drop {
        reason,
        content,
        heard: None,
        replaced_by: None,
        in_place: false,
        lines: vec![],
        performance_lines: vec![],
        note: Some(note.into()),
    }
}

pub(super) fn quiet_waits(
    vacant: &DisjointSpans<Source>,
    envelope: &Envelope,
    audible: &DisjointSpans<Source>,
    issued: &BTreeSet<i64>,
) -> io::Result<Vec<(SourceRange, SegmentKindV3)>> {
    let mut waits = Vec::new();
    for &range in vacant.spans() {
        if !envelope.wait_quiet(frames(range)) || audible.intersects(range).or_invalid()? {
            continue;
        }
        let mut available = issued.range(range.start().value()..=range.end().value());
        if let (Some(&start), Some(&end)) = (available.next(), available.next_back()) {
            waits.push((
                SourceRange::from_values(range.clock(), start, end).or_invalid()?,
                dropped(DropReasonV3::Wait, None, "20 ms 包絡で静かな待機"),
            ));
        }
    }
    Ok(waits)
}

impl Plan {
    pub fn from_archive(
        archive: &Archive,
        script: &Script,
        envelope: &Envelope,
        activity_boundaries: bool,
        project_config: &ProjectConfig,
    ) -> io::Result<Self> {
        let (dialogue_lines, performance_lines) = script.line_ids();
        let source = &archive.source;
        let end = source.frame_count();
        let rate = i64::from(source.clock().rate().hz());
        let clock = source.clock();
        let extent = SourceRange::from_values(clock, 0, end).or_invalid()?;
        let line_ids: BTreeSet<_> = dialogue_lines.iter().map(Id::as_str).collect();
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
            if let Some(valley) = envelope.valley(frames(range), &context) {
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
            crate::util::IntervalIndex::new(reads.iter().flat_map(|(line, reads)| {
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
                if read.verified()
                    && archive.matching_lines.contains(*line)
                    && !unresolved.intersects(read.range).or_invalid()?
                    && !non_asr.intersects(read.range).or_invalid()?
                    && !crosses_marker(&marker_points, read.range)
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
        pieces.extend(quiet_waits(
            &full.difference(&blocked).or_invalid()?,
            envelope,
            &audible,
            &issued_frames,
        )?);
        let mut splits: BTreeSet<_> = asr_ranges
            .iter()
            .copied()
            .flat_map(frames)
            .filter(|frame| issued_frames.contains(frame))
            .collect();
        if activity_boundaries && dialogue_lines.is_empty() {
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
                id: format!("b:{}:{}:{frame}", source.sha256().to_hex(), origin.name()),
                frame,
                origin,
            })
            .collect();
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
        let segments = draft_segments(end, &boundary_ids(&boundaries)?, pieces, &splits)?;
        let draft = EditLedgerV3::new(
            source.clone(),
            archive.marker.clone(),
            catalog,
            segments,
            vec![],
        )
        .or_invalid()?;
        let evidence = CheckEvidence {
            dialogue_lines,
            dialogue_ranges: archive.v3_dialogue_ranges(script, project_config)?,
            performance_lines,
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
            evidence,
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
            if recovery.kind == MarkerRecoveryKind::Prefix {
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

pub(super) fn unique_line_text(script: &Script) -> BTreeMap<String, Option<&str>> {
    let mut lines = BTreeMap::new();
    for (line, text) in script.dialogue() {
        let text = fold_text(text);
        if !text.is_empty() {
            lines
                .entry(text)
                .and_modify(|id| *id = None)
                .or_insert(Some(line.id.as_str()));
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

pub(super) fn id(text: String) -> io::Result<Id> {
    Id::parse(text).map_err(invalid)
}

pub(super) fn draft_id([start, end]: Span) -> io::Result<Id> {
    id(format!("draft:{start}:{end}"))
}

pub(super) fn draft_segments(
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

#[cfg(test)]
pub(super) mod recovery_tests {
    use super::*;
    use crate::commands::map::archive::RecoveredReadReference;
    use crate::commands::map::archive::RefinedRead;
    use otohane_io::analysis::SourceAsrSegment;
    use otohane_plan::{
        decisions::BindingInput,
        time::{Clock, SampleRate, Source},
    };

    pub(crate) fn archive(recovery: Option<(MarkerRecoveryKind, Vec<usize>)>) -> Archive {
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
                        kind,
                        lexical: [336_000, 504_000],
                        original_asr_indices,
                    }
                }),
            }],
            ..Archive::fixture(raw)
        }
    }

    #[test]
    fn a_completed_prefix_suppresses_only_the_displaced_reading_edge() {
        let with_recovery = archive(Some((MarkerRecoveryKind::Prefix, vec![0])));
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

    pub(crate) fn script(dialogue: &str) -> Script {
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
        Plan::from_archive(archive, &script, &envelope, false, project_config).unwrap()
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
        let source_sha256 = archive.source.sha256().to_hex();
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
            ("covered", "ambiguous_binding"),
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
            &archive(Some((MarkerRecoveryKind::Prefix, vec![0]))),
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
        let with_entire = archive(Some((MarkerRecoveryKind::EntireReading, Vec::new())));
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
        let levels = [(10, -35.0), (20, -64.0), (10, -35.0)]
            .into_iter()
            .flat_map(|(count, level)| std::iter::repeat_n(level, count))
            .collect();
        let envelope = Envelope::synthetic(levels, WINDOW);
        let valleys: Vec<_> =
            Plan::from_archive(&archive, &script, &envelope, false, &Default::default())
                .unwrap()
                .boundaries
                .into_iter()
                .filter(|boundary| boundary.origin == Origin::QuietValley)
                .map(|boundary| boundary.frame)
                .collect();
        assert_eq!(valleys, [39 * WINDOW / 2]);
    }
}
