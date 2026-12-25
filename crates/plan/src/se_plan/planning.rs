use super::{
    placement::ResolvedLayer,
    resources::{conflicting_resources, kind},
    timing::{
        apply_voice_lead, crosses_continuous, extents, required_spacing_end, shifted,
        start_position, LeadAction,
    },
    BoundarySide, Cue, CueTiming, Duration, ExistingPlacement, Overlap, OverlapBasis, Placed,
    Resolved, ResolvedDuration, ResolvedSpacing, SePlan, SpacingReview, StartPosition,
    UNSAFE_INSERTION,
};
use crate::{
    decisions::Id,
    gain_plan::GainPlan,
    se::{Playback, SePlacementId},
    time::ProgramFrame,
    timeline::{GapPurpose, SilenceInsertion, SilentGap, TimelineIr},
    Error, Result,
};
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn plan_spacing(
    ir: &TimelineIr,
    track_id: &Id,
    cues: &[Cue],
    existing_metadata: &BTreeMap<SePlacementId, ExistingPlacement>,
    gain_plan: Option<&GainPlan>,
    timing: &BTreeMap<String, CueTiming>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<SePlan> {
    if existing_metadata.iter().any(|(id, meta)| {
        meta.cue_id.trim().is_empty() || !ir.se().iter().any(|placement| placement.id() == id)
    }) {
        return Err(Error::Invalid(
            "SE metadata must identify an existing placement and cue",
        ));
    }
    let clock = ir.clock();
    let mut ids = BTreeSet::new();
    let mut resolved = Vec::new();
    for cue in cues {
        if &cue.track_id != track_id {
            return Err(Error::Invalid("SE cue belongs to another track"));
        }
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
                if spacing.insertion_at.is_some_and(|at| at.clock() != clock) {
                    return Err(Error::ClockMismatch);
                }
                if spacing.minimum_gap < 0 {
                    return Err(Error::OutOfBounds);
                }
                Ok(ResolvedSpacing {
                    next: spacing.next_voice.resolve(ir)?.value(),
                    insertion_at: spacing.insertion_at,
                    minimum_gap: spacing.minimum_gap,
                })
            })
            .transpose()?;
        let position = if matches!(duration, ResolvedDuration::Once)
            && spacing.is_some_and(|s| {
                s.next == start && s.insertion_at.is_some_and(|at| at.value() == start)
            })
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
            .map(|layer| ResolvedLayer::new(layer, cue, duration, clock.rate(), gain_plan))
            .collect::<Result<_>>()?;
        resolved.push(Resolved {
            cue,
            layers,
            start,
            duration,
            spacing,
            position,
            program_end: ir.length(),
        });
    }
    if timing.keys().any(|id| !ids.contains(id)) {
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
            if frame.clock() != clock {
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
    let mut order: Vec<_> = (0..resolved.len()).collect();
    order.sort_by_key(|&i| resolved[i].spacing.map_or(i64::MAX, |s| s.next));
    let mut gaps: BTreeMap<i64, i64> = BTreeMap::new();
    let mut pinned_ends: BTreeMap<i64, i64> = BTreeMap::new();
    let mut spacing_reasons = BTreeMap::new();
    let mut lead_order: Vec<_> = (0..resolved.len()).collect();
    lead_order.sort_by_key(|&i| resolved[i].start);
    let mut reviews = Vec::new();
    let mut lead_reviewed: BTreeSet<usize> = BTreeSet::new();
    for i in lead_order {
        let cue_id = resolved[i].cue.id.clone();
        if let Some(timing) = timing.get(&cue_id) {
            match apply_voice_lead(ir, &resolved, i, timing, &gaps, &can_insert)? {
                LeadAction::None => {}
                LeadAction::Review(reason) => {
                    lead_reviewed.insert(i);
                    reviews.push(SpacingReview { cue_id, reason });
                }
                LeadAction::Insert { at, amount, pin } => {
                    if amount > 0 {
                        extend_gap(&mut gaps, at, amount)?;
                    }
                    if let Some(pin) = pin {
                        resolved[i].position = StartPosition::Inside(pin);
                    }
                }
            }
        }
    }
    for i in order {
        let Some(spacing) = resolved[i].spacing else {
            continue;
        };
        let next = spacing.next;
        let start = resolved[i].start;
        let prior_position = resolved[i].position;
        let inside = matches!(prior_position, StartPosition::Inside(_));
        if next < start || (next == start && resolved[i].cue.anchor.after_gap() && !inside) {
            if next == start && matches!(resolved[i].duration, ResolvedDuration::Once) {
                if !lead_reviewed.contains(&i) {
                    let reason = if can_insert(clock.at(next)?)? {
                        "no usable boundary between cue and following voice"
                    } else {
                        UNSAFE_INSERTION
                    };
                    spacing_reasons.insert(i, reason);
                }
                continue;
            }
            return Err(Error::Invalid("spacing target precedes cue"));
        }
        if let StartPosition::Inside(prior_pin) = prior_position {
            let (first, _) = extents(&resolved[i], &gaps, clock)?;
            let preroll = start_position(&resolved[i], &gaps)?
                .checked_sub(first)
                .ok_or(Error::Overflow)?;
            let reserved = pinned_ends
                .get(&start)
                .copied()
                .unwrap_or(0)
                .checked_add(preroll)
                .ok_or(Error::Overflow)?;
            resolved[i].position = StartPosition::Inside(prior_pin.max(reserved).max(0));
        }
        let target = shifted(next, &gaps, BoundarySide::After)?;
        let needed = required_spacing_end(&resolved[i], spacing, &gaps, clock)?;
        if needed > target {
            let mut try_insert = || -> Result<Option<&'static str>> {
                let r = &resolved[i];
                let Some(at) = spacing.insertion_at else {
                    return Ok(Some("no insertion boundary specified"));
                };
                let frame = at.value();
                if !can_insert(at)? {
                    return Ok(Some(UNSAFE_INSERTION));
                }
                if !ir.is_item_boundary(frame)
                    || frame < start
                    || (frame == start && r.cue.anchor.after_gap() && !inside)
                    || frame > next
                    || matches!(r.duration, ResolvedDuration::Until { end, .. } if end > frame)
                {
                    return Ok(Some("no usable boundary between cue and following voice"));
                }
                if ir.silence_insertion_conflict(at)?.is_some() {
                    return Ok(Some("boundary conflicts with existing fade or SE"));
                }
                let mut proposed = gaps.clone();
                extend_gap(&mut proposed, frame, needed - target)?;
                if shifted(next, &proposed, BoundarySide::After)?
                    < required_spacing_end(r, spacing, &proposed, clock)?
                {
                    return Ok(Some("SE and the next voice move together, so insertion cannot provide the required gap"));
                }
                if crosses_continuous(&resolved, &gaps, at)? {
                    return Ok(Some("boundary lies inside or would extend a continuous SE"));
                }
                gaps = proposed;
                Ok(None)
            };
            if let Some(reason) = try_insert()? {
                if !lead_reviewed.contains(&i) {
                    spacing_reasons.insert(i, reason);
                }
                resolved[i].position = prior_position;
                continue;
            }
        }
        if inside {
            let (_, end) = extents(&resolved[i], &gaps, clock)?;
            let base = shifted(start, &gaps, BoundarySide::Before)?;
            let offset = end.checked_sub(base).ok_or(Error::Overflow)?;
            pinned_ends
                .entry(start)
                .and_modify(|reserved| *reserved = (*reserved).max(offset))
                .or_insert(offset);
        }
    }
    let existing_end = shifted(ir.length(), &gaps, BoundarySide::After)?;
    let mut end = existing_end;
    for r in &resolved {
        let tail = timing
            .get(&r.cue.id)
            .map_or(0, |timing| timing.tail_after_se);
        for range in r.ranges(&gaps, clock, tail > 0)? {
            let layer_end = range?
                .end()
                .value()
                .checked_add(tail)
                .ok_or(Error::Overflow)?;
            end = end.max(layer_end);
        }
    }
    if end > existing_end {
        extend_gap(&mut gaps, ir.length(), end - existing_end)?;
    }
    let mut insertions = Vec::new();
    for (&at, &length) in &gaps {
        insertions.push(SilenceInsertion {
            at: clock.at(at)?,
            gap: SilentGap::new(length, GapPurpose::SeSpacing, format!("se-spacing:{at}"))?,
        });
    }
    let expanded = ir.with_inserted_silence(insertions)?;
    let mut placements = Vec::new();
    for (i, r) in resolved.iter().enumerate() {
        let mut last_end = 0;
        for placement in r.placements(&gaps, clock)? {
            let p = placement?;
            last_end = last_end.max(p.program().end().value());
            placements.push(p);
        }
        if let Some(spacing) = r.spacing {
            let target = shifted(spacing.next, &gaps, BoundarySide::After)?;
            let required = last_end
                .checked_add(spacing.minimum_gap)
                .ok_or(Error::Overflow)?;
            if target < required && !lead_reviewed.contains(&i) {
                let reason = spacing_reasons
                    .get(&i)
                    .copied()
                    .unwrap_or("final spacing remains below the required gap");
                reviews.push(SpacingReview {
                    cue_id: r.cue.id.clone(),
                    reason,
                });
            }
        }
    }
    let mut metadata = Vec::new();
    for p in expanded.se() {
        let existing = existing_metadata.get(p.id());
        metadata.push(Placed {
            placement: p,
            cue_id: existing.map_or(p.id().as_str(), |m| &m.cue_id),
            content_hash: existing.and_then(|m| m.content_hash),
            vocabulary: existing.map_or(&[], |m| m.vocabulary.as_slice()),
            spans_performed_sound: existing.is_some_and(|m| m.spans_performed_sound),
            existing: true,
        });
    }
    for ((cue, layer), p) in cues
        .iter()
        .flat_map(|cue| cue.layers.iter().map(move |layer| (cue, layer)))
        .zip(&placements)
    {
        metadata.push(Placed {
            placement: p,
            cue_id: &cue.id,
            content_hash: layer.content_hash,
            vocabulary: &layer.vocabulary,
            spans_performed_sound: cue.spans_performed_sound,
            existing: false,
        });
    }
    let mut overlaps = BTreeMap::new();
    for single in metadata
        .iter()
        .filter(|p| p.placement.playback() == Playback::Once && !p.spans_performed_sound)
    {
        for continuous in metadata
            .iter()
            .filter(|p| p.placement.playback() == Playback::Repeat)
        {
            if !single
                .placement
                .program()
                .intersects(continuous.placement.program())?
            {
                continue;
            }
            let basis = if single.placement.asset().media().id()
                == continuous.placement.asset().media().id()
                || single.content_hash.is_some() && single.content_hash == continuous.content_hash
            {
                Some(OverlapBasis::SameAsset)
            } else if continuous.lacks_existing_evidence() && single.has_new_evidence()?
                || single.lacks_existing_evidence() && continuous.has_new_evidence()?
            {
                Some(OverlapBasis::Undetermined {
                    reason: "existing placement lacks content hash and vocabulary for material comparison",
                })
            } else if let (Some((thing, single_actions)), Some((other, continuous_actions))) =
                (kind(single, true)?, kind(continuous, true)?)
            {
                (thing == other).then_some(OverlapBasis::SameThing {
                    thing,
                    single_actions,
                    continuous_actions,
                })
            } else {
                None
            };
            if let Some(basis) = basis {
                overlaps
                    .entry((single.cue_id.to_owned(), continuous.cue_id.to_owned()))
                    .and_modify(|old| {
                        if basis < *old {
                            *old = basis.clone();
                        }
                    })
                    .or_insert(basis);
            }
        }
    }
    for (i, left) in resolved.iter().enumerate() {
        let ResolvedDuration::Until { end, stop, .. } = left.duration else {
            continue;
        };
        let start = start_position(left, &gaps)?;
        let end = shifted(end, &gaps, stop.into())?;
        for right in &resolved[i + 1..] {
            let ResolvedDuration::Until {
                end: other_end,
                stop: other_stop,
                ..
            } = right.duration
            else {
                continue;
            };
            if start >= shifted(other_end, &gaps, other_stop.into())?
                || start_position(right, &gaps)? >= end
            {
                continue;
            }
            let resources = conflicting_resources(left.cue, right.cue)?;
            if !resources.is_empty() {
                overlaps.insert(
                    (left.cue.id.clone(), right.cue.id.clone()),
                    OverlapBasis::StreamConflict { resources },
                );
            }
        }
    }
    let ir = expanded.with_added_se(placements)?;
    Ok(SePlan {
        ir,
        overlaps: overlaps
            .into_iter()
            .map(|((single_cue, continuous_cue), basis)| Overlap {
                single_cue,
                continuous_cue,
                basis,
            })
            .collect(),
        reviews,
    })
}

fn extend_gap(gaps: &mut BTreeMap<i64, i64>, at: i64, amount: i64) -> Result<()> {
    let length = gaps.entry(at).or_default();
    *length = length.checked_add(amount).ok_or(Error::Overflow)?;
    Ok(())
}
