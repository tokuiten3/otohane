use super::{add, frames, Clip, Lane, LaneInput, Span, Timeline, SCHEMA};
use crate::{
    invalid,
    script::{BlockKind, Script},
};
use otohane_plan::interval::SourceRange;
use serde_json::Value;
use std::{collections::BTreeMap, io};

struct Turn {
    speaker: String,
    utterance: String,
    role: String,
    relative_onset: i64,
}

struct Utterance {
    clips: Vec<Clip>,
    active: Span,
    lexical_onset: Option<i64>,
}

impl Utterance {
    fn from_clips(id: &str, clips: Vec<Clip>) -> io::Result<Self> {
        let extent = |ranges: fn(&Clip) -> &[Span]| {
            clips
                .iter()
                .flat_map(|c| ranges(c).iter().map(|r| r.map(|p| c.program_frame(p))))
                .reduce(|a, b| [a[0].min(b[0]), a[1].max(b[1])])
        };
        let lexical = extent(|c| &c.speech);
        let active = match (extent(Clip::placement_ranges), lexical) {
            (Some(a), Some(l)) => [a[0].min(l[0]), a[1].max(l[1])],
            (Some(a), None) => a,
            (None, Some(l)) => l,
            (None, None) => {
                return Err(invalid(format!(
                    "no measured sound or confirmed speech for {id}"
                )))
            }
        };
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

fn intersecting(ranges: &[SourceRange], source: Span) -> impl Iterator<Item = Span> + '_ {
    let first = ranges.partition_point(|r| r.end().value() <= source[0]);
    ranges[first..]
        .iter()
        .take_while(move |r| r.start().value() < source[1])
        .map(move |r| {
            [
                r.start().value().max(source[0]),
                r.end().value().min(source[1]),
            ]
        })
}

fn clipped(range: Span, source: Span) -> Option<Span> {
    let span = [range[0].max(source[0]), range[1].min(source[1])];
    (span[0] < span[1]).then_some(span)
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
                    .filter_map(|&r| clipped(r, clip.source))
                    .collect();
            }
            clip.block_id = id.into();
            clip.role = "overlay".into();
            self.clips.push(clip);
        }
        Ok(end)
    }
}

impl Timeline {
    pub fn plan(
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
        rate: u32,
    ) -> io::Result<Self> {
        Self::plan_with_spacing(script, inputs, rate, &BTreeMap::new())
    }
    pub fn plan_with_spacing(
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
        rate: u32,
        spacing: &BTreeMap<String, [i64; 2]>,
    ) -> io::Result<Self> {
        Self::plan_with_spacing_and_fade(
            script,
            inputs,
            rate,
            spacing,
            &otohane_plan::timeline::Cal10FadeConfig::default(),
        )
    }
    pub fn plan_with_spacing_and_fade(
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
        rate: u32,
        spacing: &BTreeMap<String, [i64; 2]>,
        fade: &otohane_plan::timeline::Cal10FadeConfig,
    ) -> io::Result<Self> {
        let slots = script.voice_slots()?;
        if rate == 0 || inputs.is_empty() || slots.keys().ne(inputs.keys()) {
            return Err(invalid("timeline voice set mismatch"));
        }
        let mut result = Self {
            schema: SCHEMA.into(),
            program_clock: rate,
            projected_lines: script
                .lines
                .iter()
                .filter(|l| matches!(l.kind, crate::script::LineKind::Dialogue(_)))
                .map(|l| (l.line_number, l.id.clone()))
                .collect(),
            program_frames: 0,
            lanes: BTreeMap::new(),
            blocks: BTreeMap::new(),
            se_anchors: BTreeMap::new(),
            pans: BTreeMap::new(),
            se: vec![],
            spacing_blocks: vec![],
        };
        let mut parts = BTreeMap::<String, Vec<Clip>>::new();
        for (speaker, input) in inputs {
            let binding = input.ledger.edit().binding();
            if binding.voice().speaker.as_ref().map(|s| s.as_str()) != Some(speaker)
                || binding.clock().rate().hz() != rate
            {
                return Err(invalid("voice lane clock or speaker mismatch"));
            }
            result.lanes.insert(
                speaker.clone(),
                Lane {
                    source: binding.source_id().as_str().into(),
                    sha256: binding.sha256().into(),
                    snapshot_sha256: input.snapshot.to_hex(),
                    analysis_id: input.analysis_id.to_hex(),
                    frames: binding.frame_count(),
                    sample_rate: rate,
                    clock_id: binding.clock().id(),
                    quiet: input.quiet.clone(),
                    clips: vec![],
                    crossfades: BTreeMap::new(),
                },
            );
            let mut bodies = input
                .ir
                .as_ref()
                .map(|ir| {
                    ir.items()
                        .iter()
                        .enumerate()
                        .filter_map(|(i, item)| item.voice().map(|c| (i, c)))
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            bodies.sort_by_key(|(_, body)| body.source().start().value());
            let audible = input
                .edges
                .as_ref()
                .map(|[measured, quiet, _]| {
                    measured.difference(quiet).map(|sound| (measured, sound))
                })
                .transpose()
                .map_err(invalid)?;
            for allocation in input.ledger.allocations() {
                let id = allocation.utterance_id.as_str();
                let clips = parts.entry(id.into()).or_default();
                let src = [
                    allocation.source.start().value(),
                    allocation.source.end().value(),
                ];
                let mut pieces = Vec::new();
                if input.ir.is_some() {
                    let first = bodies.partition_point(|(_, c)| c.source().end().value() <= src[0]);
                    for &(index, body) in bodies[first..]
                        .iter()
                        .take_while(|(_, c)| c.source().start().value() < src[1])
                    {
                        let a = src[0].max(body.source().start().value());
                        let b = src[1].min(body.source().end().value());
                        if a < b {
                            pieces.push(([a, b], Some((index, body))));
                        }
                    }
                } else {
                    pieces.push((src, None));
                }
                for (src, part) in pieces {
                    let mut start = clips.last().map_or(0, |c| c.program[1]);
                    let (mut fade_in, mut fade_out) = (0, 0);
                    if let (Some(ir), Some((index, body))) = (&input.ir, part) {
                        use otohane_plan::timeline::SeamTransition;
                        if src[0] == body.source().start().value() {
                            if let Some(prev) = index.checked_sub(1).and_then(|i| ir.items().get(i))
                            {
                                if prev.voice().is_none() && !clips.is_empty() {
                                    start = add(start, prev.program().len())?;
                                }
                            }
                            if let Some(SeamTransition::Ramps { right: Some(f), .. }) = index
                                .checked_sub(1)
                                .and_then(|i| ir.seams().get(i))
                                .map(|s| s.transition)
                            {
                                fade_in = f.range.len().min(src[1] - src[0]);
                            }
                        }
                        if src[1] == body.source().end().value() {
                            if let Some(SeamTransition::Ramps { left: Some(f), .. }) =
                                ir.seams().get(index).map(|s| s.transition)
                            {
                                fade_out = f.range.len().min(src[1] - src[0] - fade_in);
                            }
                        }
                    }

                    let end = add(start, src[1] - src[0])?;
                    let acoustic = audible
                        .as_ref()
                        .filter(|(measured, _)| {
                            intersecting(measured.spans(), src).next().is_some()
                        })
                        .map(|(_, sound)| intersecting(sound.spans(), src).collect());
                    clips.push(Clip {
                        speech: input
                            .speech
                            .get(id)
                            .into_iter()
                            .flatten()
                            .filter_map(|&range| clipped(range, src))
                            .collect(),
                        acoustic,
                        fade_in,
                        fade_out,
                        segment: allocation.segment.as_str().into(),
                        utterance_id: id.into(),
                        block_id: String::new(),
                        role: String::new(),
                        source: src,
                        program: [start, end],
                    });
                }
            }
        }
        let mut parts = parts
            .into_iter()
            .map(|(id, clips)| {
                let utterance = Utterance::from_clips(&id, clips)?;
                Ok((id, utterance))
            })
            .collect::<io::Result<BTreeMap<_, _>>>()?;
        let targets = script.pause_targets()?;
        let mut cursor = 0;
        let mut lane_pauses = BTreeMap::new();
        for (speaker, input) in inputs {
            if let Some(ir) = &input.ir {
                for pair in ir.items().windows(2) {
                    if pair[0].voice().is_none() {
                        if let Some(right) = pair[1].voice() {
                            lane_pauses.insert(
                                (speaker.as_str(), right.source().start().value()),
                                pair[0].program().len(),
                            );
                        }
                    }
                }
            }
        }
        let mut previous_turn: Option<(String, i64, i64)> = None;
        let mut gaps = Vec::new();
        let mut after_gap = false;
        let mut previous_extent = 0;
        let doc = script
            .compiled
            .as_ref()
            .ok_or_else(|| invalid("missing timeline"))?;
        let mut beds = BTreeMap::new();
        for (kind, block) in doc.input_blocks() {
            let block_id = field(block, "id")?;
            let mut groups = Vec::new();
            let turn =
                |child: &Value, speaker: &str, role: &str, offset: i64| -> io::Result<Turn> {
                    Ok(Turn {
                        speaker: speaker.into(),
                        utterance: field(child, "id")?.into(),
                        role: role.into(),
                        relative_onset: offset,
                    })
                };
            match kind {
                BlockKind::BedStart => {
                    beds.insert(field(block, "speaker")?, (block_id, cursor));
                    continue;
                }
                BlockKind::BedStop => {
                    let speaker = field(block, "speaker")?;
                    let (id, origin) = beds
                        .remove(speaker)
                        .ok_or_else(|| invalid("unmatched bed_stop"))?;
                    let Some(part) = parts.remove(id) else {
                        if inputs[speaker]
                            .ledger
                            .edit()
                            .omitted_lines()
                            .iter()
                            .any(|o| o.line_id.as_str() == id)
                        {
                            continue;
                        }
                        return Err(invalid(format!("unallocated utterance {id}")));
                    };
                    let lane = result
                        .lanes
                        .get_mut(speaker)
                        .ok_or_else(|| invalid("unknown bed speaker"))?;
                    let end = lane.place_bed(id, part, origin, cursor)?;
                    result.blocks.insert(id.into(), [origin, end]);
                    result.program_frames = result.program_frames.max(end);
                    continue;
                }
                BlockKind::Utterance => groups.push((
                    block_id,
                    vec![turn(block, field(block, "speaker")?, "lead", 0)?],
                )),
                BlockKind::Unison => {
                    for line in block["lines"]
                        .as_array()
                        .ok_or_else(|| invalid("invalid unison"))?
                    {
                        let voices = line["voices"]
                            .as_object()
                            .ok_or_else(|| invalid("invalid unison voices"))?;
                        let turns = voices
                            .iter()
                            .map(|(s, v)| turn(v, s, "peer", 0))
                            .collect::<io::Result<_>>()?;
                        groups.push((field(line, "id")?, turns));
                    }
                }
                BlockKind::ParallelGroup => {
                    let lead = &block["lead"];
                    let mut turns = vec![turn(lead, field(lead, "speaker")?, "lead", 0)?];
                    for child in block["concurrent"]
                        .as_array()
                        .ok_or_else(|| invalid("invalid parallel"))?
                    {
                        let anchor = field(child, "anchor")?;
                        let anchor_offset = if anchor == "start" {
                            0
                        } else {
                            let lead_id = field(lead, "id")?;
                            let key = anchor
                                .strip_prefix("cue:")
                                .ok_or_else(|| invalid("invalid parallel cue"))?;
                            let input = &inputs[field(lead, "speaker")?];
                            let values = input
                                .cue_candidates
                                .get(&format!("{lead_id}:cue:{key}"))
                                .ok_or_else(|| invalid("unresolved parallel cue anchor"))?;
                            let lead = parts
                                .get(lead_id)
                                .ok_or_else(|| invalid("missing parallel lead"))?;
                            let points = values
                                .iter()
                                .flat_map(|point| {
                                    lead.clips
                                        .iter()
                                        .filter(move |clip| {
                                            clip.source[0] <= *point && *point < clip.source[1]
                                        })
                                        .map(move |clip| {
                                            clip.program[0] + (*point - clip.source[0])
                                        })
                                })
                                .collect::<std::collections::BTreeSet<_>>();
                            if points.len() != 1 {
                                return Err(invalid("unresolved parallel cue anchor"));
                            }
                            *points
                                .first()
                                .ok_or_else(|| invalid("unresolved parallel cue anchor"))?
                                - lead.onset(true)
                        };
                        let offset = add(
                            anchor_offset,
                            frames(child["offset_ms"].as_f64().unwrap_or(0.) / 1000., rate)?,
                        )?;
                        turns.push(turn(
                            child,
                            field(child, "speaker")?,
                            field(child, "role")?,
                            offset,
                        )?);
                    }
                    groups.push((block_id, turns));
                }
                BlockKind::SeEvent if block["mode"] == "standalone_gap" => {
                    previous_turn = None;
                    after_gap = true;
                    gaps.push((
                        block_id.to_owned(),
                        field(&block["se"], "id")?.to_owned(),
                        cursor,
                        previous_extent.max(cursor),
                        spacing
                            .get(field(&block["se"], "id")?)
                            .map(|v| Ok(v[1]))
                            .unwrap_or_else(|| {
                                frames(block["gap_override_s"].as_f64().unwrap_or(0.), rate)
                            })?,
                    ));
                    continue;
                }
                BlockKind::SeEvent => continue,
            }
            let mut extent = [i64::MAX, 0];
            for (row, turns) in groups {
                let mut origin = cursor;
                if result.program_frames > 0 {
                    let switch = previous_turn.as_ref().filter(|(speaker, _, _)| {
                        turns.len() == 1
                            && turns[0].speaker != *speaker
                            && kind == BlockKind::Utterance
                    });
                    if let Some(join) = targets.get(row) {
                        let gap = if let Some((_, _, previous_speech)) =
                            switch.filter(|_| join.overlap)
                        {
                            let incoming = parts.get(row).map_or(0, |p| p.active[1] - p.active[0]);
                            -otohane_plan::timeline::cal10_overlap_frames_with_config(rate, fade)
                                .map_err(invalid)?
                                .min(*previous_speech)
                                .min(incoming)
                        } else {
                            frames(join.gap_seconds, rate)?
                        };
                        origin = add(origin, gap)?;
                    } else if let Some((_, tail, _)) = switch {
                        if let Some(incoming) = parts.get(row) {
                            origin = add(origin, (*tail).max(incoming.active[0]))?;
                        }
                    }
                }
                let synchronize = kind != BlockKind::Utterance;
                for t in &turns {
                    let Some(part) = parts.get(&t.utterance) else {
                        continue;
                    };
                    let mut earliest = 0;
                    let lane = result
                        .lanes
                        .get(&t.speaker)
                        .ok_or_else(|| invalid("unknown voice lane"))?;
                    if let Some(last) = lane.clips.last() {
                        let pause = lane_pauses
                            .get(&(t.speaker.as_str(), part.clips[0].source[0]))
                            .copied()
                            .unwrap_or(0);
                        earliest = add(last.program[1], pause)?;
                    }
                    if after_gap {
                        earliest = earliest.max(result.program_frames);
                    }
                    let at = add(earliest, part.onset(synchronize))?;
                    origin = origin.max(
                        at.checked_sub(t.relative_onset)
                            .ok_or_else(|| invalid("timeline overflow"))?,
                    );
                }
                after_gap = false;
                let mut next = origin;
                let mut row_extent = [i64::MAX, 0];
                previous_turn = None;
                for t in turns {
                    let Some(part) = parts.remove(&t.utterance) else {
                        if inputs[&t.speaker]
                            .ledger
                            .edit()
                            .omitted_lines()
                            .iter()
                            .any(|o| o.line_id.as_str() == t.utterance)
                            && (row == t.utterance
                                || block["lines"]
                                    .as_array()
                                    .and_then(|ls| ls.iter().find(|l| l["id"] == row))
                                    .and_then(|l| l["allow_solo"].as_bool())
                                    .unwrap_or(block["allow_solo"] == true))
                        {
                            continue;
                        }
                        return Err(invalid(format!("unallocated utterance {}", t.utterance)));
                    };
                    let onset = part.onset(synchronize);
                    let offset = part.active[1];
                    let base = add(add(origin, t.relative_onset)?, -onset)?;
                    let lane = result
                        .lanes
                        .get_mut(&t.speaker)
                        .ok_or_else(|| invalid("unknown voice lane"))?;
                    if lane.clips.last().is_some_and(|prev| prev.program[1] > base) {
                        return Err(invalid(format!(
                            "same-speaker clip collision: {}",
                            t.utterance
                        )));
                    }
                    let mut end = base;
                    for mut clip in part.clips {
                        clip.program = [add(base, clip.program[0])?, add(base, clip.program[1])?];
                        end = clip.program[1];
                        clip.block_id = row.into();
                        clip.role = t.role.clone();
                        lane.clips.push(clip);
                    }
                    if kind == BlockKind::Utterance {
                        previous_turn = Some((t.speaker, end - add(base, offset)?, offset - onset));
                    }
                    result.blocks.insert(t.utterance, [base, end]);
                    next = next.max(add(base, offset)?);
                    row_extent = [row_extent[0].min(base), row_extent[1].max(end)];
                    result.program_frames = result.program_frames.max(end);
                }
                if row_extent[0] != i64::MAX {
                    result.blocks.insert(row.into(), row_extent);
                    extent = [extent[0].min(row_extent[0]), extent[1].max(row_extent[1])];
                }
                if kind == BlockKind::ParallelGroup {
                    let lead = field(&block["lead"], "id")?;
                    if let Some(limit) = block["max_overrun_ms"].as_f64().or_else(|| {
                        block["concurrent"]
                            .as_array()?
                            .iter()
                            .any(|c| c["role"] == "overlay")
                            .then_some(2000.)
                    }) {
                        if let Some(lead) = result.blocks.get(lead) {
                            if row_extent[1] - lead[1] > frames(limit / 1000., rate)? {
                                return Err(invalid("parallel_lane_overflow"));
                            }
                        }
                    }
                    next = next.max(row_extent[1]);
                }
                cursor = next;
            }
            if extent[0] != i64::MAX {
                previous_extent = extent[1];
                result.blocks.insert(block_id.into(), extent);
            }
        }
        if !parts.is_empty() {
            return Err(invalid("unused voice allocation"));
        }
        for (speaker, input) in inputs {
            let lane = result
                .lanes
                .get_mut(speaker)
                .ok_or_else(|| invalid("missing voice lane"))?;
            lane.apply_fades(input, rate, fade)?;
        }
        for (block, _, at, _, _) in &gaps {
            result.blocks.insert(block.clone(), [*at, *at]);
        }
        result.resolve_events(script, inputs)?;
        for (_, event, at, end, _) in &mut gaps {
            if inputs
                .values()
                .any(|i| i.ledger.anchors().keys().any(|k| k.as_str() == event))
            {
                *at = result.se_anchors[event];
                continue;
            }
            let mut candidates = std::collections::BTreeSet::from([*at, *end]);
            for (speaker, lane) in &result.lanes {
                for c in &lane.clips {
                    candidates.extend(c.program);
                    candidates.insert((c.program[0] + c.fade_in).saturating_add(1));
                    for p in c
                        .protected_ranges()
                        .map(|r| r[1])
                        .chain(inputs[speaker].quiet.iter().map(|q| q[0]))
                    {
                        if c.source[0] <= p && p < c.source[1] {
                            candidates.insert(c.program[0] + (p - c.source[0]) + 1);
                        }
                    }
                }
                candidates.extend(
                    lane.crossfades
                        .values()
                        .map(|f| f.program[1].saturating_add(1)),
                );
            }
            let safe: Vec<i64> = candidates
                .range(*at..=*end)
                .copied()
                .filter(|&p| {
                    result
                        .lanes
                        .iter()
                        .all(|(s, l)| l.quiet_split(p, &inputs[s].quiet).is_ok())
                })
                .collect();
            *at = safe
                .iter()
                .copied()
                .find(|&p| {
                    !result
                        .lanes
                        .values()
                        .any(|l| l.clips.iter().any(|c| c.program[0] < p && p < c.program[1]))
                })
                .or_else(|| safe.first().copied())
                .ok_or_else(|| invalid("SpacingUnavailable"))?;
        }
        gaps.sort_by_key(|g| g.2);
        let mut inserted = BTreeMap::new();
        for (id, event, at, _, length) in gaps.into_iter().rev() {
            if length <= 0 {
                return Err(invalid("SpacingUnavailable"));
            }
            for (speaker, lane) in &mut result.lanes {
                lane.split_quiet(at, &inputs[speaker].quiet)?;
                for clip in &mut lane.clips {
                    if clip.program[0] >= at {
                        clip.program =
                            [add(clip.program[0], length)?, add(clip.program[1], length)?];
                    }
                }
            }
            for fade in result
                .lanes
                .values_mut()
                .flat_map(|l| l.crossfades.values_mut())
            {
                if fade.program[0] >= at {
                    fade.program = [add(fade.program[0], length)?, add(fade.program[1], length)?];
                }
            }
            for span in result.blocks.values_mut() {
                if span[0] >= at {
                    span[0] = add(span[0], length)?;
                }
                if span[1] > at {
                    span[1] = add(span[1], length)?;
                }
            }
            result.spacing_blocks.push(id.clone());
            inserted.insert(event, id.clone());
            result.blocks.insert(id, [at, add(at, length)?]);
            result.program_frames = add(result.program_frames, length)?;
        }
        result.spacing_blocks.reverse();
        result.resolve_events(script, inputs)?;
        for (event, block) in inserted {
            result.se_anchors.insert(event, result.blocks[&block][0]);
        }
        for (id, [lead, _]) in spacing {
            let point = result
                .se_anchors
                .get_mut(id)
                .ok_or_else(|| invalid("missing standalone SE anchor"))?;
            *point = add(*point, *lead)?;
        }
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit_v4::decode;
    use otohane_plan::{
        interval::DisjointSpans,
        snapshot::ContentHash,
        time::{Clock, SampleRate},
        timeline::Cal10FadeConfig,
    };
    use serde_json::json;

    #[test]
    fn plan_with_spacing_and_fade_applies_custom_edge_and_overlap_fades() {
        let dir = tempfile::tempdir().expect("tempdir");
        let script_path = dir.path().join("script.yaml");
        let doc = json!({
            "schema": "otohane.script.v1",
            "variant": "recording",
            "cast": {"a": {}, "b": {}},
            "timeline": [
                {"id": "b0001", "kind": "utterance", "speaker": "a", "text": "あ"},
                {"id": "b0002", "kind": "utterance", "speaker": "b", "text": "い", "transition": "overlap"}
            ]
        });
        std::fs::write(&script_path, doc.to_string()).expect("write script");
        let script = Script::load(&script_path).expect("load script");

        let rate = 48_000u32;
        let source_frames = 48_000i64;
        let sha = "11".repeat(32);
        let mut voices = serde_json::Map::new();
        for (speaker, id) in [("a", "b0001"), ("b", "b0002")] {
            let b0 = format!("mint:{sha}:0");
            let b1 = format!("mint:{sha}:20000");
            let b_end = format!("mint:{sha}:{source_frames}");
            let edit = json!({
                "schema": "otohane.edit.v3",
                "work_id": "work",
                "track_id": "Tr1",
                "speaker": speaker,
                "source": {
                    "source_id": format!("work_Tr1:voice:{speaker}:edit"),
                    "sha256": sha,
                    "sample_rate": rate,
                    "frame_count": source_frames,
                    "clock_id": 1
                },
                "boundaries": [
                    {"id": b0, "frame": 0, "origin": "minted"},
                    {"id": b1, "frame": 20000, "origin": "minted"},
                    {"id": b_end, "frame": source_frames, "origin": "minted"}
                ],
                "segments": [
                    {"id": "spoken", "kind": "use", "start": b0, "end": b1, "lines": [id]},
                    {"id": "tail", "kind": "drop", "start": b1, "end": b_end, "reason": "wait", "heard": "drop-001"}
                ],
                "se_anchors": []
            });
            voices.insert(
                speaker.into(),
                json!({
                    "edit": edit,
                    "allocations": [{
                        "segment": "spoken",
                        "utterance_id": id,
                        "src_start": 0,
                        "src_end": 20000
                    }]
                }),
            );
        }
        let ledgers = decode(
            &serde_json::to_vec(&json!({
                "schema": "otohane.edit.v4",
                "track": "Tr1",
                "work_id": "work",
                "voices": voices
            }))
            .expect("encode v4"),
            &script.voice_slots().expect("voice slots"),
        )
        .expect("decode v4");

        let clock = Clock::new(1, SampleRate::new(rate).expect("rate")).expect("clock");
        let full = DisjointSpans::new(
            clock,
            vec![SourceRange::from_values(clock, 0, source_frames).expect("range")],
        )
        .expect("full");
        let empty = DisjointSpans::empty(clock);
        let hash = ContentHash::parse_hex(&"ab".repeat(32)).expect("hash");

        let inputs: BTreeMap<String, LaneInput<'_>> = ledgers
            .iter()
            .map(|(speaker, ledger)| {
                let id = if speaker == "a" { "b0001" } else { "b0002" };
                (
                    speaker.clone(),
                    LaneInput {
                        ir: None,
                        edges: Some([full.clone(), empty.clone(), empty.clone()]),
                        quiet: vec![],
                        analysis_id: hash,
                        snapshot: hash,
                        ledger,
                        cue_candidates: BTreeMap::new(),
                        speech: BTreeMap::from([(id.to_owned(), vec![[5_000, 15_000]])]),
                    },
                )
            })
            .collect();

        let default_tl = Timeline::plan_with_spacing(&script, &inputs, rate, &BTreeMap::new())
            .expect("default plan");
        let custom_fade = Cal10FadeConfig {
            cut_in_ms: 20.0,
            cut_out_ms: 30.0,
            sounding_crossfade_ms: 15.0,
            ..Cal10FadeConfig::default()
        };
        let custom_tl = Timeline::plan_with_spacing_and_fade(
            &script,
            &inputs,
            rate,
            &BTreeMap::new(),
            &custom_fade,
        )
        .expect("custom plan");

        assert_eq!(default_tl.lanes["a"].clips[0].fade_in, 2_304);
        assert_eq!(default_tl.lanes["a"].clips[0].fade_out, 3_264);
        assert_eq!(custom_tl.lanes["a"].clips[0].fade_in, 960);
        assert_eq!(custom_tl.lanes["a"].clips[0].fade_out, 1_440);

        // Overlap pull-in for speaker b should increase from 7 ms (336 frames) to 15 ms (720 frames).
        let default_b_start = default_tl.lanes["b"].clips[0].program[0];
        let custom_b_start = custom_tl.lanes["b"].clips[0].program[0];
        assert_eq!(default_b_start - custom_b_start, 720 - 336);
    }
}
