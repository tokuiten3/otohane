use crate::util::InvalidResultExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::{analysis::CandidateGeometry, script::LineKind, work::PreparedTrack};
use otohane_perception::dialogue::performed_sound::allows_se_overlap;
use otohane_plan::{
    decisions::PointEdge,
    interval::{DisjointSpans, SourceRange},
    observation::{AcousticEnvelope, AsrPositionEvidence, AsrTranscript},
    time::{Source, SourceFrame},
};

use super::{dialogue::CoarseAlignment, dialogue_gaps::Reading};

const CAL_42_MAX_INTER_FRAGMENT_GAP_MS: i64 = 120;

fn acoustic_points(
    spans: &[SourceRange],
    envelope: &AcousticEnvelope,
    left: i64,
    right: i64,
    mut add: impl FnMut(SourceRange, SourceFrame, PointEdge),
) -> io::Result<()> {
    if left >= right {
        return Ok(());
    }
    let first = spans.partition_point(|r| r.end().value() <= left);
    let last = spans.partition_point(|r| r.start().value() < right);
    let spans = &spans[first..last];
    let Some(first) = spans.first() else {
        return Ok(());
    };
    let limit = i64::from(first.clock().rate().hz()) * CAL_42_MAX_INTER_FRAGMENT_GAP_MS / 1000;
    let gap = |a: SourceRange, b: SourceRange| b.start().value() - a.end().value();
    let fragments: Vec<_> = spans
        .iter()
        .enumerate()
        .map(|(i, &r)| {
            let before = if i == 0 {
                (r.start().value() - left).max(0)
            } else {
                gap(spans[i - 1], r)
            };
            let after = spans
                .get(i + 1)
                .map_or_else(|| (right - r.end().value()).max(0), |&next| gap(r, next));
            (r, r.len() <= limit && r.len() <= before + after)
        })
        .collect();
    for group in
        fragments.chunk_by(|&(a, short_a), &(b, short_b)| short_a && short_b && gap(a, b) <= limit)
    {
        let mut strongest = None;
        for (i, &(range, _)) in group.iter().enumerate() {
            let start = range.start().value().max(left);
            let end = range.end().value().min(right);
            let measured = SourceRange::from_values(range.clock(), start, end).or_invalid()?;
            if i == 0 && start == range.start().value() {
                add(measured, range.start(), PointEdge::Start);
            }
            if i + 1 == group.len() && end == range.end().value() {
                add(measured, range.end(), PointEdge::End);
            }
            let windows = &envelope.windows;
            let first = windows.partition_point(|w| w.range.start().value() < start);
            for w in windows[first..]
                .iter()
                .take_while(|w| w.range.end().value() <= end)
            {
                let rms = w.channels.iter().map(|ch| ch.rms).fold(0., f64::max);
                if rms > 0. && strongest.is_none_or(|(best, _, _, _)| rms >= best) {
                    strongest = Some((rms, measured, range.start(), w.range.start()));
                }
            }
        }
        if let Some((_, measured, onset, at)) = strongest {
            if onset == measured.start() {
                add(measured, onset, PointEdge::Start);
            }
            add(
                measured,
                at,
                if at == measured.start() {
                    PointEdge::Start
                } else {
                    PointEdge::Inside
                },
            );
        }
    }
    Ok(())
}

fn back_through(ranges: &[SourceRange], mut edge: i64) -> i64 {
    while let Some(start) = ranges
        .iter()
        .filter(|r| r.start().value() < edge && r.end().value() >= edge)
        .map(|r| r.start().value())
        .min()
    {
        edge = start;
    }
    edge
}

fn on_through(ranges: &[SourceRange], mut edge: i64) -> i64 {
    while let Some(end) = ranges
        .iter()
        .filter(|r| r.start().value() <= edge && r.end().value() > edge)
        .map(|r| r.end().value())
        .max()
    {
        edge = end;
    }
    edge
}

pub(super) fn measure(
    track: &PreparedTrack,
    readings: &[Reading],
    coarse: &CoarseAlignment,
    asr: &AsrTranscript,
    audible: &DisjointSpans<Source>,
    envelope: &AcousticEnvelope,
) -> io::Result<CandidateGeometry> {
    let mut edges = BTreeSet::new();
    let mut ranges = BTreeSet::new();
    let script = &track.script.lines;
    let extent = track.snapshot.bundle().extent();
    let mut by_line = BTreeMap::<_, Vec<_>>::new();
    for (index, segment) in asr.segments.iter().enumerate() {
        if let Some(line) = coarse.position(index) {
            by_line.entry(line).or_default().push(segment.range);
        }
    }
    for read in readings {
        let [start, end] = read.range;
        let range = SourceRange::from_values(extent.clock(), start, end).or_invalid()?;
        by_line
            .entry(read.dialogue_id.as_str())
            .or_default()
            .push(range);
    }
    for (index, line) in script.iter().enumerate() {
        let LineKind::Se { label, .. } = &line.kind else {
            continue;
        };
        let allow_nonverbal_overlap = track
            .labels
            .as_ref()
            .and_then(|l| l.bindings.get(label))
            .is_some_and(|binding| binding.allow_nonverbal_overlap);
        let previous = script[..index]
            .iter()
            .rev()
            .find_map(|l| by_line.get(l.id.as_str()))
            .map_or(&[][..], Vec::as_slice);
        let mut following = script[index + 1..].iter().filter_map(|l| {
            by_line
                .get(l.id.as_str())
                .map(|ranges| (l, ranges.as_slice()))
        });
        let next = following
            .clone()
            .next()
            .map_or(&[][..], |(_, ranges)| ranges);
        let mut points = BTreeMap::new();
        let mut add = |range: SourceRange, sample: SourceFrame, edge| {
            points.entry((sample.value(), edge as u8)).or_insert(range);
        };
        for &range in previous {
            add(range, range.end(), PointEdge::End);
        }
        for &range in next {
            add(range, range.start(), PointEdge::Start);
        }
        let after = following
            .find(|(l, _)| {
                !allow_nonverbal_overlap || !matches!(&l.kind, LineKind::Dialogue(text) if allows_se_overlap(text, &track.project))
            })
            .map_or(&[][..], |(_, ranges)| ranges);
        let left = previous
            .iter()
            .map(|r| r.end().value())
            .max()
            .unwrap_or(extent.start().value());
        let right = after
            .iter()
            .map(|r| r.start().value())
            .min()
            .unwrap_or(extent.end().value());
        let section = if allow_nonverbal_overlap {
            (back_through(previous, left), on_through(after, right))
        } else {
            (left, right)
        };
        for segment in &asr.segments {
            let range = segment.range;
            if segment.position == AsrPositionEvidence::ProviderVerified {
                if (section.0..=section.1).contains(&range.start().value()) {
                    add(range, range.start(), PointEdge::Start);
                }
                if (section.0..=section.1).contains(&range.end().value()) {
                    add(range, range.end(), PointEdge::End);
                }
            }
        }
        acoustic_points(audible.spans(), envelope, left, right, &mut add)?;
        if section != (left, right) {
            acoustic_points(audible.spans(), envelope, section.0, section.1, &mut add)?;
        }
        for ((frame, _), range) in points {
            edges.insert(frame);
            ranges.insert([range.start().value(), range.end().value()]);
        }
    }
    Ok(CandidateGeometry {
        edges: edges.into_iter().collect(),
        ranges: ranges.into_iter().collect(),
    })
}
