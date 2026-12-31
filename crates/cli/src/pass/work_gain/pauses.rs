use super::VoicePlanner;
use crate::pass::{
    analysis::LoadedAnalysis,
    dialogue_gaps::merge_source_spans,
    edit::{adopted_dialogue, adopted_dialogue_ranges},
    se_program::{self},
};
use crate::util::invalid;
use otohane_io::{
    script::{CueMode, LineKind},
    work::{PauseBoundsConfig, PreparedTrack, Work},
};

pub(super) fn pause_bounds_from_work(work: &Work) -> Option<PauseBoundsConfig> {
    match (
        work.resolved_settings.editing.pause.min_s,
        work.resolved_settings.editing.pause.max_s,
    ) {
        (Some(min_s), Some(max_s)) => Some(PauseBoundsConfig { min_s, max_s }),
        _ => work.discontinuous_pause_s,
    }
}
use otohane_plan::{
    decisions::{PointEdge, SourcePoint},
    edit_v3::{DropReasonV3, ReadyEditLedgerV3, SegmentKindV3},
    interval::{DisjointSpans, SourceRange},
    pause_bounds::{self, JoinConstraints, PauseBoundsFrames, PausePlan},
    time::{Clock, Source},
    timeline::TimelineIr,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

type PauseTargets = (
    Vec<otohane_plan::time::SourceFrame>,
    BTreeMap<i64, f64>,
    BTreeSet<i64>,
);

pub(super) fn collect_pause_targets(
    targets: &BTreeMap<String, otohane_io::script::UtteranceJoin>,
    ready: &ReadyEditLedgerV3,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
) -> io::Result<PauseTargets> {
    let mut use_segments: Vec<_> = ready
        .ledger()
        .resolved_segments()
        .filter_map(|(segment, range)| match segment.kind {
            SegmentKindV3::Use { order, .. } => Some((order, segment, range)),
            _ => None,
        })
        .collect();
    if use_segments
        .first()
        .is_some_and(|(order, _, _)| order.is_some())
    {
        use_segments.sort_unstable_by_key(|(order, _, _)| *order);
    }
    let mut split_points = Vec::new();
    let mut source_targets = BTreeMap::new();
    let mut overlap_starts = BTreeSet::new();
    for (line, join) in targets {
        let positions = dialogue_positions.get(line);
        for &(_, segment, range) in &use_segments {
            let SegmentKindV3::Use { lines, .. } = &segment.kind else {
                continue;
            };
            let point = if lines.first().is_some_and(|id| id.as_str() == line.as_str()) {
                range.start()
            } else if lines.is_empty() || lines.iter().any(|id| id.as_str() == line.as_str()) {
                let mut readings = positions
                    .into_iter()
                    .flatten()
                    .filter_map(|r| range.intersection(*r).transpose());
                let Some(reading) = readings.next().transpose().map_err(invalid)? else {
                    continue;
                };
                if readings.next().is_some() {
                    return Err(invalid(format!("ambiguous pause before {line}")));
                }
                reading.start()
            } else {
                continue;
            };
            split_points.push(point);
            source_targets.insert(point.value(), join.gap_seconds);
            if join.overlap {
                overlap_starts.insert(point.value());
            }
            break;
        }
    }
    Ok((split_points, source_targets, overlap_starts))
}

pub(super) fn wait_drops(ready: &ReadyEditLedgerV3) -> impl Iterator<Item = SourceRange> + '_ {
    ready
        .ledger()
        .resolved_segments()
        .filter_map(|(segment, range)| {
            matches!(
                segment.kind,
                SegmentKindV3::Drop {
                    reason: DropReasonV3::Wait,
                    in_place: false,
                    ..
                }
            )
            .then_some(range)
        })
}

impl VoicePlanner<'_> {
    pub(super) fn plan_pauses(
        self,
        ir: &TimelineIr,
        source_targets: &BTreeMap<i64, f64>,
        pause_quiet: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
    ) -> io::Result<PausePlan> {
        let Self {
            track,
            archive,
            ready,
            ..
        } = self;
        let clock = pause_quiet.clock();
        let frames = |seconds: f64| {
            let count = (seconds * f64::from(ir.clock().rate().hz())).round();
            if count >= i64::MAX as f64 {
                return Err(invalid(
                    "discontinuous_pause_s exceeds the timeline frame range",
                ));
            }
            Ok(count as i64)
        };
        let bounds = if let Some(config) = pause_bounds_from_work(self.work) {
            PauseBoundsFrames {
                min_frames: frames(config.min_s)?,
                max_frames: frames(config.max_s)?,
            }
        } else {
            PauseBoundsFrames {
                min_frames: 0,
                max_frames: i64::MAX,
            }
        };
        let mut targets = BTreeMap::new();
        for (index, item) in ir.items().iter().enumerate() {
            if let Some(seconds) = item
                .voice()
                .and_then(|clip| source_targets.get(&clip.source().start().value()))
            {
                targets.insert(index, frames(*seconds)?);
            }
        }
        let borrowable = DisjointSpans::new(clock, wait_drops(ready).collect()).map_err(invalid)?;
        let dialogue_lines: BTreeSet<_> = track
            .script
            .dialogue()
            .map(|(line, _)| line.id.as_str())
            .collect();
        let positioned = &archive.analysis.dialogue_positions;
        let adopted = adopted_dialogue(ready.ledger());
        let dialogue = dialogue_lines
            .iter()
            .map(|&line| {
                let mut ranges =
                    adopted_dialogue_ranges(adopted.get(line).copied(), line, positioned)?;
                if let Some(readings) = positioned.get(line) {
                    let crossing = readings
                        .iter()
                        .filter(|read| {
                            ranges
                                .iter()
                                .any(|range| range.intersects(**read) == Ok(true))
                        })
                        .copied()
                        .collect::<Vec<_>>();
                    ranges.extend(crossing);
                }
                Ok(ranges)
            })
            .collect::<io::Result<Vec<_>>>()?;
        let mid_line = mid_line_joins(ir, &dialogue);
        let dialogue_spans = pause_dialogue_spans(archive, ready, &dialogue_lines, clock)?;
        let multi = ready.ledger().binding().voice().speaker.is_some();
        let se_points = if multi {
            BTreeMap::new()
        } else {
            se_program::bind_ledger_anchors(
                track,
                ready.ledger(),
                archive
                    .coverage
                    .as_ref()
                    .map(|c| &c.document.cue_candidates),
                positioned,
                &mut BTreeMap::new(),
            )?
        };
        let continuous = if multi {
            vec![]
        } else {
            continuous_se_spans(ir, track, &se_points)?
        };

        let pins: BTreeSet<_> = se_points
            .values()
            .map(|point| {
                let offset = i64::from(point.edge() == PointEdge::End);
                point.sample().value() - offset
            })
            .collect();
        let pinned = DisjointSpans::new(
            clock,
            pins.into_iter()
                .map(|start| SourceRange::from_values(clock, start, start + 1))
                .collect::<otohane_plan::Result<_>>()
                .map_err(invalid)?,
        )
        .map_err(invalid)?;
        pause_bounds::apply(
            ir,
            bounds,
            pause_quiet,
            protected,
            &borrowable,
            JoinConstraints {
                targets: Some(&targets),
                mid_line_joins: Some(&mid_line),
                continuous_se_program_spans: &continuous,
                dialogue: (!dialogue_spans.spans().is_empty()).then_some(&dialogue_spans),
                pinned_source: Some(&pinned),
            },
        )
        .map_err(invalid)
    }
}

fn pause_dialogue_spans(
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    dialogue_lines: &BTreeSet<&str>,
    clock: Clock<Source>,
) -> io::Result<DisjointSpans<Source>> {
    let readings = merge_source_spans(
        clock,
        archive
            .analysis
            .dialogue_positions
            .values()
            .flatten()
            .copied()
            .chain(
                archive
                    .dialogue_gaps
                    .iter()
                    .flat_map(|gaps| gaps.reading_ranges()),
            )
            .collect(),
    )?;
    let Some(gaps) = &archive.dialogue_gaps else {
        return Ok(readings);
    };
    let mut spans = readings.spans().to_vec();
    let vocal = gaps.vocal_ranges();
    for (segment, range) in ready.ledger().resolved_segments() {
        let SegmentKindV3::Use { lines, .. } = &segment.kind else {
            continue;
        };
        if !lines
            .iter()
            .any(|line| dialogue_lines.contains(line.as_str()))
            || readings.intersects(range).map_err(invalid)?
        {
            continue;
        }
        let first = vocal.partition_point(|span| span.end().value() <= range.start().value());
        for &span in vocal[first..]
            .iter()
            .take_while(|span| span.start().value() < range.end().value())
        {
            spans.extend(span.intersection(range).map_err(invalid)?);
        }
    }
    merge_source_spans(clock, spans)
}

pub(super) fn mid_line_joins(ir: &TimelineIr, dialogue: &[Vec<SourceRange>]) -> BTreeSet<usize> {
    let voice: Vec<_> = ir
        .items()
        .iter()
        .enumerate()
        .filter_map(|(index, item)| item.voice().map(|clip| (index, clip.source())))
        .collect();
    let mut ranges: Vec<(SourceRange, usize)> = dialogue
        .iter()
        .enumerate()
        .flat_map(|(line, ranges)| ranges.iter().map(move |&range| (range, line)))
        .collect();
    ranges.sort_unstable_by_key(|(range, line)| (range.start().value(), *line));
    let mut reach = Vec::with_capacity(ranges.len());
    for (range, _) in &ranges {
        let end = range.end().value();
        reach.push(reach.last().map_or(end, |&last: &i64| last.max(end)));
    }
    let lines_over = |clip: SourceRange| {
        let mut lines = BTreeSet::new();
        let upto = ranges.partition_point(|(range, _)| range.start().value() < clip.end().value());
        for index in (0..upto).rev() {
            if reach[index] <= clip.start().value() {
                break;
            }
            let (range, line) = ranges[index];
            if range.intersects(clip) == Ok(true) {
                lines.insert(line);
            }
        }
        lines
    };
    voice
        .windows(2)
        .filter_map(|pair| {
            let [(index, left), (_, right)] = [pair[0], pair[1]];
            let left = lines_over(left);
            (!left.is_empty() && !left.is_disjoint(&lines_over(right))).then_some(index)
        })
        .collect()
}

fn continuous_se_spans(
    ir: &TimelineIr,
    track: &PreparedTrack,
    by_id: &BTreeMap<&str, SourcePoint>,
) -> io::Result<Vec<(i64, i64)>> {
    let map = |point: &SourcePoint| {
        match point.edge() {
            PointEdge::End => ir.map_source_end(point.sample()),
            PointEdge::Inside | PointEdge::Start => ir.map_source_point(point.sample()),
        }
        .map_err(invalid)?
        .map(|frame| frame.value())
        .ok_or_else(|| invalid("continuous SE anchor is outside retained voice"))
    };
    track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Se {
                mode: CueMode::Stop,
                linked_start: Some(start),
                ..
            } => Some((start.as_str(), line.id.as_str())),
            _ => None,
        })
        .map(|(start, stop)| {
            let get = |id| {
                by_id.get(id).ok_or_else(|| {
                    invalid(format!("continuous SE cue {id} has no retained anchor"))
                })
            };
            Ok((map(get(start)?)?, map(get(stop)?)?))
        })
        .collect()
}
