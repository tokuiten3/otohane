use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Bound::Excluded,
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
    pub targets: Option<&'a BTreeMap<usize, i64>>,
    pub mid_line_joins: Option<&'a BTreeSet<usize>>,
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
        || constraints
            .targets
            .is_some_and(|targets| targets.values().any(|&frames| frames < 0))
    {
        return Err(Error::Invalid("invalid discontinuous pause bounds"));
    }
    if !ir.se().is_empty() {
        return Err(Error::Invalid("pause bounds must run before SE placement"));
    }
    let clock = quiet.clock();
    let pure = quiet.difference(protected)?;
    let trimmable = constraints
        .pinned_source
        .map(|pins| pure.difference(pins))
        .transpose()?;
    let mut edits = item_edits(ir);
    let retained = DisjointSpans::new(
        clock,
        edits
            .iter()
            .filter_map(|edit| edit.source)
            .filter(|range| range.clock() == clock)
            .collect(),
    )?;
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
        let right_pos = left_pos + 1;
        let [left_idx, right_idx] = [pair[0], pair[1]];
        let (Some(left), Some(right)) = (edits[left_idx].source, edits[right_idx].source) else {
            continue;
        };
        let mid_line = constraints
            .mid_line_joins
            .is_some_and(|joins| joins.contains(&left_idx));
        let target = (!mid_line)
            .then(|| constraints.targets.and_then(|m| m.get(&right_idx)).copied())
            .flatten();
        let bounds = target.map_or(bounds, |frames| PauseBoundsFrames {
            min_frames: frames,
            max_frames: frames,
        });
        let connected = |pos: usize| {
            let left = voices[pos];
            let right = voices[pos + 1];
            matches!((edits[left].source, edits[right].source), (Some(a), Some(b)) if a.end() == b.start())
                && ir.items()[left].program().end() == ir.items()[right].program().start()
                && edits[left].trailing_gap.is_none()
                && !edits[left].has_fade
                && !edits[right].has_fade
        };
        // An in-place drop keeps the program length, so its pause is not resized.
        let in_place = ir.items()[left_idx + 1..right_idx].iter().any(|item| {
            matches!(item, TimelineItem::Silence { gap, .. } if gap.purpose() == GapPurpose::InPlaceDrop)
        });
        if in_place
            || left.clock() != clock
            || right.clock() != clock
            || (target.is_none() && connected(left_pos))
            || edits[left_idx].has_fade
            || edits[right_idx].has_fade
        {
            continue;
        }
        let left_start = (0..left_pos)
            .rev()
            .take_while(|&pos| connected(pos))
            .last()
            .unwrap_or(left_pos);
        let right_end = (right_pos..voices.len() - 1)
            .take_while(|&pos| connected(pos))
            .last()
            .map_or(right_pos, |pos| pos + 1);
        let left_chain = SourceRange::new(
            edits[voices[left_start]]
                .source
                .expect("connected voice")
                .start(),
            left.end(),
        )?;
        let right_chain = SourceRange::new(
            right.start(),
            edits[voices[right_end]]
                .source
                .expect("connected voice")
                .end(),
        )?;
        let seam = ir.items()[left_idx].program().end().value();
        let existing = ir.items()[right_idx].program().start().value() - seam;
        let tail = quiet_edge(&pure, left_chain, true);
        let head = quiet_edge(&pure, right_chain, false);
        let gap = existing
            .checked_add(tail)
            .and_then(|gap| gap.checked_add(head))
            .ok_or(Error::Overflow)?;
        let continuous = constraints
            .continuous_se_program_spans
            .iter()
            .any(|&(start, stop)| start <= seam && seam <= stop);
        // A measured pause can contain protected audio even if the envelope
        // labels it quiet. A protected sample can also end the pure edge run.
        let breath = protected_edge(protected, left_chain, tail, true)?
            || protected_edge(protected, right_chain, head, false)?;
        for reason in [
            breath.then_some(KeptPauseReason::NonQuietBreath),
            continuous.then_some(KeptPauseReason::ContinuousSe),
            mid_line.then_some(KeptPauseReason::MidLine),
        ]
        .into_iter()
        .flatten()
        {
            kept.push(KeptPause {
                left_item_idx: left_idx,
                reason,
            });
        }
        if gap > bounds.max_frames && !continuous && !mid_line && existing <= bounds.max_frames {
            let excess = gap - bounds.max_frames;
            let max_left = if tail < left_chain.len() {
                trimmable
                    .as_ref()
                    .map_or(tail, |quiet| quiet_edge(quiet, left_chain, true))
            } else {
                0
            };
            let max_right = if head < right_chain.len() {
                trimmable
                    .as_ref()
                    .map_or(head, |quiet| quiet_edge(quiet, right_chain, false))
            } else {
                0
            };
            let trim_left = excess.min(max_left);
            let trim_right = excess - trim_left;
            if trim_right > max_right {
                continue;
            }
            trim_chain(
                &mut edits,
                voices[left_start..=left_pos].iter().rev(),
                trim_left,
                true,
            )?;
            trim_chain(
                &mut edits,
                voices[right_pos..=right_end].iter(),
                trim_right,
                false,
            )?;
            changed = true;
        } else if gap < bounds.min_frames && !mid_line && !continuous {
            let needs_fill = target.is_some()
                || constraints.dialogue.is_none_or(|dialogue| {
                    let left_distance = dialogue_distance(
                        ir,
                        &edits,
                        dialogue,
                        (0..=left_idx).rev(),
                        true,
                        bounds.min_frames,
                    );
                    let right_distance = dialogue_distance(
                        ir,
                        &edits,
                        dialogue,
                        right_idx..ir.items().len(),
                        false,
                        bounds.min_frames,
                    );
                    left_distance
                        .saturating_add(existing)
                        .saturating_add(right_distance)
                        < bounds.min_frames
                });
            if target.is_none() && gap == 0 && !needs_fill {
                continue;
            }
            let need = bounds.min_frames - gap;
            let end = left.end().value();
            let clip = ir.items()[left_idx].voice().expect("voice index");
            let extent = clip.material().bundle().frames();
            let ext_left = take_after(&mut available, end, need.min(extent - end));
            let start = right.start().value();
            let ext_right = take_before(&mut available, start, need - ext_left);
            let new_left_end = left.end().checked_add(ext_left)?;
            let new_right_start = right.start().checked_add(-ext_right)?;
            if ext_left > 0 || ext_right > 0 {
                edits[left_idx].source = Some(SourceRange::new(left.start(), new_left_end)?);
                edits[right_idx].source = Some(SourceRange::new(new_right_start, right.end())?);
                changed = true;
            }
            // Restoring the entire dropped wait reconnects a continuous source
            // take, so inserting synthetic silence would split unbroken audio.
            let reconnected = target.is_none() && existing == 0 && new_left_end == new_right_start;
            let fill = need - ext_left - ext_right;
            if needs_fill && fill > 0 && !reconnected {
                edits[left_idx].trailing_gap =
                    Some(SilentGap::new(fill, GapPurpose::DeclaredPause, clip.id())?);
                changed = true;
            }
        }
    }

    if !changed {
        return Ok(PausePlan {
            ir: ir.clone(),
            kept,
        });
    }
    let adjusted = DisjointSpans::new(
        clock,
        edits
            .iter()
            .filter_map(|edit| edit.source)
            .filter(|range| range.clock() == clock)
            .collect(),
    )?;
    let restored = adjusted.difference(&retained)?;
    let updated = ir
        .items()
        .iter()
        .filter_map(TimelineItem::voice)
        .find(|clip| clip.source().clock() == clock)
        .expect("adjusted source has retained voice")
        .material();
    let deleted = updated.deleted().difference(&restored)?;
    let trimmed = retained.difference(&adjusted)?.difference(&deleted)?;
    let material = Arc::new(SourceMaterial::new_with_borrowable_deletions(
        updated.bundle().clone(),
        deleted.clone(),
        borrowable.intersection(&deleted)?,
        updated.clean().union(&trimmed)?,
    )?);
    let ir = rebuild(ir, &edits, Some(&material), &BTreeSet::new())?;
    Ok(PausePlan { ir, kept })
}

fn trim_chain<'a>(
    edits: &mut [ItemEdit],
    items: impl Iterator<Item = &'a usize>,
    mut frames: i64,
    tail: bool,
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
            edits[index].source = Some(if tail {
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
    tail: bool,
    limit: i64,
) -> i64 {
    let mut distance = 0_i64;
    for index in items {
        if tail {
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
            if let Some(edge) = dialogue_edge_distance(dialogue, range, tail) {
                return distance.saturating_add(edge).min(limit);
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
    tail: bool,
) -> Option<i64> {
    if dialogue.clock() != range.clock() {
        return None;
    }
    let spans = dialogue.spans();
    let start = range.start().value();
    let end = range.end().value();
    if tail {
        let index = spans.partition_point(|span| span.start().value() < end);
        let span = spans.get(index.checked_sub(1)?)?;
        (span.end().value() > start).then_some(end - span.end().value().min(end))
    } else {
        let index = spans.partition_point(|span| span.end().value() <= start);
        let span = spans.get(index)?;
        (span.start().value() < end).then_some(span.start().value().max(start) - start)
    }
}

fn quiet_edge(quiet: &DisjointSpans<Source>, range: SourceRange, tail: bool) -> i64 {
    let start = range.start().value();
    let end = range.end().value();
    let sample = if tail { end - 1 } else { start };
    let spans = quiet.spans();
    let index = spans.partition_point(|span| span.end().value() <= sample);
    let Some(span) = spans
        .get(index)
        .filter(|span| span.start().value() <= sample)
    else {
        return 0;
    };
    if tail {
        end - start.max(span.start().value())
    } else {
        end.min(span.end().value()) - start
    }
}

fn protected_edge(
    protected: &DisjointSpans<Source>,
    range: SourceRange,
    pure_frames: i64,
    tail: bool,
) -> Result<bool> {
    if pure_frames == range.len() {
        return Ok(false);
    }
    let start = if tail {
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
    let mut materials = BTreeMap::new();
    for (item, edit) in ir.items().iter().zip(edits) {
        let first = requests.len();
        match (item, edit.source) {
            (TimelineItem::Voice(clip), Some(range)) => {
                let clock = range.clock();
                let material = updated
                    .filter(|material| clock == material.bundle().clock())
                    .cloned()
                    .unwrap_or_else(|| {
                        materials
                            .entry(clock)
                            .or_insert_with(|| Arc::new(clip.material().clone()))
                            .clone()
                    });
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
                        material.clone(),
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
