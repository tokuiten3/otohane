use super::{
    overlap::{PlacedLayer, StreamStop},
    Anchor, BoundarySide, Resolved, ResolvedDuration, ResolvedSpacing, StartPosition,
};
use crate::{
    interval::ProgramRange,
    time::ProgramFrame,
    timeline::{GapPurpose, SilenceInsertion, SilentGap, TimelineIr},
    Error, Result,
};
use std::collections::BTreeMap;

#[derive(Clone)]
pub(super) struct Gaps<'a> {
    pub(super) ir: &'a TimelineIr,
    lengths: BTreeMap<i64, i64>,
}

impl<'a> Gaps<'a> {
    pub(super) fn new(ir: &'a TimelineIr) -> Self {
        Self {
            ir,
            lengths: BTreeMap::new(),
        }
    }

    pub(super) fn shifted(&self, frame: i64, side: BoundarySide) -> Result<i64> {
        self.lengths
            .iter()
            .filter(|&(&at, _)| at < frame || matches!(side, BoundarySide::After) && at == frame)
            .try_fold(frame, |n, (_, &gap)| {
                n.checked_add(gap).ok_or(Error::Overflow)
            })
    }

    pub(super) fn program_end(&self) -> Result<i64> {
        self.shifted(self.ir.length(), BoundarySide::After)
    }

    pub(super) fn length_at(&self, at: i64) -> i64 {
        self.lengths.get(&at).copied().unwrap_or(0)
    }

    pub(super) fn extend(&mut self, at: i64, amount: i64) -> Result<()> {
        let length = self
            .length_at(at)
            .checked_add(amount)
            .ok_or(Error::Overflow)?;
        self.lengths.insert(at, length);
        Ok(())
    }

    pub(super) fn insertions(&self) -> Result<Vec<SilenceInsertion>> {
        self.lengths
            .iter()
            .map(|(&at, &length)| {
                Ok(SilenceInsertion {
                    at: self.ir.clock().at(at)?,
                    gap: SilentGap::new(length, GapPurpose::SeSpacing, format!("se-spacing:{at}"))?,
                })
            })
            .collect()
    }
}

impl<'a> Resolved<'a> {
    pub(super) fn start_frame(&self, gaps: &Gaps<'_>) -> Result<ProgramFrame> {
        let start = match self.position {
            StartPosition::Inside(offset) => gaps
                .shifted(self.start, BoundarySide::Before)?
                .checked_add(offset)
                .ok_or(Error::Overflow)?,
            StartPosition::Boundary(side) => gaps.shifted(self.start, side)?,
        };
        gaps.ir.clock().at(start)
    }

    fn end_frame(&self, gaps: &Gaps<'_>, reserve_tail: bool) -> Result<Option<i64>> {
        let ResolvedDuration::Until {
            end,
            stop,
            post_roll,
        } = self.duration
        else {
            return Ok(None);
        };
        let anchor = gaps.shifted(end, stop.into())?;
        if reserve_tail || matches!(stop, Anchor::Program(_)) {
            return Ok(Some(anchor.checked_add(post_roll).ok_or(Error::Overflow)?));
        }
        Ok(Some(anchor + post_roll.min(gaps.program_end()? - anchor)))
    }

    pub(super) fn ranges(
        &self,
        gaps: &Gaps<'_>,
        reserve_tail: bool,
    ) -> Result<impl Iterator<Item = Result<ProgramRange>> + '_> {
        let start = self.start_frame(gaps)?;
        let end = self.end_frame(gaps, reserve_tail)?;
        Ok(self.layers.iter().map(move |layer| layer.range(start, end)))
    }

    pub(super) fn extents(&self, gaps: &Gaps<'_>) -> Result<(i64, i64)> {
        self.ranges(gaps, false)?
            .try_fold((i64::MAX, 0), |(first, last), range| {
                let range = range?;
                Ok((
                    first.min(range.start().value()),
                    last.max(range.end().value()),
                ))
            })
    }

    pub(super) fn missing_room(&self, spacing: ResolvedSpacing, gaps: &Gaps<'_>) -> Result<i64> {
        let next = gaps.shifted(spacing.next, BoundarySide::After)?;
        let (_, last) = self.extents(gaps)?;
        let required = last
            .checked_add(spacing.minimum_gap)
            .ok_or(Error::Overflow)?;
        Ok((required - next).max(0))
    }

    pub(super) fn place(&self, gaps: &Gaps<'_>) -> Result<Vec<PlacedLayer<'a>>> {
        let start = self.start_frame(gaps)?;
        let end = self.end_frame(gaps, false)?;
        let stop = match self.duration {
            ResolvedDuration::Once => None,
            ResolvedDuration::Until {
                end,
                stop,
                post_roll,
            } => Some(StreamStop {
                anchor: gaps.shifted(end, stop.into())?,
                post_roll,
            }),
        };
        self.layers
            .iter()
            .map(|layer| {
                Ok(PlacedLayer {
                    cue: self.cue,
                    layer: layer.input,
                    placement: layer.place(start, end)?,
                    stop,
                })
            })
            .collect()
    }
}

pub(super) fn crosses_continuous(
    resolved: &[Resolved<'_>],
    gaps: &Gaps<'_>,
    at: i64,
) -> Result<bool> {
    let insertion = gaps
        .ir
        .clock()
        .at(gaps.shifted(at, BoundarySide::Before)?)?;
    for r in resolved {
        let ResolvedDuration::Until { end, stop, .. } = r.duration else {
            continue;
        };
        let moves_start = at < r.start || at == r.start && r.cue.anchor.after_gap();
        let moves_stop = at < end || at == end && stop.after_gap();
        if moves_stop && !moves_start {
            return Ok(true);
        }
        for range in r.ranges(gaps, false)? {
            let range = range?;
            if range.start() != insertion && range.contains_point(insertion)? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}
