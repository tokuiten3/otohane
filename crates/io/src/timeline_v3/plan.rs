use super::{
    add,
    place::{place_blocks, Utterance},
    Clip, ClipRole, Lane, LaneInput, Timeline, SCHEMA,
};
use crate::{
    invalid,
    script::Script,
    timeline::{intersection, Span},
};
use otohane_foundation::config::FadeParams;
use otohane_plan::{
    interval::SourceRange,
    timeline::{SeamTransition, TimelineIr, VoiceClip},
};
use std::{collections::BTreeMap, io};

fn intersecting(ranges: &[SourceRange], source: Span) -> impl Iterator<Item = Span> + '_ {
    let first = ranges.partition_point(|r| r.end().value() <= source[0]);
    ranges[first..]
        .iter()
        .take_while(move |r| r.start().value() < source[1])
        .filter_map(move |r| intersection([r.start().value(), r.end().value()], source))
}

#[derive(Default)]
struct PlannedEdges {
    pause_before: i64,
    fade_in: i64,
    fade_out: i64,
}

impl PlannedEdges {
    fn new(ir: &TimelineIr, index: usize, body: &VoiceClip, piece: Span) -> Self {
        let length = piece[1] - piece[0];
        let mut edges = Self::default();
        if let Some(before) = index
            .checked_sub(1)
            .filter(|_| piece[0] == body.source().start().value())
        {
            edges.pause_before = ir
                .items()
                .get(before)
                .filter(|item| item.voice().is_none())
                .map_or(0, |gap| gap.program().len());
            if let Some(SeamTransition::Ramps { right: Some(f), .. }) =
                ir.seams().get(before).map(|s| s.transition)
            {
                edges.fade_in = f.range.len().min(length);
            }
        }
        if piece[1] == body.source().end().value() {
            if let Some(SeamTransition::Ramps { left: Some(f), .. }) =
                ir.seams().get(index).map(|s| s.transition)
            {
                edges.fade_out = f.range.len().min(length - edges.fade_in);
            }
        }
        edges
    }
}

impl LaneInput<'_> {
    pub(super) fn omits(&self, line: &str) -> bool {
        self.ledger
            .edit()
            .omitted_lines()
            .iter()
            .any(|omitted| omitted.line_id.as_str() == line)
    }

    pub(super) fn pause_before(&self, source: i64) -> i64 {
        self.ir
            .iter()
            .flat_map(|ir| ir.items().windows(2))
            .filter(|pair| pair[0].voice().is_none())
            .rfind(|pair| {
                pair[1]
                    .voice()
                    .is_some_and(|right| right.source().start().value() == source)
            })
            .map_or(0, |pair| pair[0].program().len())
    }

    fn empty_lane(&self) -> Lane {
        let binding = self.ledger.edit().binding();
        Lane {
            source: binding.source_id().as_str().into(),
            sha256: binding.sha256().to_hex(),
            snapshot_sha256: self.snapshot.to_hex(),
            analysis_id: self.analysis_id.to_hex(),
            frames: binding.frame_count(),
            sample_rate: binding.clock().rate().hz(),
            clock_id: binding.clock().id(),
            quiet: self.quiet.clone(),
            clips: vec![],
            crossfades: BTreeMap::new(),
        }
    }

    fn cut_clips(&self, parts: &mut BTreeMap<String, Vec<Clip>>) -> io::Result<()> {
        let bodies = self.ir.as_ref().map(|ir| {
            let mut bodies: Vec<_> = ir
                .items()
                .iter()
                .enumerate()
                .filter_map(|(index, item)| Some((index, item.voice()?)))
                .collect();
            bodies.sort_by_key(|(_, body)| body.source().start().value());
            (ir, bodies)
        });
        let audible = self
            .edges
            .as_ref()
            .map(|[measured, quiet, _]| measured.difference(quiet).map(|sound| (measured, sound)))
            .transpose()
            .map_err(invalid)?;
        for allocation in self.ledger.allocations() {
            let id = allocation.utterance_id.as_str();
            let clips = parts.entry(id.into()).or_default();
            let allocated = [
                allocation.source.start().value(),
                allocation.source.end().value(),
            ];
            let pieces = match &bodies {
                Some((ir, bodies)) => {
                    let first =
                        bodies.partition_point(|(_, c)| c.source().end().value() <= allocated[0]);
                    bodies[first..]
                        .iter()
                        .take_while(|(_, c)| c.source().start().value() < allocated[1])
                        .filter_map(|&(index, body)| {
                            let retained =
                                [body.source().start().value(), body.source().end().value()];
                            let piece = intersection(allocated, retained)?;
                            Some((piece, PlannedEdges::new(ir, index, body, piece)))
                        })
                        .collect()
                }
                None => vec![(allocated, PlannedEdges::default())],
            };
            for (source, edges) in pieces {
                let start = match clips.last() {
                    Some(last) => add(last.program[1], edges.pause_before)?,
                    None => 0,
                };
                let acoustic = audible
                    .as_ref()
                    .filter(|(measured, _)| intersecting(measured.spans(), source).next().is_some())
                    .map(|(_, sound)| intersecting(sound.spans(), source).collect());
                clips.push(Clip {
                    speech: self
                        .speech
                        .get(id)
                        .into_iter()
                        .flatten()
                        .filter_map(|&range| intersection(range, source))
                        .collect(),
                    acoustic,
                    fade_in: edges.fade_in,
                    fade_out: edges.fade_out,
                    segment: allocation.segment.as_str().into(),
                    utterance_id: id.into(),
                    block_id: String::new(),
                    role: ClipRole::Lead,
                    source,
                    program: [start, add(start, source[1] - source[0])?],
                });
            }
        }
        Ok(())
    }
}

impl Timeline {
    pub fn plan(
        script: &Script,
        inputs: &BTreeMap<String, LaneInput<'_>>,
        rate: u32,
        spacing: &BTreeMap<String, [i64; 2]>,
        fade: &FadeParams,
    ) -> io::Result<Self> {
        let slots = script.voice_slots()?;
        if rate == 0 || inputs.is_empty() || slots.keys().ne(inputs.keys()) {
            return Err(invalid("timeline voice set mismatch"));
        }
        let mut timeline = Self {
            schema: SCHEMA.into(),
            program_clock: rate,
            projected_lines: script
                .dialogue()
                .map(|(line, _)| (line.line_number, line.id.clone()))
                .collect(),
            program_frames: 0,
            lanes: BTreeMap::new(),
            blocks: BTreeMap::new(),
            se_anchors: BTreeMap::new(),
            pans: BTreeMap::new(),
            se: vec![],
            spacing_blocks: vec![],
        };
        let mut parts = BTreeMap::new();
        for (speaker, input) in inputs {
            let binding = input.ledger.edit().binding();
            if binding.voice().speaker.as_ref().map(|s| s.as_str()) != Some(speaker)
                || binding.clock().rate().hz() != rate
            {
                return Err(invalid("voice lane clock or speaker mismatch"));
            }
            timeline.lanes.insert(speaker.clone(), input.empty_lane());
            timeline.pans.extend(
                input
                    .ledger
                    .pans()
                    .iter()
                    .map(|(cue, pan)| (cue.as_str().to_owned(), pan.value())),
            );
            input.cut_clips(&mut parts)?;
        }
        let parts = parts
            .into_iter()
            .map(|(id, clips)| {
                let utterance = Utterance::from_clips(&id, clips)?;
                Ok((id, utterance))
            })
            .collect::<io::Result<_>>()?;
        let gaps = place_blocks(&mut timeline, script, inputs, parts, spacing, fade)?;
        for (speaker, lane) in &mut timeline.lanes {
            lane.apply_fades(&inputs[speaker], rate, fade)?;
        }
        timeline.open_gaps(script, inputs, gaps)?;
        for (id, [lead, _]) in spacing {
            let point = timeline
                .se_anchors
                .get_mut(id)
                .ok_or_else(|| invalid("missing standalone SE anchor"))?;
            *point = add(*point, *lead)?;
        }
        Ok(timeline)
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
    };
    use serde_json::json;

    #[test]
    fn plan_applies_custom_edge_and_overlap_fades() {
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

        let default_tl = Timeline::plan(
            &script,
            &inputs,
            rate,
            &BTreeMap::new(),
            &FadeParams::default(),
        )
        .expect("default plan");
        let custom_fade = FadeParams {
            cut_in_ms: 20.0,
            cut_out_ms: 30.0,
            sounding_crossfade_ms: 15.0,
            ..FadeParams::default()
        };
        let custom_tl = Timeline::plan(&script, &inputs, rate, &BTreeMap::new(), &custom_fade)
            .expect("custom plan");

        assert_eq!(default_tl.lanes["a"].clips[0].fade_in, 2_304);
        assert_eq!(default_tl.lanes["a"].clips[0].fade_out, 3_264);
        assert_eq!(custom_tl.lanes["a"].clips[0].fade_in, 960);
        assert_eq!(custom_tl.lanes["a"].clips[0].fade_out, 1_440);

        let default_b_start = default_tl.lanes["b"].clips[0].program[0];
        let custom_b_start = custom_tl.lanes["b"].clips[0].program[0];
        assert_eq!(default_b_start - custom_b_start, 720 - 336);
    }
}
