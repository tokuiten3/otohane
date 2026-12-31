use super::{Crossfade, Timeline};
use crate::{
    invalid,
    timeline::{intersection, Span},
};
use std::io;

#[derive(Debug, serde::Serialize)]
pub struct Projection<'a> {
    pub speaker: &'a str,
    pub block_id: &'a str,
    pub utterance_id: &'a str,
    pub segment: &'a str,
    pub source: Span,
    pub program: Span,
    pub crossfades: Vec<ProjectedCrossfade<'a>>,
}

#[derive(Debug, serde::Serialize)]
pub struct ProjectedCrossfade<'a> {
    pub side: FadeSide,
    #[serde(flatten)]
    pub crossfade: &'a Crossfade,
}

#[derive(Debug, Clone, Copy, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeSide {
    Left,
    Right,
}

impl Timeline {
    pub fn project(&self, range: Span, source: Option<&str>) -> io::Result<Vec<Projection<'_>>> {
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
                let [incoming, outgoing] = lane.seam_crossfades(index);
                if let Some(f) = incoming {
                    source_read[0] = f.right_read[0];
                    program_read[0] = f.program[0];
                }
                if let Some(f) = outgoing {
                    source_read[1] = f.left_read[1];
                    program_read[1] = f.program[1];
                }
                let axis = if source.is_some() {
                    source_read
                } else {
                    program_read
                };
                let Some([a, b]) = intersection(range, axis) else {
                    continue;
                };
                let project = |origin: i64| [origin + (a - axis[0]), origin + (b - axis[0])];
                let program = project(program_read[0]);
                let crossfades = [(FadeSide::Right, incoming), (FadeSide::Left, outgoing)]
                    .into_iter()
                    .filter_map(|(side, fade)| {
                        let crossfade = fade?;
                        intersection(crossfade.program, program)?;
                        Some(ProjectedCrossfade { side, crossfade })
                    })
                    .collect();
                result.push(Projection {
                    speaker,
                    block_id: &c.block_id,
                    utterance_id: &c.utterance_id,
                    segment: &c.segment,
                    source: project(source_read[0]),
                    program,
                    crossfades,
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
                        let source = c.source_frame(*edge);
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
                        let projected = c.program_frame(boundary);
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
