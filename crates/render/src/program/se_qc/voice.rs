use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_dsp::loudness::LoudnessBlock;
use otohane_plan::{
    interval::DisjointSpans,
    se::{Playback, SePlacement},
    snapshot::InputSnapshot,
    timeline::TimelineIr,
};

use super::{invalid, levels, range, Bus, MeasurementWindows, HOP, OUTPUT_RATE, WINDOW};
use crate::dialogue_qc::DialogueEvidence;

// Match the floor quantile and headroom for present sound in the gap
// detector. Here the floor comes from retained non-speech voice PCM.
const FLOOR_HEADROOM_DB: f64 = 18.0;
const LOCAL_RADIUS: i64 = 5 * OUTPUT_RATE as i64;
const TRANSITION_MARGIN: i64 = 8 * HOP;

pub(super) struct VoiceActivity {
    speech: Vec<(i64, i64)>,
    threshold_power: f64,
    blocks: Vec<LoudnessBlock>,
    short: BTreeMap<[i64; 2], LoudnessBlock>,
    activity_spans: Vec<(i64, i64)>,
    active: Vec<([i64; 2], f64)>,
    pub reference_lufs: Option<f64>,
}

impl VoiceActivity {
    pub fn new(
        snapshot: &InputSnapshot,
        ir: &TimelineIr,
        bus: Bus,
        evidence: Option<&DialogueEvidence<'_>>,
    ) -> io::Result<Self> {
        let retained: Vec<_> = ir
            .items()
            .iter()
            .filter_map(|item| item.voice())
            .map(|clip| (clip.program().start().value(), clip.program().end().value()))
            .collect();
        let mut speech = retained.clone();
        if let Some(evidence) = evidence {
            if evidence.snapshot_sha256 != snapshot.identity()
                || evidence.vocal.clock() != snapshot.bundle().clock()
            {
                return Err(invalid("SE speech evidence belongs to a different source"));
            }
            speech = crate::types::retained_program_spans(ir, evidence.vocal).map_err(invalid)?;
        }
        let short_program = bus
            .level
            .blocks
            .is_empty()
            .then(|| bus.event([0, ir.length()]))
            .transpose()?;
        let blocks = if short_program.is_some() {
            short_program.as_slice()
        } else {
            &bus.level.blocks
        };
        let reference_lufs = levels::voice_reference(blocks);
        let mut quiet: Vec<_> = bus
            .level
            .blocks
            .iter()
            .filter_map(|block| {
                let span = bus.span(block);
                (block.weighted_energy > 0.0
                    && overlaps(&retained, window_core(span))
                    && !overlaps(&speech, span))
                .then_some(block.weighted_energy)
            })
            .collect();
        quiet.sort_by(f64::total_cmp);
        let threshold_power = quiet.get(quiet.len().saturating_sub(1) / 10).map_or_else(
            || reference_lufs.map_or(0.0, |voice| levels::power(voice - FLOOR_HEADROOM_DB)),
            |floor| floor * 10_f64.powf(FLOOR_HEADROOM_DB / 10.0),
        );
        let mut short = BTreeMap::new();
        for placement in ir.se() {
            let span = range(placement);
            if MeasurementWindows::new(span, ir.length()).event {
                short.insert(span, bus.event(span)?);
            }
        }
        let activity_spans = if let Some(evidence) = evidence {
            let uncovered =
                DisjointSpans::new(snapshot.bundle().clock(), vec![snapshot.bundle().extent()])
                    .and_then(|extent| extent.difference(evidence.coverage))
                    .map_err(invalid)?;
            let candidates = evidence
                .vocal
                .union(evidence.nonlexical)
                .and_then(|spans| spans.union(&uncovered))
                .map_err(invalid)?;
            crate::types::retained_program_spans(ir, &candidates).map_err(invalid)?
        } else {
            retained
        };
        // A fixed floor preserves quiet performance near louder scenes.
        let floor = levels::power(levels::ACTIVE_FLOOR_LUFS);
        let active = blocks
            .iter()
            .filter_map(|block| {
                let span = bus.span(block);
                let core = if short_program.is_some() {
                    span
                } else {
                    window_core(span)
                };
                (block.weighted_energy > floor && overlaps(&activity_spans, core))
                    .then_some((core, block.weighted_energy))
            })
            .collect();
        Ok(Self {
            speech,
            threshold_power,
            blocks: bus.level.blocks,
            short,
            activity_spans,
            active,
            reference_lufs,
        })
    }

    pub fn at(&self, span: [i64; 2], event: bool) -> io::Result<Option<f64>> {
        let block = if event {
            self.short.get(&span)
        } else {
            self.blocks.get((span[0] / HOP) as usize)
        }
        .ok_or_else(|| invalid("SE and voice measurement windows differ"))?;
        let core = if event { span } else { window_core(span) };
        Ok(
            (block.weighted_energy > self.threshold_power && overlaps(&self.speech, core))
                .then_some(block.weighted_energy),
        )
    }

    pub fn local_lufs(&self, span: [i64; 2]) -> Option<f64> {
        let from = span[0].saturating_sub(LOCAL_RADIUS);
        let to = span[1].saturating_add(LOCAL_RADIUS);
        let first = self.active.partition_point(|&([_, end], _)| end <= from);
        let nearby = self.active[first..]
            .iter()
            .take_while(|(core, _)| core[0] < to)
            .map(|&(_, energy)| energy);
        levels::active_lufs(nearby).or_else(|| {
            self.short
                .get(&span)
                .filter(|_| overlaps(&self.activity_spans, span))
                .and_then(|block| levels::active_lufs([block.weighted_energy]))
        })
    }

    fn transition_in_silence(&self, frame: i64) -> bool {
        let from = frame.saturating_sub(TRANSITION_MARGIN);
        let to = frame.saturating_add(TRANSITION_MARGIN);
        let first = self.active.partition_point(|&([_, end], _)| end < from);
        self.active
            .get(first)
            .is_none_or(|&([start, _], _)| start > to)
    }

    pub fn silent_transitions(&self, placements: &[SePlacement]) -> Vec<Vec<String>> {
        let repeat = placements
            .iter()
            .enumerate()
            .filter(|(_, placement)| placement.playback() == Playback::Repeat);
        let starts: BTreeSet<_> = repeat
            .clone()
            .map(|(_, placement)| (range(placement)[0], placement.fade_in_frames()))
            .collect();
        let mut edges = BTreeMap::<i64, Vec<(usize, &str)>>::new();
        for (index, placement) in repeat {
            let [start, end] = range(placement);
            let fade = placement.fade_out_frames();
            let switch = end - fade;
            let stop = if fade > 0 && starts.contains(&(switch, fade)) {
                switch
            } else {
                end
            };
            edges.entry(start).or_default().push((index, "開始"));
            edges.entry(stop).or_default().push((index, "停止"));
        }
        let mut reasons = vec![Vec::new(); placements.len()];
        for (frame, edges) in edges {
            if self.transition_in_silence(frame) {
                let (owner, _) = edges[0];
                let details = edges
                    .iter()
                    .map(|&(index, kind)| format!("{kind} {}", placements[index].id().as_str()))
                    .collect::<Vec<_>>()
                    .join(" / ");
                let seconds = frame as f64 / f64::from(OUTPUT_RATE);
                reasons[owner].push(format!("{seconds:.3} 秒 {details}"));
            }
        }
        reasons
    }
}

fn window_core([start, end]: [i64; 2]) -> [i64; 2] {
    [start + WINDOW / 4, end - WINDOW / 4]
}

fn overlaps(spans: &[(i64, i64)], [start, end]: [i64; 2]) -> bool {
    spans
        .get(spans.partition_point(|&(_, right)| right <= start))
        .is_some_and(|&(left, _)| left < end)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nearby_voice_keeps_quiet_performance_and_applies_the_transition_margin() {
        let span = [80 * HOP, 81 * HOP];
        let window = |core, lufs| (core, levels::power(lufs));
        let voice = VoiceActivity {
            speech: vec![],
            threshold_power: levels::power(-28.0),
            blocks: vec![],
            short: BTreeMap::new(),
            activity_spans: vec![],
            active: vec![
                window([0, 2 * HOP], -10.0),
                window([69 * HOP, 71 * HOP], -54.0),
                window([100 * HOP, 102 * HOP], -54.0),
            ],
            reference_lufs: Some(-10.0),
        };
        assert_eq!(voice.local_lufs(span), Some(-54.0));
        assert_eq!(voice.local_lufs([200 * HOP, 201 * HOP]), None);
        assert!(voice.transition_in_silence(span[0]));
        assert!(!voice.transition_in_silence(79 * HOP));
        assert!(!voice.transition_in_silence(92 * HOP));
        assert!(voice.transition_in_silence(92 * HOP - 1));
    }
}
