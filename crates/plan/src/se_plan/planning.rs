use super::{
    overlap,
    placement::ResolvedLayer,
    timing::{crosses_continuous, Gaps},
    Anchor, BoundarySide, Cue, CueTiming, Duration, Resolved, ResolvedDuration, ResolvedSpacing,
    SePlan, SpacingReview, StartPosition,
};
use crate::{se::GainDb, time::ProgramFrame, timeline::TimelineIr, Error, Result};
use std::collections::{BTreeMap, BTreeSet};

type ReviewReason = &'static str;

const UNSAFE_INSERTION: ReviewReason =
    "SE spacing can split continuous audio only in verified quiet outside protected audio; reselect the SE placement";

/// `can_insert` decides whether new silence may be inserted at a program frame,
/// including boundaries between contiguous retained clips.
pub fn plan(
    ir: &TimelineIr,
    cues: &[Cue],
    common_gain: GainDb,
    timing: &BTreeMap<String, CueTiming>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<SePlan> {
    if !ir.se().is_empty() {
        return Err(Error::Invalid(
            "SE planning must run on a timeline without SE",
        ));
    }
    let mut resolved = resolve_cues(ir, cues, common_gain, &can_insert)?;
    validate_timing(ir, cues, timing)?;
    let mut gaps = Gaps::new(ir);
    let mut reviews = apply_voice_leads(&mut resolved, timing, &mut gaps, &can_insert)?;
    let unspaced = apply_spacing(&mut resolved, &mut gaps, &can_insert)?;
    reserve_tail(&resolved, timing, &mut gaps)?;
    let expanded = ir.with_inserted_silence(gaps.insertions()?)?;
    let mut layers = Vec::new();
    for (i, r) in resolved.iter().enumerate() {
        layers.extend(r.place(&gaps)?);
        let Some(spacing) = r.spacing else {
            continue;
        };
        if r.missing_room(spacing, &gaps)? > 0
            && !reviews.iter().any(|review| review.cue_id == r.cue.id)
        {
            reviews.push(SpacingReview {
                cue_id: r.cue.id.clone(),
                reason: unspaced
                    .get(&i)
                    .copied()
                    .unwrap_or("final spacing remains below the required gap"),
            });
        }
    }
    let overlaps = overlap::find(&layers)?;
    let placements = layers.into_iter().map(|layer| layer.placement).collect();
    Ok(SePlan {
        ir: expanded.with_added_se(placements)?,
        overlaps,
        reviews,
    })
}

fn resolve_cues<'a>(
    ir: &TimelineIr,
    cues: &'a [Cue],
    common_gain: GainDb,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<Vec<Resolved<'a>>> {
    let clock = ir.clock();
    let mut ids = BTreeSet::new();
    let mut resolved = Vec::new();
    for cue in cues {
        if cue.id.trim().is_empty() || !ids.insert(&cue.id) {
            return Err(Error::DuplicateId);
        }
        if cue.layers.is_empty() {
            return Err(Error::Invalid("SE cue has no layers"));
        }
        if cue.layers[0].layer_offset != 0 {
            return Err(Error::Invalid("first SE layer must start at zero"));
        }
        let start = cue.anchor.resolve(ir)?.value();
        let duration = match cue.duration {
            Duration::Once => ResolvedDuration::Once,
            Duration::Until { stop, post_roll } => {
                if post_roll < 0 {
                    return Err(Error::OutOfBounds);
                }
                ResolvedDuration::Until {
                    end: stop.resolve(ir)?.value(),
                    stop,
                    post_roll,
                }
            }
        };
        let spacing = cue
            .spacing
            .map(|spacing| {
                if spacing.minimum_gap < 0 {
                    return Err(Error::OutOfBounds);
                }
                Ok(ResolvedSpacing {
                    next: Anchor::Point(spacing.next_voice).resolve(ir)?.value(),
                    minimum_gap: spacing.minimum_gap,
                })
            })
            .transpose()?;
        let position = if matches!(duration, ResolvedDuration::Once)
            && spacing.is_some_and(|s| s.next == start)
            && ir.is_item_boundary(start)
            && can_insert(clock.at(start)?)?
        {
            StartPosition::Inside(0)
        } else {
            StartPosition::Boundary(cue.anchor.into())
        };
        let layers = cue
            .layers
            .iter()
            .map(|layer| ResolvedLayer::new(layer, cue, duration, clock.rate(), common_gain))
            .collect::<Result<_>>()?;
        resolved.push(Resolved {
            cue,
            layers,
            start,
            duration,
            spacing,
            position,
        });
    }
    Ok(resolved)
}

fn validate_timing(
    ir: &TimelineIr,
    cues: &[Cue],
    timing: &BTreeMap<String, CueTiming>,
) -> Result<()> {
    if timing
        .keys()
        .any(|id| !cues.iter().any(|cue| cue.id == *id))
    {
        return Err(Error::Invalid("timing names an unknown SE cue"));
    }
    for timing in timing.values() {
        if timing.minimum_after_voice < 0 || timing.tail_after_se < 0 {
            return Err(Error::OutOfBounds);
        }
        for frame in [timing.previous_voice_end, timing.following_voice_start]
            .into_iter()
            .flatten()
        {
            if frame.clock() != ir.clock() {
                return Err(Error::ClockMismatch);
            }
            if frame.value() > ir.length() {
                return Err(Error::OutOfBounds);
            }
        }
        if timing.tail_after_se > 0 && timing.following_voice_start.is_some() {
            return Err(Error::Invalid(
                "SE tail timing is only for a cue without following voice",
            ));
        }
    }
    Ok(())
}

fn apply_voice_leads(
    resolved: &mut [Resolved<'_>],
    timing: &BTreeMap<String, CueTiming>,
    gaps: &mut Gaps<'_>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<Vec<SpacingReview>> {
    let mut order: Vec<_> = (0..resolved.len()).collect();
    order.sort_by_key(|&i| resolved[i].start);
    let mut reviews = Vec::new();
    for i in order {
        let cue = resolved[i].cue;
        let Some(timing) = timing.get(&cue.id) else {
            continue;
        };
        if let Some(reason) = make_lead(resolved, i, timing, gaps, &can_insert)? {
            reviews.push(SpacingReview {
                cue_id: cue.id.clone(),
                reason,
            });
        }
    }
    Ok(reviews)
}

fn make_lead(
    resolved: &mut [Resolved<'_>],
    index: usize,
    timing: &CueTiming,
    gaps: &mut Gaps<'_>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<Option<ReviewReason>> {
    let ir = gaps.ir;
    let cue = &resolved[index];
    let start = cue.start;
    if timing
        .following_voice_start
        .is_some_and(|next| next.value() < start)
    {
        return Ok(Some("following dialogue is before the chosen SE anchor"));
    }
    if timing.minimum_after_voice == 0 {
        return Ok(None);
    }
    let Some(previous) = timing.previous_voice_end else {
        return Ok(Some(
            "preceding dialogue is unavailable for minimum SE lead",
        ));
    };
    let previous = previous.value();
    let (first, _) = cue.extents(gaps)?;
    let required = gaps
        .shifted(previous, BoundarySide::Before)?
        .checked_add(timing.minimum_after_voice)
        .ok_or(Error::Overflow)?;
    if first >= required {
        return Ok(None);
    }
    if previous > start {
        return Ok(Some("preceding dialogue ends after the chosen SE anchor"));
    }
    let needed = required - first;
    let boundaries = ir
        .items()
        .iter()
        .rev()
        .map(|item| item.program().end().value())
        .chain([0])
        .filter(|at| (previous..=start).contains(at));
    let mut blocked = false;
    for at in boundaries {
        let frame = ir.clock().at(at)?;
        if !can_insert(frame)? {
            blocked = true;
            continue;
        }
        let parked = match (cue.position, cue.duration) {
            _ if at < start => None,
            (StartPosition::Boundary(BoundarySide::After), _) => None,
            (StartPosition::Inside(offset), _) => Some(offset),
            (StartPosition::Boundary(BoundarySide::Before), ResolvedDuration::Once) => Some(0),
            (StartPosition::Boundary(BoundarySide::Before), _) => continue,
        };
        if ir.silence_insertion_conflict(frame)?.is_some()
            || crosses_continuous(resolved, gaps, at)?
        {
            continue;
        }
        if let Some(offset) = parked {
            let offset = needed.checked_add(offset).ok_or(Error::Overflow)?;
            if offset > gaps.length_at(at) {
                gaps.extend(at, offset - gaps.length_at(at))?;
            }
            resolved[index].position = StartPosition::Inside(offset);
        } else {
            gaps.extend(at, needed)?;
        }
        return Ok(None);
    }
    Ok(Some(if blocked {
        UNSAFE_INSERTION
    } else {
        "no usable boundary can add silence before the chosen SE anchor; reselect the SE placement"
    }))
}

fn apply_spacing(
    resolved: &mut [Resolved<'_>],
    gaps: &mut Gaps<'_>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<BTreeMap<usize, ReviewReason>> {
    let mut order: Vec<_> = resolved
        .iter()
        .enumerate()
        .filter_map(|(i, r)| Some((i, r.spacing?)))
        .collect();
    order.sort_by_key(|(_, spacing)| spacing.next);
    let mut parked_ends: BTreeMap<i64, i64> = BTreeMap::new();
    let mut unspaced = BTreeMap::new();
    for (i, spacing) in order {
        let next = spacing.next;
        let start = resolved[i].start;
        let position = resolved[i].position;
        let moves_with_next =
            next == start && matches!(position, StartPosition::Boundary(BoundarySide::After));
        if next < start
            || moves_with_next && !matches!(resolved[i].duration, ResolvedDuration::Once)
        {
            return Err(Error::Invalid("spacing target precedes cue"));
        }
        if moves_with_next {
            let reason = if can_insert(gaps.ir.clock().at(next)?)? {
                "no usable boundary between cue and following voice"
            } else {
                UNSAFE_INSERTION
            };
            unspaced.insert(i, reason);
            continue;
        }
        if let StartPosition::Inside(offset) = position {
            let (first, _) = resolved[i].extents(gaps)?;
            let preroll = resolved[i].start_frame(gaps)?.value() - first;
            let reserved = parked_ends
                .get(&start)
                .copied()
                .unwrap_or(0)
                .checked_add(preroll)
                .ok_or(Error::Overflow)?;
            resolved[i].position = StartPosition::Inside(offset.max(reserved));
        }
        if let Some(reason) = make_room(resolved, i, spacing, gaps, &can_insert)? {
            unspaced.insert(i, reason);
            resolved[i].position = position;
            continue;
        }
        if matches!(position, StartPosition::Inside(_)) {
            let (_, end) = resolved[i].extents(gaps)?;
            let end = end - gaps.shifted(start, BoundarySide::Before)?;
            let parked = parked_ends.entry(start).or_insert(end);
            *parked = end.max(*parked);
        }
    }
    Ok(unspaced)
}

fn make_room(
    resolved: &[Resolved<'_>],
    index: usize,
    spacing: ResolvedSpacing,
    gaps: &mut Gaps<'_>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<Option<ReviewReason>> {
    let ir = gaps.ir;
    let next = spacing.next;
    let cue = &resolved[index];
    let missing = cue.missing_room(spacing, gaps)?;
    if missing == 0 {
        return Ok(None);
    }
    let at = ir.clock().at(next)?;
    if !can_insert(at)? {
        return Ok(Some(UNSAFE_INSERTION));
    }
    if !ir.is_item_boundary(next)
        || matches!(cue.duration, ResolvedDuration::Until { end, .. } if end > next)
    {
        return Ok(Some("no usable boundary between cue and following voice"));
    }
    if ir.silence_insertion_conflict(at)?.is_some() {
        return Ok(Some("boundary conflicts with existing fade or SE"));
    }
    let mut proposed = gaps.clone();
    proposed.extend(next, missing)?;
    if cue.missing_room(spacing, &proposed)? > 0 {
        return Ok(Some(
            "SE and the next voice move together, so insertion cannot provide the required gap",
        ));
    }
    if crosses_continuous(resolved, gaps, next)? {
        return Ok(Some("boundary lies inside or would extend a continuous SE"));
    }
    *gaps = proposed;
    Ok(None)
}

fn reserve_tail(
    resolved: &[Resolved<'_>],
    timing: &BTreeMap<String, CueTiming>,
    gaps: &mut Gaps<'_>,
) -> Result<()> {
    let program_end = gaps.program_end()?;
    let mut end = program_end;
    for r in resolved {
        let tail = timing
            .get(&r.cue.id)
            .map_or(0, |timing| timing.tail_after_se);
        for range in r.ranges(gaps, tail > 0)? {
            let layer_end = range?
                .end()
                .value()
                .checked_add(tail)
                .ok_or(Error::Overflow)?;
            end = end.max(layer_end);
        }
    }
    if end > program_end {
        gaps.extend(gaps.ir.length(), end - program_end)?;
    }
    Ok(())
}
