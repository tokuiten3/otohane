use super::{Effect, Timeline, SCHEMA};
use crate::{invalid, timeline::within};
use otohane_plan::{
    se::{GainDb, Pan, Playback},
    snapshot::ContentHash,
};
use std::io;

impl Timeline {
    pub fn decode(bytes: &[u8]) -> io::Result<Self> {
        let result: Self = serde_json::from_slice(bytes).map_err(invalid)?;
        if result.schema != SCHEMA
            || result.lanes.is_empty()
            || result.program_clock == 0
            || result.program_frames <= 0
        {
            return Err(invalid("invalid timeline header"));
        }
        if result
            .blocks
            .values()
            .any(|&s| !within(s, result.program_frames))
            || result
                .se_anchors
                .values()
                .any(|&p| p < 0 || p > result.program_frames)
        {
            return Err(invalid("invalid program boundary"));
        }
        let mut spacing_end = 0;
        for id in &result.spacing_blocks {
            let [start, end] = *result
                .blocks
                .get(id)
                .ok_or_else(|| invalid("missing spacing block"))?;
            if start < spacing_end {
                return Err(invalid("spacing blocks are out of program order"));
            }
            spacing_end = end;
        }
        for &pan in result.pans.values() {
            Pan::new(pan).map_err(invalid)?;
        }
        for effect in &result.se {
            effect.validate(result.program_frames)?;
        }
        for lane in result.lanes.values() {
            ContentHash::parse_hex(&lane.sha256).map_err(invalid)?;
            ContentHash::parse_hex(&lane.snapshot_sha256).map_err(invalid)?;
            if !lane.analysis_id.is_empty() {
                ContentHash::parse_hex(&lane.analysis_id).map_err(invalid)?;
            }
            if lane.frames <= 0 || lane.sample_rate != result.program_clock {
                return Err(invalid("invalid lane clock"));
            }
            if lane.quiet.iter().any(|&q| !within(q, lane.frames)) {
                return Err(invalid("invalid lane quiet evidence"));
            }
            lane.validate_fades()?;
            let mut end = 0;
            for c in &lane.clips {
                if !within(c.source, lane.frames)
                    || c.program[0] < end
                    || c.program[1] > result.program_frames
                    || c.program[0] >= c.program[1]
                    || c.fade_in < 0
                    || c.fade_out < 0
                    || c.fade_in
                        .checked_add(c.fade_out)
                        .is_none_or(|n| n > c.source[1] - c.source[0])
                    || c.protected_ranges()
                        .any(|r| r[0] < c.source[0] || r[1] > c.source[1] || r[0] >= r[1])
                    || c.source[1] - c.source[0] != c.program[1] - c.program[0]
                {
                    return Err(invalid("invalid voice clip"));
                }
                for id in [&c.block_id, &c.utterance_id] {
                    if !result
                        .blocks
                        .get(id)
                        .is_some_and(|b| b[0] <= c.program[0] && b[1] >= c.program[1])
                    {
                        return Err(invalid("clip outside script block"));
                    }
                }
                end = c.program[1];
            }
        }
        Ok(result)
    }
}

impl Effect {
    fn validate(&self, program_frames: i64) -> io::Result<()> {
        let [start, end] = self.program;
        if self.source[0] < 0
            || self.source[0] >= self.source[1]
            || !within(self.program, program_frames)
        {
            return Err(invalid("invalid SE interval"));
        }
        let fade_limit = if self.fade_in_frames > 0 && self.fade_out_frames > 0 {
            (end - start) / 2
        } else {
            end - start
        };
        if !(0..=fade_limit).contains(&self.fade_in_frames)
            || !(0..=fade_limit).contains(&self.fade_out_frames)
            || (self.playback == Some(Playback::Once)
                && (self.fade_in_frames != 0 || self.fade_out_frames != 0))
        {
            return Err(invalid("invalid SE fade"));
        }
        GainDb::new(self.gain_db).map_err(invalid)?;
        Pan::new(self.pan).map_err(invalid)?;
        Ok(())
    }
}
