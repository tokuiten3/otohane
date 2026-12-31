use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::{script::LineKind, work::PreparedTrack};
use otohane_perception::dialogue::{
    kana::kana_axes,
    performed_sound::{classify_sound, SoundKind},
    retake::is_pure_retake_cue,
    text_alignment::{observed_text_distance, REPEAT_MAX_DISTANCE},
};
use otohane_perception::observation::dialogue::DialogueSourceRange;
use otohane_plan::observation::{
    AsrPositionEvidence, AsrTranscript, Observation, ObservationState, ObservationValue,
};
use serde::Serialize;

use super::CoarseAlignment;
use crate::util::invalid;

fn segment_start(transcript: &AsrTranscript, index: usize) -> i64 {
    transcript.segments[index].range.start().value()
}

fn segment_end(transcript: &AsrTranscript, index: usize) -> i64 {
    transcript.segments[index].range.end().value()
}

fn group_start(transcript: &AsrTranscript, group: &[usize]) -> i64 {
    group
        .iter()
        .map(|&index| segment_start(transcript, index))
        .min()
        .unwrap_or(i64::MAX)
}

fn group_end(transcript: &AsrTranscript, group: &[usize]) -> i64 {
    group
        .iter()
        .map(|&index| segment_end(transcript, index))
        .max()
        .unwrap_or(i64::MIN)
}

fn group_text(transcript: &AsrTranscript, group: &[usize]) -> String {
    let mut members = group.to_vec();
    members.sort_unstable();
    members
        .iter()
        .map(|&index| transcript.segments[index].text.as_str())
        .collect()
}

fn wholly_verified(transcript: &AsrTranscript, group: &[usize]) -> bool {
    group.iter().all(|&index| {
        let segment = &transcript.segments[index];
        segment.position == AsrPositionEvidence::ProviderVerified
            && transcript.coverage.contains(segment.range).unwrap_or(false)
    })
}

fn overlaps_other(transcript: &AsrTranscript, index: usize) -> bool {
    transcript
        .segments
        .iter()
        .enumerate()
        .any(|(other, segment)| {
            other != index
                && segment_start(transcript, index) < segment.range.end().value()
                && segment.range.start().value() < segment_end(transcript, index)
        })
}

fn lexical_segment(
    transcript: &AsrTranscript,
    index: usize,
    project_config: &ProjectConfig,
) -> bool {
    classify_sound(&transcript.segments[index].text, project_config) == SoundKind::Words
        && !is_pure_retake_cue(&transcript.segments[index].text, project_config)
}

fn exact_main<'a>(
    coarse: &'a CoarseAlignment,
    transcript: &AsrTranscript,
    line: &str,
    text: &str,
    before_end: Option<i64>,
) -> Option<&'a [usize]> {
    let target = kana_axes(text).surface;
    coarse
        .occurrences
        .get(line)?
        .iter()
        .filter(|group| {
            wholly_verified(transcript, group.as_slice())
                && before_end.is_none_or(|end| group_end(transcript, group.as_slice()) <= end)
                && kana_axes(&group_text(transcript, group.as_slice())).surface == target
        })
        .min_by_key(|group| group_start(transcript, group.as_slice()))
        .map(Vec::as_slice)
}

fn recover_body(
    coarse: &CoarseAlignment,
    transcript: &AsrTranscript,
    script: &[(&str, &str)],
    line: &str,
    before_end: i64,
    claimed: &BTreeSet<usize>,
    project_config: &ProjectConfig,
) -> Option<usize> {
    let at = script.iter().position(|&(id, _)| id == line)?;
    let &(prior_id, prior_text) = script.get(at.checked_sub(1)?)?;
    let &(next_id, next_text) = script.get(at + 1)?;
    let prior = exact_main(coarse, transcript, prior_id, prior_text, Some(before_end))?;
    let next = exact_main(coarse, transcript, next_id, next_text, Some(before_end))?;
    let mut between = (0..transcript.segments.len()).filter(|&index| {
        wholly_verified(transcript, &[index])
            && !claimed.contains(&index)
            && segment_start(transcript, index) >= group_end(transcript, prior)
            && segment_end(transcript, index) <= group_start(transcript, next)
            && lexical_segment(transcript, index, project_config)
            && !overlaps_other(transcript, index)
    });
    let only = between.next()?;
    between.next().is_none().then_some(only)
}

#[derive(Serialize)]
pub(in crate::pass) struct TailPickupDiscovery<'a> {
    schema: &'static str,
    asr_observation_id: &'a str,
    body_end_source_frame: i64,
    matches: Vec<TailPickup<'a>>,
}

impl TailPickupDiscovery<'_> {
    pub(in crate::pass) fn bind(
        &self,
        track: &PreparedTrack,
        transcript: &AsrTranscript,
        coarse: &mut CoarseAlignment,
    ) {
        let script: Vec<_> = track
            .script
            .lines
            .iter()
            .filter_map(|line| match &line.kind {
                LineKind::Dialogue(text) => Some((line.id.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        let mut claimed: BTreeSet<_> = coarse
            .lines
            .keys()
            .copied()
            .chain(coarse.occurrences.values().flatten().flatten().copied())
            .collect();
        for pickup in &self.matches {
            let index = pickup.asr_index;
            let line = pickup.dialogue_id;
            if coarse.lines.get(&index).is_some_and(|bound| bound != line)
                || coarse.occurrences.iter().any(|(owner, groups)| {
                    groups.iter().any(|group| {
                        group.contains(&index) && (owner != line || group.as_slice() != [index])
                    })
                })
            {
                continue;
            }

            let before_end = self.body_end_source_frame;
            let has_body = coarse.occurrences.get(line).is_some_and(|groups| {
                groups
                    .iter()
                    .any(|group| group_end(transcript, group) <= before_end)
            });
            if !has_body {
                if let Some(body) = recover_body(
                    coarse,
                    transcript,
                    &script,
                    line,
                    before_end,
                    &claimed,
                    &track.project,
                ) {
                    coarse
                        .occurrences
                        .entry(line.to_owned())
                        .or_default()
                        .push(vec![body]);
                    claimed.insert(body);
                    coarse.lines.insert(body, line.to_owned());
                    coarse.positions.insert(body, line.to_owned());
                }
            }

            let groups = coarse.occurrences.entry(line.to_owned()).or_default();
            if !groups.iter().any(|group| group.as_slice() == [index]) {
                groups.push(vec![index]);
            }
            groups.sort_by_key(|group| (group_start(transcript, group), group.first().copied()));
            claimed.insert(index);
            coarse.lines.insert(index, line.to_owned());
            coarse.positions.remove(&index);
            coarse.pickup_segments.push(index);
        }
    }

    pub(super) fn source_ranges(&self, asr: &Observation) -> io::Result<Vec<DialogueSourceRange>> {
        let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
            return Err(invalid("tail pickup range requires its observed ASR"));
        };
        self.matches
            .iter()
            .map(|pickup| {
                let segment = transcript
                    .segments
                    .get(pickup.asr_index)
                    .ok_or_else(|| invalid("tail pickup refers to an unknown ASR segment"))?;
                Ok(DialogueSourceRange {
                    asr_index: Some(pickup.asr_index),
                    text: Some(0..segment.text.chars().count()),
                    range: segment.range,
                    dialogue_id: Some(pickup.dialogue_id.to_owned()),
                    lexical: None,
                    pickup: true,
                })
            })
            .collect()
    }
}

#[derive(Serialize)]
struct TailPickup<'a> {
    dialogue_id: &'a str,
    script_line_number: usize,
    asr_index: usize,
    source_frames: [i64; 2],
    text_distance: f64,
    consecutive_dialogue_lines: usize,
}

struct MatchEvidence {
    distance: f64,
    context: usize,
}

fn add_context<'a>(
    rows: impl Iterator<Item = &'a mut BTreeMap<usize, MatchEvidence>>,
    neighbor: impl Fn(usize) -> Option<usize>,
) {
    let mut adjacent_counts = BTreeMap::new();
    for row in rows {
        adjacent_counts = row
            .iter_mut()
            .map(|(&line, evidence)| {
                let count = neighbor(line)
                    .and_then(|line| adjacent_counts.get(&line).copied())
                    .unwrap_or(0);
                evidence.context += count;
                (line, count + 1)
            })
            .collect();
    }
}

pub(in crate::pass) fn discover_tail_pickups<'a>(
    track: &'a PreparedTrack,
    asr_observation_id: &'a str,
    transcript: &AsrTranscript,
    coarse: &CoarseAlignment,
) -> Option<TailPickupDiscovery<'a>> {
    let script: Vec<_> = track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text)
                if classify_sound(text, &track.project) == SoundKind::Words =>
            {
                Some((line, text.as_str()))
            }
            _ => None,
        })
        .collect();
    let (last, earlier) = script.split_last()?;
    let (last_line, last_text) = *last;
    let final_group = coarse
        .occurrences
        .get(&last_line.id)?
        .iter()
        .filter(|group| {
            wholly_verified(transcript, group)
                && observed_text_distance(last_text, &group_text(transcript, group))
                    <= REPEAT_MAX_DISTANCE
        })
        .min_by_key(|group| group_start(transcript, group))?;
    let body_end = group_end(transcript, final_group);
    let mut segments: Vec<_> = (0..transcript.segments.len())
        .filter(|&index| {
            segment_start(transcript, index) >= body_end
                && wholly_verified(transcript, &[index])
                && lexical_segment(transcript, index, &track.project)
                && !overlaps_other(transcript, index)
        })
        .collect();
    segments.sort_unstable_by_key(|&index| segment_start(transcript, index));
    let mut rows: Vec<BTreeMap<usize, MatchEvidence>> = segments
        .iter()
        .map(|&index| {
            earlier
                .iter()
                .enumerate()
                .filter_map(|(line, &(_, text))| {
                    let distance = observed_text_distance(text, &transcript.segments[index].text);
                    (distance <= REPEAT_MAX_DISTANCE).then_some((
                        line,
                        MatchEvidence {
                            distance,
                            context: 1,
                        },
                    ))
                })
                .collect()
        })
        .collect();

    add_context(rows.iter_mut(), |line| line.checked_sub(1));
    add_context(rows.iter_mut().rev(), |line| line.checked_add(1));
    let matches = segments
        .into_iter()
        .zip(rows)
        .filter_map(|(asr_index, row)| {
            let context = row.values().map(|evidence| evidence.context).max()?;
            let mut best = row
                .into_iter()
                .filter(|(_, evidence)| evidence.context == context);
            let (line, evidence) = best.next()?;
            if best.next().is_some() {
                return None;
            }
            let (line, _) = earlier[line];
            Some(TailPickup {
                dialogue_id: &line.id,
                script_line_number: line.line_number,
                asr_index,
                source_frames: [
                    segment_start(transcript, asr_index),
                    segment_end(transcript, asr_index),
                ],
                text_distance: evidence.distance,
                consecutive_dialogue_lines: context,
            })
        })
        .collect();
    Some(TailPickupDiscovery {
        schema: "otohane.tail-pickups.v1",
        asr_observation_id,
        body_end_source_frame: body_end,
        matches,
    })
}
