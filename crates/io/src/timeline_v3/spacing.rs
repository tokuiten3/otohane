use super::{add, place::StandaloneGap, shifted, LaneInput, Timeline};
use crate::{invalid, script::Script};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

impl Timeline {
    pub(super) fn open_gaps(
        &mut self,
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
        mut gaps: Vec<StandaloneGap<'_>>,
    ) -> io::Result<()> {
        for gap in &gaps {
            self.blocks.insert(gap.block.into(), [gap.at; 2]);
        }
        self.resolve_events(script, inputs)?;
        for gap in &mut gaps {
            let anchored = inputs
                .values()
                .any(|i| i.ledger.anchors().keys().any(|k| k.as_str() == gap.event));
            gap.at = if anchored {
                self.se_anchors[gap.event]
            } else {
                self.quiet_position(gap.at, gap.latest)?
            };
        }
        gaps.sort_by_key(|gap| gap.at);
        for gap in gaps.iter().rev() {
            self.open_gap(gap)?;
        }
        self.spacing_blocks = gaps.iter().map(|gap| gap.block.into()).collect();
        self.resolve_events(script, inputs)?;
        for gap in &gaps {
            self.se_anchors
                .insert(gap.event.into(), self.blocks[gap.block][0]);
        }
        Ok(())
    }

    fn quiet_position(&self, earliest: i64, latest: i64) -> io::Result<i64> {
        let mut candidates = BTreeSet::from([earliest, latest]);
        for lane in self.lanes.values() {
            for c in &lane.clips {
                candidates.extend(c.program);
                candidates.insert((c.program[0] + c.fade_in).saturating_add(1));
                candidates.extend(
                    c.protected_ranges()
                        .map(|r| r[1])
                        .chain(lane.quiet.iter().map(|q| q[0]))
                        .filter_map(|p| c.program_at(p))
                        .map(|p| p + 1),
                );
            }
            candidates.extend(
                lane.crossfades
                    .values()
                    .map(|f| f.program[1].saturating_add(1)),
            );
        }
        let safe: Vec<i64> = candidates
            .range(earliest..=latest)
            .copied()
            .filter(|&p| self.lanes.values().all(|l| l.quiet_split(p).is_ok()))
            .collect();
        let between_clips = |p: i64| {
            !self
                .lanes
                .values()
                .any(|l| l.clips.iter().any(|c| c.program[0] < p && p < c.program[1]))
        };
        safe.iter()
            .copied()
            .find(|&p| between_clips(p))
            .or_else(|| safe.first().copied())
            .ok_or_else(|| invalid("SpacingUnavailable"))
    }

    fn open_gap(&mut self, gap: &StandaloneGap<'_>) -> io::Result<()> {
        let &StandaloneGap { at, length, .. } = gap;
        if length <= 0 {
            return Err(invalid("SpacingUnavailable"));
        }
        for lane in self.lanes.values_mut() {
            lane.split_quiet(at)?;
            for program in lane
                .clips
                .iter_mut()
                .map(|c| &mut c.program)
                .chain(lane.crossfades.values_mut().map(|f| &mut f.program))
            {
                if program[0] >= at {
                    *program = shifted(*program, length)?;
                }
            }
        }
        for [start, end] in self.blocks.values_mut() {
            if *start >= at {
                *start = add(*start, length)?;
            }
            if *end > at {
                *end = add(*end, length)?;
            }
        }
        self.blocks.insert(gap.block.into(), [at, add(at, length)?]);
        self.program_frames = add(self.program_frames, length)?;
        Ok(())
    }
}
