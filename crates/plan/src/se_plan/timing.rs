use super::{
    Anchor, BoundarySide, CueTiming, Resolved, ResolvedDuration, ResolvedSpacing, StartPosition,
    UNSAFE_INSERTION,
};
use crate::{
    interval::ProgramRange,
    se::SePlacement,
    time::{Clock, Program, ProgramFrame},
    timeline::TimelineIr,
    Error, Result,
};
use std::collections::BTreeMap;

pub(super) fn start_position(r: &Resolved<'_>, gaps: &BTreeMap<i64, i64>) -> Result<i64> {
    match r.position {
        StartPosition::Inside(offset) => shifted(r.start, gaps, BoundarySide::Before)?
            .checked_add(offset)
            .ok_or(Error::Overflow),
        StartPosition::Boundary(side) => shifted(r.start, gaps, side),
    }
}

impl Resolved<'_> {
    pub(super) fn placements(
        &self,
        gaps: &BTreeMap<i64, i64>,
        clock: Clock<Program>,
    ) -> Result<impl Iterator<Item = Result<SePlacement>> + '_> {
        let start = clock.at(start_position(self, gaps)?)?;
        let stop = stop_position(self, gaps, false)?;
        Ok(self
            .layers
            .iter()
            .map(move |layer| layer.place(start, stop)))
    }

    pub(super) fn ranges(
        &self,
        gaps: &BTreeMap<i64, i64>,
        clock: Clock<Program>,
        reserve_tail: bool,
    ) -> Result<impl Iterator<Item = Result<ProgramRange>> + '_> {
        let start = clock.at(start_position(self, gaps)?)?;
        let stop = stop_position(self, gaps, reserve_tail)?;
        Ok(self
            .layers
            .iter()
            .map(move |layer| layer.range(start, stop)))
    }
}

pub(super) fn extents(
    r: &Resolved<'_>,
    gaps: &BTreeMap<i64, i64>,
    clock: Clock<Program>,
) -> Result<(i64, i64)> {
    r.ranges(gaps, clock, false)?
        .try_fold((i64::MAX, 0), |(first, last), range| {
            let range = range?;
            Ok((
                first.min(range.start().value()),
                last.max(range.end().value()),
            ))
        })
}

pub(super) fn required_spacing_end(
    r: &Resolved<'_>,
    spacing: ResolvedSpacing,
    gaps: &BTreeMap<i64, i64>,
    clock: Clock<Program>,
) -> Result<i64> {
    let (_, last) = extents(r, gaps, clock)?;
    last.checked_add(spacing.minimum_gap).ok_or(Error::Overflow)
}

pub(super) enum LeadAction {
    None,
    Review(&'static str),
    Insert {
        at: i64,
        amount: i64,
        pin: Option<i64>,
    },
}

pub(super) fn apply_voice_lead(
    ir: &TimelineIr,
    resolved: &[Resolved<'_>],
    index: usize,
    timing: &CueTiming,
    gaps: &BTreeMap<i64, i64>,
    can_insert: impl Fn(ProgramFrame) -> Result<bool>,
) -> Result<LeadAction> {
    let clock = ir.clock();
    let cue = &resolved[index];
    if timing
        .following_voice_start
        .is_some_and(|next| next.value() < cue.start)
    {
        return Ok(LeadAction::Review(
            "following dialogue is before the chosen SE anchor",
        ));
    }
    if timing.minimum_after_voice == 0 {
        return Ok(LeadAction::None);
    }
    let Some(previous) = timing.previous_voice_end else {
        return Ok(LeadAction::Review(
            "preceding dialogue is unavailable for minimum SE lead",
        ));
    };
    let base = shifted(cue.start, gaps, BoundarySide::Before)?;
    let (first, _) = extents(cue, gaps, clock)?;
    let previous = previous.value();
    let required = shifted(previous, gaps, BoundarySide::Before)?
        .checked_add(timing.minimum_after_voice)
        .ok_or(Error::Overflow)?;
    if first >= required {
        return Ok(LeadAction::None);
    }
    if previous > cue.start {
        return Ok(LeadAction::Review(
            "preceding dialogue ends after the chosen SE anchor",
        ));
    }
    let needed = required.checked_sub(first).ok_or(Error::Overflow)?;
    let pin_at = |at: i64| -> Result<LeadAction> {
        let existing = gaps.get(&at).copied().unwrap_or(0);
        let desired = needed
            .checked_add(
                start_position(cue, gaps)?
                    .checked_sub(base)
                    .ok_or(Error::Overflow)?,
            )
            .ok_or(Error::Overflow)?
            .max(0);
        Ok(LeadAction::Insert {
            at,
            amount: desired.saturating_sub(existing).max(0),
            pin: Some(desired),
        })
    };
    let usable =
        |at: ProgramFrame| -> Result<bool> {
            Ok(ir.silence_insertion_conflict(at)?.is_none()
                && !crosses_continuous(resolved, gaps, at)?)
        };
    let ends = ir
        .items()
        .iter()
        .rev()
        .map(|item| item.program().end().value())
        .chain([0]);
    let mut blocked = false;
    for at in ends {
        if at < previous || at > cue.start {
            continue;
        }
        let frame = clock.at(at)?;
        if !can_insert(frame)? {
            blocked = true;
            continue;
        }
        let parks = at == cue.start
            && (matches!(cue.position, StartPosition::Inside(_))
                || (!cue.cue.anchor.after_gap() && matches!(cue.duration, ResolvedDuration::Once)));
        if (at == cue.start && !parks && !cue.cue.anchor.after_gap()) || !usable(frame)? {
            continue;
        }
        if parks {
            return pin_at(at);
        }
        return Ok(LeadAction::Insert {
            at,
            amount: needed,
            pin: None,
        });
    }
    let reason = if blocked {
        UNSAFE_INSERTION
    } else {
        "no usable boundary can add silence before the chosen SE anchor; reselect the SE placement"
    };
    Ok(LeadAction::Review(reason))
}

pub(super) fn crosses_continuous(
    resolved: &[Resolved<'_>],
    gaps: &BTreeMap<i64, i64>,
    boundary: ProgramFrame,
) -> Result<bool> {
    let at = boundary.value();
    let insertion = boundary
        .clock()
        .at(shifted(at, gaps, BoundarySide::Before)?)?;
    for r in resolved {
        let ResolvedDuration::Until { end, stop, .. } = r.duration else {
            continue;
        };
        let moves_start = at < r.start || at == r.start && r.cue.anchor.after_gap();
        let moves_stop = at < end || at == end && stop.after_gap();
        if moves_stop && !moves_start {
            return Ok(true);
        }
        for range in r.ranges(gaps, insertion.clock(), false)? {
            let range = range?;
            if range.start() != insertion && range.contains_point(insertion)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn stop_position(
    r: &Resolved<'_>,
    gaps: &BTreeMap<i64, i64>,
    reserve_tail: bool,
) -> Result<Option<i64>> {
    match r.duration {
        ResolvedDuration::Until {
            end,
            stop,
            post_roll,
        } => {
            let anchor = shifted(end, gaps, stop.into())?;
            if reserve_tail || matches!(stop, Anchor::Program(_)) {
                return Ok(Some(anchor.checked_add(post_roll).ok_or(Error::Overflow)?));
            }
            let program_end = shifted(r.program_end, gaps, BoundarySide::After)?;
            Ok(Some(anchor + post_roll.min(program_end - anchor)))
        }
        ResolvedDuration::Once => Ok(None),
    }
}
pub(super) fn shifted(value: i64, gaps: &BTreeMap<i64, i64>, side: BoundarySide) -> Result<i64> {
    gaps.iter()
        .filter(|(at, _)| **at < value || matches!(side, BoundarySide::After) && **at == value)
        .try_fold(value, |n, (_, gap)| {
            n.checked_add(*gap).ok_or(Error::Overflow)
        })
}
