use crate::commands::util::InvalidResultExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::{script::LineKind, work::PreparedTrack};
use otohane_perception::dialogue::{
    align_with_retakes,
    kana::{fold_text, normalized_distance},
    text_alignment::{ScriptLine, Utterance, REPEAT_MAX_DISTANCE},
};
use otohane_plan::observation::{
    AsrPositionEvidence, Observation, ObservationState, ObservationValue,
};

use super::{invalid, CoarseAlignment, RecordedDialogue};

pub(in crate::pass) fn aligned_positions(
    track: &PreparedTrack,
    asr: &Observation,
    local: Option<&RecordedDialogue>,
) -> io::Result<CoarseAlignment> {
    if asr.snapshot_id() != track.snapshot.identity()
        || track.script.sha256 != track.snapshot.script().to_hex()
    {
        return Err(invalid(
            "dialogue alignment requires ASR and script from the same snapshot",
        ));
    }
    let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
        return Ok(CoarseAlignment::default());
    };
    let script: Vec<_> = track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some(ScriptLine {
                node_id: line.id.clone(),
                text,
            }),
            _ => None,
        })
        .collect();
    let ids: Vec<_> = (0..transcript.segments.len())
        .map(|index| index.to_string())
        .collect();
    let utterances: Vec<_> = transcript
        .segments
        .iter()
        .zip(&ids)
        .map(|(segment, id)| Utterance {
            observation_id: id,
            start_frame: segment.range.start().value(),
            end_frame: segment.range.end().value(),
            text: &segment.text,
        })
        .collect();
    let aligned = align_with_retakes(&script, &utterances, &track.project);
    let repeats: BTreeSet<_> = aligned
        .repeated_matches
        .iter()
        .map(|item| item.script_node_id.as_str())
        .collect();
    let mut lines = BTreeMap::new();
    let mut ambiguous = BTreeSet::new();
    for (observation_id, script_node_id) in aligned.bindings {
        let index: usize = observation_id.parse().or_invalid()?;
        transcript
            .segments
            .get(index)
            .ok_or_else(|| invalid("dialogue alignment returned an unknown ASR segment"))?;
        if repeats.contains(script_node_id.as_str()) {
            continue;
        }
        if let Some(previous) = lines.insert(index, script_node_id.clone()) {
            if previous != script_node_id {
                ambiguous.insert(index);
            }
        }
    }
    lines.retain(|index, _| !ambiguous.contains(index));
    let positions: BTreeMap<_, _> = lines
        .iter()
        .filter(|(&index, _)| {
            transcript.segments[index].position == AsrPositionEvidence::ProviderVerified
        })
        .map(|(&index, line)| (index, line.clone()))
        .collect();
    let mut occurrences: BTreeMap<String, Vec<Vec<usize>>> = BTreeMap::new();
    for (index, line) in &positions {
        let groups = occurrences
            .entry(line.clone())
            .or_insert_with(|| vec![Vec::new()]);
        groups[0].push(*index);
    }
    let repeated: BTreeSet<usize> = aligned
        .repeated_matches
        .iter()
        .flat_map(|item| item.occurrence_observation_ids.iter().flatten())
        .filter_map(|id| id.parse().ok())
        .collect();
    for item in aligned.repeated_matches {
        let parsed = item
            .occurrence_observation_ids
            .into_iter()
            .map(|group| {
                group
                    .into_iter()
                    .map(|id| {
                        let index = id.parse::<usize>().or_invalid()?;
                        utterances.get(index).ok_or_else(|| {
                            invalid("take alignment returned an unknown ASR segment")
                        })?;
                        Ok(index)
                    })
                    .collect::<io::Result<Vec<_>>>()
            })
            .collect::<io::Result<Vec<_>>>()?;
        if parsed.len() >= 2 {
            occurrences.insert(item.script_node_id, parsed);
        }
    }
    let texts: BTreeMap<_, _> = script
        .iter()
        .map(|line| (line.node_id.as_str(), line.text))
        .collect();
    let bound: Vec<_> = lines.keys().copied().collect();
    for (index, segment) in transcript.segments.iter().enumerate() {
        if lines.contains_key(&index)
            || repeated.contains(&index)
            || segment.position != AsrPositionEvidence::ProviderVerified
        {
            continue;
        }
        let after = bound.partition_point(|&other| other < index);
        let next_line = bound.get(after).map(|other| &lines[other]);
        let romanization = |at: usize| {
            local
                .and_then(|local| local.segment_words.get(&at))
                .map(|words| {
                    words
                        .iter()
                        .map(|word| word.romanization.as_str())
                        .collect::<String>()
                })
        };
        let next_reading = bound.get(after).map(|&at| {
            romanization(at).unwrap_or_else(|| fold_text(&transcript.segments[at].text))
        });
        let neighbours = [after.checked_sub(1), Some(after)]
            .into_iter()
            .flatten()
            .filter_map(|at| bound.get(at))
            .map(|other| &lines[other]);
        let g2p = romanization(index);
        let read = g2p.clone().unwrap_or_else(|| fold_text(&segment.text));
        let retake = neighbours
            .map(|line| {
                let line_read = match (
                    &g2p,
                    local.and_then(|local| local.line_romanizations.get(line)),
                ) {
                    (Some(_), Some(reading)) => reading.clone(),
                    _ => fold_text(texts[line.as_str()]),
                };
                let mut distance = normalized_distance(&read, &line_read);
                if next_line == Some(line)
                    && next_reading.as_ref().is_some_and(|next| {
                        let start: String = next.chars().take(read.chars().count()).collect();
                        normalized_distance(&read, &start) <= REPEAT_MAX_DISTANCE
                    })
                {
                    let opening: String = line_read.chars().take(read.chars().count()).collect();
                    distance = distance.min(normalized_distance(&read, &opening));
                }
                (distance, line)
            })
            .filter(|(distance, _)| *distance <= REPEAT_MAX_DISTANCE)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some(groups) = retake.and_then(|(_, line)| occurrences.get_mut(line)) {
            groups.push(vec![index]);
        }
    }
    Ok(CoarseAlignment {
        positions,
        lines,
        occurrences,
        pickup_segments: Vec::new(),
    })
}
