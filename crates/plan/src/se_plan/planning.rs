use super::{
    placement::ResolvedLayer,
    resources::{conflicting_physical_resources, conflicting_resources},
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
    se::{Playback, SePlacement, SePlacementId},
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
            allow_nonverbal_overlap: existing.is_some_and(|m| m.allow_nonverbal_overlap),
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
            allow_nonverbal_overlap: cue.allow_nonverbal_overlap,
            existing: false,
        });
    }
    let cue_map: BTreeMap<&str, &Cue> = cues.iter().map(|cue| (cue.id.as_str(), cue)).collect();
    let mut overlaps = BTreeMap::new();
    for single in metadata
        .iter()
        .filter(|p| p.placement.playback() == Playback::Once && !p.allow_nonverbal_overlap)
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
            let physical_conflicts =
                match (cue_map.get(single.cue_id), cue_map.get(continuous.cue_id)) {
                    (Some(s_cue), Some(c_cue)) => {
                        conflicting_physical_resources(&s_cue.physical, &c_cue.physical)
                    }
                    _ => Vec::new(),
                };
            let basis = if single.placement.asset().media().id()
                == continuous.placement.asset().media().id()
                || single.content_hash.is_some() && single.content_hash == continuous.content_hash
            {
                Some(OverlapBasis::SameAsset)
            } else if !physical_conflicts.is_empty() {
                Some(OverlapBasis::StreamConflict {
                    resources: physical_conflicts,
                })
            } else if continuous.lacks_existing_evidence() && single.has_new_evidence()
                || single.lacks_existing_evidence() && continuous.has_new_evidence()
            {
                Some(OverlapBasis::Undetermined {
                    reason: "existing placement lacks content hash for material comparison",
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
    let mut repeat_placements: Vec<(&Cue, &SePlacement, i64, i64)> = Vec::new();
    let mut placement_iter = placements.iter();
    for r in &resolved {
        let stop_info = match r.duration {
            ResolvedDuration::Until {
                end,
                stop,
                post_roll,
            } => Some((shifted(end, &gaps, stop.into())?, post_roll)),
            ResolvedDuration::Once => None,
        };
        for _ in &r.cue.layers {
            if let Some(p) = placement_iter.next() {
                if let Some((stop_anchor, post_roll)) = stop_info {
                    if p.playback() == Playback::Repeat {
                        repeat_placements.push((r.cue, p, stop_anchor, post_roll));
                    }
                }
            }
        }
    }
    for (i, &(left_cue, left_p, left_stop, left_post_roll)) in repeat_placements.iter().enumerate()
    {
        for &(right_cue, right_p, right_stop, right_post_roll) in &repeat_placements[i + 1..] {
            if left_cue.id == right_cue.id {
                continue;
            }
            if !left_p.program().intersects(right_p.program())? {
                continue;
            }
            if is_switch_crossfade(
                (left_cue, left_p, left_stop, left_post_roll),
                (right_cue, right_p, right_stop, right_post_roll),
            ) {
                continue;
            }
            let resources = conflicting_resources(left_cue, right_cue);
            if !resources.is_empty() {
                overlaps.insert(
                    (left_cue.id.clone(), right_cue.id.clone()),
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

fn is_switch_crossfade(
    left: (&Cue, &SePlacement, i64, i64),
    right: (&Cue, &SePlacement, i64, i64),
) -> bool {
    let check = |out: (&Cue, &SePlacement, i64, i64), inc: (&Cue, &SePlacement, i64, i64)| {
        let (out_cue, out_p, out_stop, out_post_roll) = out;
        let (in_cue, in_p, _, _) = inc;
        let out_start = out_p.program().start().value();
        let out_end = out_p.program().end().value();
        let in_start = in_p.program().start().value();
        let in_end = in_p.program().end().value();
        if !(out_start < in_start && out_end < in_end) {
            return false;
        }
        let overlap = out_end - in_start;
        if overlap <= 0 {
            return false;
        }
        let explicit_switch = out_cue.continuous_fades[1] == Some(overlap)
            && in_cue.continuous_fades[0] == Some(overlap)
            && out_p.fade_out_frames() == overlap
            && in_p.fade_in_frames() == overlap;
        let boundary_switch = out_stop == in_start
            && out_post_roll == overlap
            && overlap <= out_p.fade_out_frames()
            && overlap <= in_p.fade_in_frames();
        explicit_switch || boundary_switch
    };
    check(left, right) || check(right, left)
}

fn extend_gap(gaps: &mut BTreeMap<i64, i64>, at: i64, amount: i64) -> Result<()> {
    let length = gaps.entry(at).or_default();
    *length = length.checked_add(amount).ok_or(Error::Overflow)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
        interval::{AssetRange, DisjointSpans, SourceRange},
        se::{GainDb, Pan, SeAsset},
        se_plan::{Anchor, Layer},
        time::{Asset, Clock, Program, SampleRate, Source},
        timeline::{ClipRequest, ItemRequest},
    };
    use std::sync::Arc;

    struct Fixture {
        ir: TimelineIr,
        source: Clock<Source>,
        track_id: Id,
        asset_a: SeAsset,
        asset_b: SeAsset,
    }

    impl Fixture {
        fn new() -> Result<Self> {
            let rate = SampleRate::new(100)?;
            let source = Clock::<Source>::new(1, rate)?;
            let program = Clock::<Program>::new(2, rate)?;
            let voice_media = MediaAsset::new(MediaId::new("voice")?, rate, 200, Channels::Mono)?;
            let bundle = ChannelBundle::new(source, voice_media, None, None)?;
            let empty = DisjointSpans::empty(source);
            let material = Arc::new(SourceMaterial::new_with_borrowable_deletions(
                bundle,
                empty.clone(),
                empty.clone(),
                empty,
            )?);
            let clip = ClipRequest::new(
                "v1",
                material,
                SourceRange::from_values(source, 0, 200)?,
                GainDb::unity(),
            )?;
            let ir = TimelineIr::new(program, vec![ItemRequest::Voice(clip)], vec![], vec![])?;
            let clock_a = Clock::<Asset>::new(3, rate)?;
            let clock_b = Clock::<Asset>::new(4, rate)?;
            let asset_a = SeAsset::new(
                clock_a,
                MediaAsset::new(MediaId::new("se_a")?, rate, 40, Channels::Mono)?,
            )?;
            let asset_b = SeAsset::new(
                clock_b,
                MediaAsset::new(MediaId::new("se_b")?, rate, 40, Channels::Mono)?,
            )?;
            Ok(Self {
                ir,
                source,
                track_id: Id::parse("Tr1".into())
                    .map_err(|_| Error::Invalid("invalid track id"))?,
                asset_a,
                asset_b,
            })
        }

        fn cue(
            &self,
            id: &str,
            asset: &SeAsset,
            start: i64,
            duration: Duration,
            physical: &[(&str, &str)],
            allow_overlap: bool,
        ) -> Result<Cue> {
            Ok(Cue {
                physical: physical
                    .iter()
                    .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                    .collect(),
                id: id.into(),
                track_id: self.track_id.clone(),
                anchor: Anchor::Point(self.source.at(start)?),
                duration,
                layers: vec![Layer {
                    id: SePlacementId::new(format!("{id}:0"))?,
                    asset: asset.clone(),
                    source: AssetRange::from_values(asset.clock(), 0, 20)?,
                    semantic_offset: 0,
                    layer_offset: 0,
                    gain: GainDb::unity(),
                    pan: Pan::center(),
                    content_hash: None,
                }],
                word_gain: GainDb::unity(),
                spacing: None,
                allow_nonverbal_overlap: allow_overlap,
                continuous_fades: [None; 2],
            })
        }
    }

    #[test]
    fn one_shot_and_continuous_conflict_on_same_object_without_vocabulary() {
        let f = Fixture::new().expect("fixture");
        let continuous = f
            .cue(
                "cont",
                &f.asset_a,
                20,
                Duration::Until {
                    stop: Anchor::End(f.source.at(120).expect("120")),
                    post_roll: 0,
                },
                &[("object", "door")],
                false,
            )
            .expect("cont cue");
        let single_same = f
            .cue(
                "once",
                &f.asset_b,
                50,
                Duration::Once,
                &[("object", "door")],
                false,
            )
            .expect("single cue");
        let planned = plan_spacing(
            &f.ir,
            &f.track_id,
            &[single_same, continuous.clone()],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan same object");
        assert_eq!(planned.overlaps.len(), 1);
        assert_eq!(planned.overlaps[0].single_cue, "once");
        assert_eq!(planned.overlaps[0].continuous_cue, "cont");
        assert_eq!(
            planned.overlaps[0].basis,
            OverlapBasis::StreamConflict {
                resources: vec!["object=door".into()],
            }
        );

        let single_different = f
            .cue(
                "once",
                &f.asset_b,
                50,
                Duration::Once,
                &[("object", "window")],
                false,
            )
            .expect("different cue");
        let no_conflict = plan_spacing(
            &f.ir,
            &f.track_id,
            &[single_different, continuous.clone()],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan diff object");
        assert!(no_conflict.overlaps.is_empty());

        let single_after = f
            .cue(
                "once",
                &f.asset_b,
                130,
                Duration::Once,
                &[("object", "door")],
                false,
            )
            .expect("after cue");
        let non_overlapping = plan_spacing(
            &f.ir,
            &f.track_id,
            &[single_after, continuous.clone()],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan non-overlapping");
        assert!(non_overlapping.overlaps.is_empty());

        let single_allowed = f
            .cue(
                "once",
                &f.asset_b,
                50,
                Duration::Once,
                &[("object", "door")],
                true,
            )
            .expect("allowed cue");
        let allowed = plan_spacing(
            &f.ir,
            &f.track_id,
            &[single_allowed, continuous],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan allowed");
        assert!(allowed.overlaps.is_empty());
    }

    #[test]
    fn one_shot_and_continuous_conflict_on_target_and_site() {
        let f = Fixture::new().expect("fixture");
        let continuous = f
            .cue(
                "cont",
                &f.asset_a,
                20,
                Duration::Until {
                    stop: Anchor::End(f.source.at(120).expect("120")),
                    post_roll: 0,
                },
                &[("target", "cup"), ("site", "rim")],
                false,
            )
            .expect("cont cue");
        let same_site = f
            .cue(
                "once",
                &f.asset_b,
                50,
                Duration::Once,
                &[("target", "cup"), ("site", "rim")],
                false,
            )
            .expect("same site cue");
        let planned = plan_spacing(
            &f.ir,
            &f.track_id,
            &[same_site, continuous.clone()],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan same site");
        assert_eq!(
            planned.overlaps[0].basis,
            OverlapBasis::StreamConflict {
                resources: vec!["site=rim".into(), "target=cup".into()],
            }
        );

        let diff_site = f
            .cue(
                "once",
                &f.asset_b,
                50,
                Duration::Once,
                &[("target", "cup"), ("site", "handle")],
                false,
            )
            .expect("diff site cue");
        let clean = plan_spacing(
            &f.ir,
            &f.track_id,
            &[diff_site, continuous],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan diff site");
        assert!(clean.overlaps.is_empty());
    }

    #[test]
    fn continuous_conflict_checks_post_roll_and_head_offset_but_excludes_switch_crossfade() {
        let f = Fixture::new().expect("fixture");

        // Post-roll extends past second start (not at switch boundary): must conflict.
        let first_post = f
            .cue(
                "first",
                &f.asset_a,
                20,
                Duration::Until {
                    stop: Anchor::End(f.source.at(80).expect("80")),
                    post_roll: 25,
                },
                &[("object", "rain")],
                false,
            )
            .expect("first");
        let second_after = f
            .cue(
                "second",
                &f.asset_b,
                95,
                Duration::Until {
                    stop: Anchor::End(f.source.at(160).expect("160")),
                    post_roll: 0,
                },
                &[("object", "rain")],
                false,
            )
            .expect("second");
        let post_conflict = plan_spacing(
            &f.ir,
            &f.track_id,
            &[first_post, second_after],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan post_roll");
        assert_eq!(post_conflict.overlaps.len(), 1);
        assert_eq!(
            post_conflict.overlaps[0].basis,
            OverlapBasis::StreamConflict {
                resources: vec!["object=rain".into()],
            }
        );

        // Head offset pulls second placement start before first stop: must conflict.
        let first_head = f
            .cue(
                "first",
                &f.asset_a,
                20,
                Duration::Until {
                    stop: Anchor::End(f.source.at(80).expect("80")),
                    post_roll: 0,
                },
                &[("object", "rain")],
                false,
            )
            .expect("first");
        let mut second_head = f
            .cue(
                "second",
                &f.asset_b,
                85,
                Duration::Until {
                    stop: Anchor::End(f.source.at(160).expect("160")),
                    post_roll: 0,
                },
                &[("object", "rain")],
                false,
            )
            .expect("second");
        second_head.layers[0].semantic_offset = 10;
        let head_conflict = plan_spacing(
            &f.ir,
            &f.track_id,
            &[first_head, second_head],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan head_offset");
        assert_eq!(head_conflict.overlaps.len(), 1);
        assert_eq!(
            head_conflict.overlaps[0].basis,
            OverlapBasis::StreamConflict {
                resources: vec!["object=rain".into()],
            }
        );

        // Intentional switch_to crossfade (explicit matching fades == overlap): excluded.
        let mut sw_out = f
            .cue(
                "out",
                &f.asset_a,
                20,
                Duration::Until {
                    stop: Anchor::End(f.source.at(80).expect("80")),
                    post_roll: 8,
                },
                &[("object", "rain")],
                false,
            )
            .expect("sw_out");
        sw_out.continuous_fades = [None, Some(6)];
        let mut sw_in = f
            .cue(
                "in",
                &f.asset_b,
                82,
                Duration::Until {
                    stop: Anchor::End(f.source.at(160).expect("160")),
                    post_roll: 0,
                },
                &[("object", "rain")],
                false,
            )
            .expect("sw_in");
        sw_in.continuous_fades = [Some(6), None];
        let switch_ok = plan_spacing(
            &f.ir,
            &f.track_id,
            &[sw_out, sw_in],
            &BTreeMap::new(),
            None,
            &BTreeMap::new(),
            |_| Ok(true),
        )
        .expect("plan switch");
        assert!(switch_ok.overlaps.is_empty());
    }
}
