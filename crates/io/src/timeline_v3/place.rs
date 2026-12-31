use super::{add, frames, shifted, single_frame, Clip, ClipRole, Lane, LaneInput, Timeline};
use crate::{
    invalid,
    script::{BlockKind, Script, UtteranceJoin},
    timeline::{intersection, Span},
};
use otohane_foundation::config::FadeParams;
use serde_json::Value;
use std::{collections::BTreeMap, io};

struct Turn<'a> {
    speaker: &'a str,
    utterance: &'a str,
    role: ClipRole,
    relative_onset: i64,
}

impl<'a> Turn<'a> {
    fn new(
        voice: &'a Value,
        speaker: &'a str,
        role: ClipRole,
        relative_onset: i64,
    ) -> io::Result<Self> {
        Ok(Self {
            speaker,
            utterance: field(voice, "id")?,
            role,
            relative_onset,
        })
    }
}

struct Row<'a> {
    id: &'a str,
    may_omit: bool,
    turns: Vec<Turn<'a>>,
}

struct PreviousTurn<'a> {
    speaker: &'a str,
    tail: i64,
    speech: i64,
}

pub(super) struct StandaloneGap<'a> {
    pub block: &'a str,
    pub event: &'a str,
    pub at: i64,
    pub latest: i64,
    pub length: i64,
}

pub(super) struct Utterance {
    clips: Vec<Clip>,
    active: Span,
    lexical_onset: Option<i64>,
}

fn hull(a: Span, b: Span) -> Span {
    [a[0].min(b[0]), a[1].max(b[1])]
}

impl Utterance {
    pub(super) fn from_clips(id: &str, clips: Vec<Clip>) -> io::Result<Self> {
        let extent = |ranges: fn(&Clip) -> &[Span]| {
            clips
                .iter()
                .flat_map(|c| ranges(c).iter().map(|r| r.map(|p| c.program_frame(p))))
                .reduce(hull)
        };
        let lexical = extent(|c| &c.speech);
        let active = extent(Clip::placement_ranges)
            .into_iter()
            .chain(lexical)
            .reduce(hull)
            .ok_or_else(|| invalid(format!("no measured sound or confirmed speech for {id}")))?;
        Ok(Self {
            clips,
            active,
            lexical_onset: lexical.map(|r| r[0]),
        })
    }

    fn onset(&self, synchronize: bool) -> i64 {
        if synchronize {
            self.lexical_onset.unwrap_or(self.active[0])
        } else {
            self.active[0]
        }
    }
}

fn field<'a>(value: &'a Value, key: &str) -> io::Result<&'a str> {
    value[key]
        .as_str()
        .ok_or_else(|| invalid(format!("missing timeline {key}")))
}

impl Lane {
    fn place_bed(&mut self, id: &str, part: Utterance, origin: i64, stop: i64) -> io::Result<i64> {
        if origin >= stop || self.clips.last().is_some_and(|c| c.program[1] > origin) {
            return Err(invalid(format!(
                "same-speaker clip collision or empty bed: {id}"
            )));
        }
        let mut end = origin;
        for mut clip in part.clips {
            let start = add(origin, clip.program[0])?;
            if start >= stop {
                break;
            }
            end = add(origin, clip.program[1])?.min(stop);
            clip.program = [start, end];
            clip.source[1] = clip.source[0] + (end - start);
            clip.fade_in = clip.fade_in.min(end - start);
            clip.fade_out = clip.fade_out.min(end - start - clip.fade_in);
            for ranges in std::iter::once(&mut clip.speech).chain(&mut clip.acoustic) {
                *ranges = ranges
                    .iter()
                    .filter_map(|&r| intersection(r, clip.source))
                    .collect();
            }
            clip.block_id = id.into();
            clip.role = ClipRole::Overlay;
            self.clips.push(clip);
        }
        Ok(end)
    }
}

pub(super) fn place_blocks<'a>(
    timeline: &mut Timeline,
    script: &'a Script,
    inputs: &'a BTreeMap<String, LaneInput<'_>>,
    parts: BTreeMap<String, Utterance>,
    spacing: &'a BTreeMap<String, [i64; 2]>,
    fade: &'a FadeParams,
) -> io::Result<Vec<StandaloneGap<'a>>> {
    let joins = script.pause_targets()?;
    let doc = script
        .compiled
        .as_ref()
        .ok_or_else(|| invalid("missing timeline"))?;
    let mut placement = Placement {
        timeline,
        inputs,
        spacing,
        fade,
        joins,
        parts,
        gaps: vec![],
        beds: BTreeMap::new(),
        cursor: 0,
        previous_extent: 0,
        previous_turn: None,
        after_gap: false,
    };
    for (kind, block) in doc.input_blocks() {
        placement.place(kind, block)?;
    }
    if !placement.parts.is_empty() {
        return Err(invalid("unused voice allocation"));
    }
    Ok(placement.gaps)
}

struct Placement<'a, 'i, 't> {
    timeline: &'t mut Timeline,
    inputs: &'a BTreeMap<String, LaneInput<'i>>,
    spacing: &'a BTreeMap<String, [i64; 2]>,
    fade: &'a FadeParams,
    joins: BTreeMap<String, UtteranceJoin>,
    parts: BTreeMap<String, Utterance>,
    gaps: Vec<StandaloneGap<'a>>,
    beds: BTreeMap<&'a str, (&'a str, i64)>,
    cursor: i64,
    previous_extent: i64,
    previous_turn: Option<PreviousTurn<'a>>,
    after_gap: bool,
}

impl<'a> Placement<'a, '_, '_> {
    fn place(&mut self, kind: BlockKind, block: &'a Value) -> io::Result<()> {
        let id = field(block, "id")?;
        let rows = match kind {
            BlockKind::BedStart => {
                self.beds
                    .insert(field(block, "speaker")?, (id, self.cursor));
                return Ok(());
            }
            BlockKind::BedStop => return self.stop_bed(field(block, "speaker")?),
            BlockKind::SeEvent if block["mode"] == "standalone_gap" => {
                return self.reserve_gap(id, block)
            }
            BlockKind::SeEvent => return Ok(()),
            BlockKind::Utterance => vec![Row {
                id,
                may_omit: true,
                turns: vec![Turn::new(
                    block,
                    field(block, "speaker")?,
                    ClipRole::Lead,
                    0,
                )?],
            }],
            BlockKind::Unison => unison_rows(block)?,
            BlockKind::ParallelGroup => vec![Row {
                id,
                may_omit: block["allow_solo"] == true,
                turns: self.parallel_turns(block)?,
            }],
        };
        let mut extent = None;
        for row in rows {
            extent = extent
                .into_iter()
                .chain(self.place_row(kind, row)?)
                .reduce(hull);
        }
        if let Some(extent) = extent {
            if kind == BlockKind::ParallelGroup {
                self.check_overrun(block, extent[1])?;
                self.cursor = self.cursor.max(extent[1]);
            }
            self.previous_extent = extent[1];
            self.timeline.blocks.insert(id.into(), extent);
        }
        Ok(())
    }

    fn stop_bed(&mut self, speaker: &str) -> io::Result<()> {
        let (id, origin) = self
            .beds
            .remove(speaker)
            .ok_or_else(|| invalid("unmatched bed_stop"))?;
        let Some(part) = self.parts.remove(id) else {
            if self.inputs[speaker].omits(id) {
                return Ok(());
            }
            return Err(invalid(format!("unallocated utterance {id}")));
        };
        let end = self
            .timeline
            .lanes
            .get_mut(speaker)
            .ok_or_else(|| invalid("unknown bed speaker"))?
            .place_bed(id, part, origin, self.cursor)?;
        self.timeline.blocks.insert(id.into(), [origin, end]);
        self.timeline.program_frames = self.timeline.program_frames.max(end);
        Ok(())
    }

    fn reserve_gap(&mut self, block_id: &'a str, block: &'a Value) -> io::Result<()> {
        let event = field(&block["se"], "id")?;
        let length = match self.spacing.get(event) {
            Some([_, length]) => *length,
            None => frames(
                block["gap_override_s"].as_f64().unwrap_or(0.),
                self.timeline.program_clock,
            )?,
        };
        self.gaps.push(StandaloneGap {
            block: block_id,
            event,
            at: self.cursor,
            latest: self.previous_extent.max(self.cursor),
            length,
        });
        self.previous_turn = None;
        self.after_gap = true;
        Ok(())
    }

    fn parallel_turns(&self, block: &'a Value) -> io::Result<Vec<Turn<'a>>> {
        let lead = &block["lead"];
        let mut turns = vec![Turn::new(lead, field(lead, "speaker")?, ClipRole::Lead, 0)?];
        for child in block["concurrent"]
            .as_array()
            .ok_or_else(|| invalid("invalid parallel"))?
        {
            let anchor_offset = match field(child, "anchor")? {
                "start" => 0,
                anchor => self.cue_offset(lead, anchor)?,
            };
            let offset = add(
                anchor_offset,
                frames(
                    child["offset_ms"].as_f64().unwrap_or(0.) / 1000.,
                    self.timeline.program_clock,
                )?,
            )?;
            let role = match field(child, "role")? {
                "peer" => ClipRole::Peer,
                "overlay" => ClipRole::Overlay,
                _ => return Err(invalid("invalid parallel role or anchor")),
            };
            turns.push(Turn::new(child, field(child, "speaker")?, role, offset)?);
        }
        Ok(turns)
    }

    fn cue_offset(&self, lead: &Value, anchor: &str) -> io::Result<i64> {
        let unresolved = || invalid("unresolved parallel cue anchor");
        let id = field(lead, "id")?;
        let cue = anchor
            .strip_prefix("cue:")
            .ok_or_else(|| invalid("invalid parallel cue"))?;
        let points = self.inputs[field(lead, "speaker")?]
            .cue_points(id, cue)
            .ok_or_else(unresolved)?;
        let part = self
            .parts
            .get(id)
            .ok_or_else(|| invalid("missing parallel lead"))?;
        let frame = single_frame(
            points
                .iter()
                .flat_map(|&point| part.clips.iter().filter_map(move |c| c.program_at(point))),
        )
        .ok_or_else(unresolved)?;
        Ok(frame - part.onset(true))
    }

    fn row_origin(&self, kind: BlockKind, row: &Row<'_>) -> io::Result<i64> {
        let mut origin = self.cursor;
        if self.timeline.program_frames > 0 {
            let incoming = self.parts.get(row.id);
            let switch = self.previous_turn.as_ref().filter(|previous| {
                kind == BlockKind::Utterance
                    && row.turns.iter().all(|t| t.speaker != previous.speaker)
            });
            let gap = match (self.joins.get(row.id), switch) {
                (Some(join), Some(previous)) if join.overlap => {
                    -otohane_plan::timeline::cal10_overlap_frames(
                        self.timeline.program_clock,
                        self.fade,
                    )
                    .map_err(invalid)?
                    .min(previous.speech)
                    .min(incoming.map_or(0, |p| p.active[1] - p.active[0]))
                }
                (Some(join), _) => frames(join.gap_seconds, self.timeline.program_clock)?,
                (None, Some(previous)) => {
                    incoming.map_or(0, |part| previous.tail.max(part.active[0]))
                }
                (None, None) => 0,
            };
            origin = add(origin, gap)?;
        }
        let synchronize = kind != BlockKind::Utterance;
        for turn in &row.turns {
            let Some(part) = self.parts.get(turn.utterance) else {
                continue;
            };
            let lane = self
                .timeline
                .lanes
                .get(turn.speaker)
                .ok_or_else(|| invalid("unknown voice lane"))?;
            let mut earliest = match lane.clips.last() {
                Some(last) => add(
                    last.program[1],
                    self.inputs[turn.speaker].pause_before(part.clips[0].source[0]),
                )?,
                None => 0,
            };
            if self.after_gap {
                earliest = earliest.max(self.timeline.program_frames);
            }
            origin = origin.max(
                add(earliest, part.onset(synchronize))?
                    .checked_sub(turn.relative_onset)
                    .ok_or_else(|| invalid("timeline overflow"))?,
            );
        }
        Ok(origin)
    }

    fn place_row(&mut self, kind: BlockKind, row: Row<'a>) -> io::Result<Option<Span>> {
        let origin = self.row_origin(kind, &row)?;
        self.after_gap = false;
        self.previous_turn = None;
        self.cursor = origin;
        let mut extent = None;
        for turn in row.turns {
            let Some(part) = self.parts.remove(turn.utterance) else {
                if row.may_omit && self.inputs[turn.speaker].omits(turn.utterance) {
                    continue;
                }
                return Err(invalid(format!("unallocated utterance {}", turn.utterance)));
            };
            let onset = part.onset(kind != BlockKind::Utterance);
            let base = add(add(origin, turn.relative_onset)?, -onset)?;
            let active_end = add(base, part.active[1])?;
            let lane = self
                .timeline
                .lanes
                .get_mut(turn.speaker)
                .ok_or_else(|| invalid("unknown voice lane"))?;
            if lane.clips.last().is_some_and(|prev| prev.program[1] > base) {
                return Err(invalid(format!(
                    "same-speaker clip collision: {}",
                    turn.utterance
                )));
            }
            let mut end = base;
            for mut clip in part.clips {
                clip.program = shifted(clip.program, base)?;
                end = clip.program[1];
                clip.block_id = row.id.into();
                clip.role = turn.role;
                lane.clips.push(clip);
            }
            if kind == BlockKind::Utterance {
                self.previous_turn = Some(PreviousTurn {
                    speaker: turn.speaker,
                    tail: end - active_end,
                    speech: part.active[1] - onset,
                });
            }
            let span = [base, end];
            self.timeline.blocks.insert(turn.utterance.into(), span);
            self.timeline.program_frames = self.timeline.program_frames.max(end);
            self.cursor = self.cursor.max(active_end);
            extent = extent.into_iter().chain([span]).reduce(hull);
        }
        if let Some(extent) = extent {
            self.timeline.blocks.insert(row.id.into(), extent);
        }
        Ok(extent)
    }

    fn check_overrun(&self, block: &Value, end: i64) -> io::Result<()> {
        let limit = block["max_overrun_ms"].as_f64().or_else(|| {
            block["concurrent"]
                .as_array()?
                .iter()
                .any(|c| c["role"] == "overlay")
                .then_some(2000.)
        });
        let lead = self.timeline.blocks.get(field(&block["lead"], "id")?);
        if let (Some(limit), Some(lead)) = (limit, lead) {
            if end - lead[1] > frames(limit / 1000., self.timeline.program_clock)? {
                return Err(invalid("parallel_lane_overflow"));
            }
        }
        Ok(())
    }
}

fn unison_rows(block: &Value) -> io::Result<Vec<Row<'_>>> {
    block["lines"]
        .as_array()
        .ok_or_else(|| invalid("invalid unison"))?
        .iter()
        .map(|line| {
            let turns = line["voices"]
                .as_object()
                .ok_or_else(|| invalid("invalid unison voices"))?
                .iter()
                .map(|(speaker, voice)| Turn::new(voice, speaker, ClipRole::Peer, 0))
                .collect::<io::Result<_>>()?;
            Ok(Row {
                id: field(line, "id")?,
                may_omit: line["allow_solo"]
                    .as_bool()
                    .unwrap_or(block["allow_solo"] == true),
                turns,
            })
        })
        .collect()
}
