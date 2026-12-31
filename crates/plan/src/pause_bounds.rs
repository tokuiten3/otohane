use std::{
    collections::{BTreeMap, BTreeSet},
    ops::{Bound::Excluded, RangeInclusive},
    sync::Arc,
};

use crate::{
    bundle::SourceMaterial,
    interval::{DisjointSpans, SourceRange},
    time::{Clock, Source, SourceFrame},
    timeline::{
        ClipRequest, GapPurpose, ItemRequest, SeamTransition, SilentGap, TimelineIr, TimelineItem,
    },
    Error, Result,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PauseBoundsFrames {
    pub min_frames: i64,
    pub max_frames: i64,
}

#[derive(Debug, Default)]
pub struct JoinConstraints<'a> {
    pub targets: BTreeMap<usize, i64>,
    pub mid_line_joins: BTreeSet<usize>,
    pub continuous_se_program_spans: &'a [(i64, i64)],
    pub dialogue: Option<&'a DisjointSpans<Source>>,
    /// Retained samples that SE point and end anchors address. They count as
    /// silence when quiet, but must remain addressable when trimming.
    pub pinned_source: Option<&'a DisjointSpans<Source>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeptPauseReason {
    NonQuietBreath,
    ContinuousSe,
    MidLine,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeptPause {
    pub left_item_idx: usize,
    pub reason: KeptPauseReason,
}

#[derive(Debug)]
pub struct PausePlan {
    pub ir: TimelineIr,
    pub kept: Vec<KeptPause>,
}

impl PausePlan {
    pub fn split_voice_at(&mut self, points: &[SourceFrame]) -> Result<()> {
        if points.is_empty() {
            return Ok(());
        }
        if !self.ir.se().is_empty() {
            return Err(Error::Invalid("pause split must run before SE placement"));
        }
        let splits = points
            .iter()
            .map(|point| (point.clock(), point.value()))
            .collect::<BTreeSet<_>>();
        self.ir = rebuild(&self.ir, &item_edits(&self.ir), None, &splits)?;
        Ok(())
    }
}

struct ItemEdit {
    source: Option<SourceRange>,
    trailing_gap: Option<SilentGap>,
    has_fade: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edge {
    Tail,
    Head,
}

struct Join {
    left_item: usize,
    right_item: usize,
    left: SourceRange,
    right: SourceRange,
    left_voices: RangeInclusive<usize>,
    right_voices: RangeInclusive<usize>,
    left_chain: SourceRange,
    right_chain: SourceRange,
    at: i64,
    existing: i64,
    tail: i64,
    head: i64,
    gap: i64,
}

fn item_edits(ir: &TimelineIr) -> Vec<ItemEdit> {
    let mut edits: Vec<_> = ir
        .items()
        .iter()
        .map(|item| ItemEdit {
            source: item.voice().map(|clip| clip.source()),
            trailing_gap: None,
            has_fade: false,
        })
        .collect();
    for seam in ir.seams() {
        if seam.transition != SeamTransition::None || seam.choice.is_some() {
            edits[seam.boundary_index].has_fade = true;
            edits[seam.boundary_index + 1].has_fade = true;
        }
    }
    edits
}

pub fn apply(
    ir: &TimelineIr,
    bounds: PauseBoundsFrames,
    quiet: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    borrowable: &DisjointSpans<Source>,
    constraints: JoinConstraints<'_>,
) -> Result<PausePlan> {
    if bounds.min_frames < 0
        || bounds.max_frames < bounds.min_frames
        || constraints.targets.values().any(|&frames| frames < 0)
    {
        return Err(Error::Invalid("invalid discontinuous pause bounds"));
    }
    if !ir.se().is_empty() {
        return Err(Error::Invalid("pause bounds must run before SE placement"));
    }
    let clock = quiet.clock();
    let pure = quiet.difference(protected)?;
    let unpinned = constraints
        .pinned_source
        .map(|pins| pure.difference(pins))
        .transpose()?;
    let trimmable = unpinned.as_ref().unwrap_or(&pure);
    let mut edits = item_edits(ir);
    let retained = retained_spans(&edits, clock)?;
    let eligible = pure.intersection(borrowable)?.difference(&retained)?;
    let mut available: BTreeMap<_, _> = eligible
        .spans()
        .iter()
        .map(|span| (span.start().value(), span.end().value()))
        .collect();
    let voices: Vec<_> = edits
        .iter()
        .enumerate()
        .filter_map(|(index, edit)| edit.source.map(|_| index))
        .collect();
    let mut kept = Vec::new();
    let mut changed = false;
    for (left_pos, pair) in voices.windows(2).enumerate() {
        let mid_line = constraints.mid_line_joins.contains(&pair[0]);
        let target = (!mid_line)
            .then(|| constraints.targets.get(&pair[1]).copied())
            .flatten();
        let Some(join) = join_at(ir, &edits, &voices, left_pos, target.is_some(), &pure)? else {
            continue;
        };
        let bounds = target.map_or(bounds, |frames| PauseBoundsFrames {
            min_frames: frames,
            max_frames: frames,
        });
        let continuous = constraints
            .continuous_se_program_spans
            .iter()
            .any(|&(start, stop)| start <= join.at && join.at <= stop);
        let breath = protected_edge(protected, join.left_chain, join.tail, Edge::Tail)?
            || protected_edge(protected, join.right_chain, join.head, Edge::Head)?;
        for reason in [
            breath.then_some(KeptPauseReason::NonQuietBreath),
            continuous.then_some(KeptPauseReason::ContinuousSe),
            mid_line.then_some(KeptPauseReason::MidLine),
        ]
        .into_iter()
        .flatten()
        {
            kept.push(KeptPause {
                left_item_idx: join.left_item,
                reason,
            });
        }
        if continuous || mid_line {
            continue;
        }
        if join.gap > bounds.max_frames && join.existing <= bounds.max_frames {
            let excess = join.gap - bounds.max_frames;
            changed |= trim_join(&mut edits, &voices, &join, excess, trimmable)?;
        } else if join.gap < bounds.min_frames {
            changed |= fill_join(
                ir,
                &mut edits,
                &mut available,
                &join,
                bounds.min_frames,
                target.is_some(),
                constraints.dialogue,
            )?;
        }
    }

    if !changed {
        return Ok(PausePlan {
            ir: ir.clone(),
            kept,
        });
    }
    let material = adjusted_material(ir, &edits, &retained, borrowable)?;
    let ir = rebuild(ir, &edits, Some(&material), &BTreeSet::new())?;
    Ok(PausePlan { ir, kept })
}

fn retained_spans(edits: &[ItemEdit], clock: Clock<Source>) -> Result<DisjointSpans<Source>> {
    DisjointSpans::new(
        clock,
        edits
            .iter()
            .filter_map(|edit| edit.source)
            .filter(|range| range.clock() == clock)
            .collect(),
    )
}

fn join_at(
    ir: &TimelineIr,
    edits: &[ItemEdit],
    voices: &[usize],
    left_pos: usize,
    targeted: bool,
    pure: &DisjointSpans<Source>,
) -> Result<Option<Join>> {
    let right_pos = left_pos + 1;
    let [left_item, right_item] = [voices[left_pos], voices[right_pos]];
    let (Some(left), Some(right)) = (edits[left_item].source, edits[right_item].source) else {
        return Ok(None);
    };
    let connected = |pos: usize| {
        let [left, right] = [voices[pos], voices[pos + 1]];
        matches!((edits[left].source, edits[right].source), (Some(a), Some(b)) if a.end() == b.start())
            && ir.items()[left].program().end() == ir.items()[right].program().start()
            && edits[left].trailing_gap.is_none()
            && !edits[left].has_fade
            && !edits[right].has_fade
    };
    let in_place = ir.items()[left_item + 1..right_item].iter().any(|item| {
        matches!(item, TimelineItem::Silence { gap, .. } if gap.purpose() == GapPurpose::InPlaceDrop)
    });
    if in_place
        || left.clock() != pure.clock()
        || right.clock() != pure.clock()
        || (!targeted && connected(left_pos))
        || edits[left_item].has_fade
        || edits[right_item].has_fade
    {
        return Ok(None);
    }
    let first = (0..left_pos)
        .rev()
        .take_while(|&pos| connected(pos))
        .last()
        .unwrap_or(left_pos);
    let last = (right_pos..voices.len() - 1)
        .take_while(|&pos| connected(pos))
        .last()
        .map_or(right_pos, |pos| pos + 1);
    let source_at = |pos: usize| edits[voices[pos]].source.expect("connected voice");
    let left_chain = SourceRange::new(source_at(first).start(), left.end())?;
    let right_chain = SourceRange::new(right.start(), source_at(last).end())?;
    let at = ir.items()[left_item].program().end().value();
    let existing = ir.items()[right_item].program().start().value() - at;
    let tail = quiet_edge(pure, left_chain, Edge::Tail);
    let head = quiet_edge(pure, right_chain, Edge::Head);
    let gap = existing
        .checked_add(tail)
        .and_then(|gap| gap.checked_add(head))
        .ok_or(Error::Overflow)?;
    Ok(Some(Join {
        left_item,
        right_item,
        left,
        right,
        left_voices: first..=left_pos,
        right_voices: right_pos..=last,
        left_chain,
        right_chain,
        at,
        existing,
        tail,
        head,
        gap,
    }))
}

fn trim_join(
    edits: &mut [ItemEdit],
    voices: &[usize],
    join: &Join,
    excess: i64,
    trimmable: &DisjointSpans<Source>,
) -> Result<bool> {
    let limit = |chain: SourceRange, quiet_frames: i64, edge: Edge| {
        if quiet_frames < chain.len() {
            quiet_edge(trimmable, chain, edge)
        } else {
            0
        }
    };
    let trim_left = excess.min(limit(join.left_chain, join.tail, Edge::Tail));
    let trim_right = excess - trim_left;
    if trim_right > limit(join.right_chain, join.head, Edge::Head) {
        return Ok(false);
    }
    trim_chain(
        edits,
        voices[join.left_voices.clone()].iter().rev(),
        trim_left,
        Edge::Tail,
    )?;
    trim_chain(
        edits,
        voices[join.right_voices.clone()].iter(),
        trim_right,
        Edge::Head,
    )?;
    Ok(true)
}

fn fill_join(
    ir: &TimelineIr,
    edits: &mut [ItemEdit],
    available: &mut BTreeMap<i64, i64>,
    join: &Join,
    min_frames: i64,
    targeted: bool,
    dialogue: Option<&DisjointSpans<Source>>,
) -> Result<bool> {
    let needs_fill = targeted
        || dialogue.is_none_or(|dialogue| {
            let before = (0..=join.left_item).rev();
            let after = join.right_item..ir.items().len();
            dialogue_distance(ir, edits, dialogue, before, Edge::Tail, min_frames)
                .saturating_add(join.existing)
                .saturating_add(dialogue_distance(
                    ir,
                    edits,
                    dialogue,
                    after,
                    Edge::Head,
                    min_frames,
                ))
                < min_frames
        });
    if join.gap == 0 && !needs_fill {
        return Ok(false);
    }
    let need = min_frames - join.gap;
    let end = join.left.end().value();
    let clip = ir.items()[join.left_item].voice().expect("voice index");
    let extent = clip.material().bundle().frames();
    let ext_left = take_after(available, end, need.min(extent - end));
    let ext_right = take_before(available, join.right.start().value(), need - ext_left);
    let new_left_end = join.left.end().checked_add(ext_left)?;
    let new_right_start = join.right.start().checked_add(-ext_right)?;
    let borrowed = ext_left > 0 || ext_right > 0;
    if borrowed {
        edits[join.left_item].source = Some(SourceRange::new(join.left.start(), new_left_end)?);
        edits[join.right_item].source = Some(SourceRange::new(new_right_start, join.right.end())?);
    }
    let reconnected = !targeted && join.existing == 0 && new_left_end == new_right_start;
    let fill = need - ext_left - ext_right;
    let filled = needs_fill && fill > 0 && !reconnected;
    if filled {
        edits[join.left_item].trailing_gap =
            Some(SilentGap::new(fill, GapPurpose::DeclaredPause, clip.id())?);
    }
    Ok(borrowed || filled)
}

fn adjusted_material(
    ir: &TimelineIr,
    edits: &[ItemEdit],
    retained: &DisjointSpans<Source>,
    borrowable: &DisjointSpans<Source>,
) -> Result<Arc<SourceMaterial>> {
    let clock = retained.clock();
    let adjusted = retained_spans(edits, clock)?;
    let restored = adjusted.difference(retained)?;
    let original = ir
        .items()
        .iter()
        .filter_map(TimelineItem::voice)
        .find(|clip| clip.source().clock() == clock)
        .expect("adjusted source has retained voice")
        .material();
    let deleted = original.deleted().difference(&restored)?;
    let trimmed = retained.difference(&adjusted)?.difference(&deleted)?;
    Ok(Arc::new(SourceMaterial::new_with_borrowable_deletions(
        original.bundle().clone(),
        deleted.clone(),
        borrowable.intersection(&deleted)?,
        original.clean().union(&trimmed)?,
    )?))
}

fn trim_chain<'a>(
    edits: &mut [ItemEdit],
    items: impl Iterator<Item = &'a usize>,
    mut frames: i64,
    edge: Edge,
) -> Result<()> {
    for &index in items {
        if frames == 0 {
            break;
        }
        let range = edits[index].source.expect("connected voice");
        if frames >= range.len() {
            edits[index].source = None;
            frames -= range.len();
        } else {
            edits[index].source = Some(if edge == Edge::Tail {
                SourceRange::new(range.start(), range.end().checked_add(-frames)?)?
            } else {
                SourceRange::new(range.start().checked_add(frames)?, range.end())?
            });
            break;
        }
    }
    Ok(())
}

fn dialogue_distance(
    ir: &TimelineIr,
    edits: &[ItemEdit],
    dialogue: &DisjointSpans<Source>,
    items: impl Iterator<Item = usize>,
    edge: Edge,
    limit: i64,
) -> i64 {
    let mut distance = 0_i64;
    for index in items {
        if edge == Edge::Tail {
            distance = distance.saturating_add(
                edits[index]
                    .trailing_gap
                    .as_ref()
                    .map_or(0, SilentGap::length),
            );
        }
        if distance >= limit {
            break;
        }
        if let Some(range) = edits[index].source {
            if let Some(frames) = dialogue_edge_distance(dialogue, range, edge) {
                return distance.saturating_add(frames).min(limit);
            }
            distance = distance.saturating_add(range.len());
        } else if let TimelineItem::Silence { gap, .. } = &ir.items()[index] {
            distance = distance.saturating_add(gap.length());
        }
    }
    limit
}

fn dialogue_edge_distance(
    dialogue: &DisjointSpans<Source>,
    range: SourceRange,
    edge: Edge,
) -> Option<i64> {
    if dialogue.clock() != range.clock() {
        return None;
    }
    let spans = dialogue.spans();
    let start = range.start().value();
    let end = range.end().value();
    if edge == Edge::Tail {
        let index = spans.partition_point(|span| span.start().value() < end);
        let span = spans.get(index.checked_sub(1)?)?;
        (span.end().value() > start).then_some(end - span.end().value().min(end))
    } else {
        let index = spans.partition_point(|span| span.end().value() <= start);
        let span = spans.get(index)?;
        (span.start().value() < end).then_some(span.start().value().max(start) - start)
    }
}

fn quiet_edge(quiet: &DisjointSpans<Source>, range: SourceRange, edge: Edge) -> i64 {
    let start = range.start().value();
    let end = range.end().value();
    let sample = if edge == Edge::Tail { end - 1 } else { start };
    let spans = quiet.spans();
    let index = spans.partition_point(|span| span.end().value() <= sample);
    let Some(span) = spans
        .get(index)
        .filter(|span| span.start().value() <= sample)
    else {
        return 0;
    };
    if edge == Edge::Tail {
        end - start.max(span.start().value())
    } else {
        end.min(span.end().value()) - start
    }
}

fn protected_edge(
    protected: &DisjointSpans<Source>,
    range: SourceRange,
    pure_frames: i64,
    edge: Edge,
) -> Result<bool> {
    if pure_frames == range.len() {
        return Ok(false);
    }
    let start = if edge == Edge::Tail {
        range.end().value() - pure_frames - 1
    } else {
        range.start().value() + pure_frames
    };
    protected.intersects(SourceRange::from_values(range.clock(), start, start + 1)?)
}

fn take_after(available: &mut BTreeMap<i64, i64>, at: i64, need: i64) -> i64 {
    let Some(stop) = available.remove(&at) else {
        return 0;
    };
    let frames = need.min(stop - at);
    if at + frames < stop {
        available.insert(at + frames, stop);
    }
    frames
}

fn take_before(available: &mut BTreeMap<i64, i64>, at: i64, need: i64) -> i64 {
    let Some((&start, &stop)) = available.range(..at).next_back() else {
        return 0;
    };
    if stop != at {
        return 0;
    }
    let frames = need.min(at - start);
    available.remove(&start);
    if start < at - frames {
        available.insert(start, at - frames);
    }
    frames
}

fn rebuild(
    ir: &TimelineIr,
    edits: &[ItemEdit],
    updated: Option<&Arc<SourceMaterial>>,
    splits: &BTreeSet<(Clock<Source>, i64)>,
) -> Result<TimelineIr> {
    let mut requests = Vec::new();
    let mut indices = Vec::with_capacity(edits.len());
    for (item, edit) in ir.items().iter().zip(edits) {
        let first = requests.len();
        match (item, edit.source) {
            (TimelineItem::Voice(clip), Some(range)) => {
                let clock = range.clock();
                let material = updated
                    .filter(|material| clock == material.bundle().clock())
                    .unwrap_or(clip.material());
                let first = range.start().value();
                let last = range.end().value();
                let mut start = first;
                for end in splits
                    .range((Excluded((clock, first)), Excluded((clock, last))))
                    .map(|&(_, end)| end)
                    .chain([last])
                {
                    let id = if start == first {
                        clip.id().to_owned()
                    } else {
                        format!("{}:split:{start}", clip.id())
                    };
                    requests.push(ItemRequest::Voice(ClipRequest::new(
                        id,
                        Arc::clone(material),
                        SourceRange::from_values(clock, start, end)?,
                        clip.gain(),
                    )?));
                    start = end;
                }
            }
            (TimelineItem::Voice(_), None) => {}
            (TimelineItem::Silence { gap, .. }, _) => {
                requests.push(ItemRequest::Silence(gap.clone()));
            }
        }
        indices.push((requests.len() > first).then_some(first..requests.len()));
        if let Some(gap) = &edit.trailing_gap {
            requests.push(ItemRequest::Silence(gap.clone()));
        }
    }
    let seams = ir
        .seams()
        .iter()
        .filter_map(|seam| {
            let left = indices.get(seam.boundary_index)?.as_ref()?;
            let right = indices.get(seam.boundary_index + 1)?.as_ref()?;
            (left.end == right.start)
                .then(|| seam.request_at(left.end - 1))
                .flatten()
        })
        .collect();
    TimelineIr::new(ir.clock(), requests, seams, vec![])
}
