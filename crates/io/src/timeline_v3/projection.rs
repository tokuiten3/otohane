use super::{Span, Timeline, SCHEMA};
use crate::invalid;
use otohane_plan::{
    se::{GainDb, Pan},
    snapshot::ContentHash,
};
use serde_json::Value;
use std::io;

#[derive(Debug, serde::Serialize)]
pub struct Projection<'a> {
    pub speaker: &'a str,
    pub block_id: &'a str,
    pub utterance_id: &'a str,
    pub segment: &'a str,
    pub source: Span,
    pub program: Span,
    pub crossfades: Vec<ProjectedCrossfade>,
}

#[derive(Debug, serde::Serialize)]
pub struct ProjectedCrossfade {
    pub side: FadeSide,
    pub program: Span,
    pub left_read: Span,
    pub right_read: Span,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeSide {
    Left,
    Right,
}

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
            .any(|s| s[0] < 0 || s[0] >= s[1] || s[1] > result.program_frames)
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
            let [start, end] = effect.program;
            if effect.source[0] < 0
                || effect.source[0] >= effect.source[1]
                || start < 0
                || start >= end
                || end > result.program_frames
            {
                return Err(invalid("invalid SE interval"));
            }
            if !matches!(effect.playback.as_deref(), None | Some("once" | "repeat")) {
                return Err(invalid("unknown SE playback"));
            }
            let fade_limit = if effect.fade_in_frames > 0 && effect.fade_out_frames > 0 {
                (end - start) / 2
            } else {
                end - start
            };
            if !(0..=fade_limit).contains(&effect.fade_in_frames)
                || !(0..=fade_limit).contains(&effect.fade_out_frames)
                || (effect.playback.as_deref() == Some("once")
                    && (effect.fade_in_frames != 0 || effect.fade_out_frames != 0))
            {
                return Err(invalid("invalid SE fade"));
            }
            GainDb::new(effect.gain_db).map_err(invalid)?;
            Pan::new(effect.pan).map_err(invalid)?;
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
            if lane
                .quiet
                .iter()
                .any(|q| q[0] < 0 || q[0] >= q[1] || q[1] > lane.frames)
            {
                return Err(invalid("invalid lane quiet evidence"));
            }
            lane.validate_fades()?;
            let mut end = 0;
            for c in &lane.clips {
                if !matches!(c.role.as_str(), "lead" | "peer" | "overlay")
                    || c.source[0] < 0
                    || c.source[1] > lane.frames
                    || c.source[0] >= c.source[1]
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

    pub fn project(&self, range: Span, source: Option<&str>) -> io::Result<Vec<Value>> {
        self.project_ranges(range, source)?
            .into_iter()
            .map(|projection| serde_json::to_value(projection).map_err(invalid))
            .collect()
    }

    pub fn project_ranges(
        &self,
        range: Span,
        source: Option<&str>,
    ) -> io::Result<Vec<Projection<'_>>> {
        if range[0] < 0 || range[1] <= range[0] {
            return Err(invalid("invalid probe range"));
        }
        if source.is_some_and(|s| !self.lanes.contains_key(s)) {
            return Err(invalid("unknown probe speaker"));
        }
        let mut result = Vec::new();
        for (speaker, lane) in &self.lanes {
            if source.is_some_and(|s| s != speaker) {
                continue;
            }
            for (index, c) in lane.clips.iter().enumerate() {
                let mut source_read = c.source;
                let mut program_read = c.program;
                if let Some(f) = index.checked_sub(1).and_then(|i| lane.crossfades.get(&i)) {
                    source_read[0] = f.right_read[0];
                    program_read[0] = f.program[0];
                }
                if let Some(f) = lane.crossfades.get(&index) {
                    source_read[1] = f.left_read[1];
                    program_read[1] = f.program[1];
                }
                let axis = if source.is_some() {
                    source_read
                } else {
                    program_read
                };
                let a = range[0].max(axis[0]);
                let b = range[1].min(axis[1]);
                if a >= b {
                    continue;
                }
                let project = |origin: i64| [origin + (a - axis[0]), origin + (b - axis[0])];
                let program = project(program_read[0]);
                let mut reads = Vec::new();
                for (side, fade) in [
                    (
                        FadeSide::Right,
                        index.checked_sub(1).and_then(|i| lane.crossfades.get(&i)),
                    ),
                    (FadeSide::Left, lane.crossfades.get(&index)),
                ] {
                    if let Some(f) =
                        fade.filter(|f| f.program[0] < program[1] && program[0] < f.program[1])
                    {
                        reads.push(ProjectedCrossfade {
                            side,
                            program: f.program,
                            left_read: f.left_read,
                            right_read: f.right_read,
                        });
                    }
                }
                result.push(Projection {
                    speaker,
                    block_id: &c.block_id,
                    utterance_id: &c.utterance_id,
                    segment: &c.segment,
                    source: project(source_read[0]),
                    program,
                    crossfades: reads,
                });
            }
        }
        Ok(result)
    }

    pub fn excerpt(&self, first: &str, last: &str) -> io::Result<Span> {
        let get = |id: &str| {
            self.blocks
                .get(id)
                .ok_or_else(|| invalid("unknown excerpt block"))
        };
        let first_span = get(first)?;
        let last_span = get(last)?;
        if first_span[0] > last_span[1] {
            return Err(invalid("reversed block range"));
        }
        let mut edges = [first_span[0], last_span[1]];
        for (side, edge) in edges.iter_mut().enumerate() {
            loop {
                let mut outer = *edge;
                for lane in self.lanes.values() {
                    if lane
                        .crossfades
                        .values()
                        .any(|f| f.program[0] < *edge && *edge < f.program[1])
                    {
                        return Err(invalid("excerpt cuts an active voice"));
                    }
                    for c in lane
                        .clips
                        .iter()
                        .filter(|c| c.program[0] < *edge && *edge < c.program[1])
                    {
                        let source = c.source[0] + (*edge - c.program[0]);
                        let quiet = lane
                            .quiet
                            .iter()
                            .find(|q| q[0] <= source && source <= q[1])
                            .ok_or_else(|| invalid("excerpt cuts an active voice"))?;
                        if c.protected_ranges().any(|r| r[0] < source && source < r[1]) {
                            return Err(invalid("excerpt cuts an active voice"));
                        }
                        let boundary = if side == 0 {
                            c.protected_ranges()
                                .map(|r| r[1])
                                .filter(|&p| p <= source)
                                .max()
                                .unwrap_or(c.source[0])
                                .max(c.source[0])
                                .max(quiet[0])
                        } else {
                            c.protected_ranges()
                                .map(|r| r[0])
                                .filter(|&p| p >= source)
                                .min()
                                .unwrap_or(c.source[1])
                                .min(c.source[1])
                                .min(quiet[1])
                        };
                        let projected = c.program[0] + (boundary - c.source[0]);
                        outer = if side == 0 {
                            outer.min(projected)
                        } else {
                            outer.max(projected)
                        };
                    }
                }
                if outer == *edge {
                    break;
                }
                *edge = outer;
            }
        }
        if edges[0] >= edges[1] {
            return Err(invalid("excerpt cuts an active voice"));
        }
        Ok(edges)
    }
}
