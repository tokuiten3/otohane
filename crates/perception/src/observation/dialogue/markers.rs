use super::{
    plan_error, point_span, DialogueAnalysis, DialogueInput, DialogueMarkers, MarkerMatch,
    MarkerRelation,
};
use crate::Result;
use otohane_plan::interval::DisjointSpans;
use otohane_plan::observation::{
    AsrPositionEvidence, AsrTranscript, Observation, ObservationState, ObservationValue,
};
use otohane_plan::time::Source;
use std::collections::{BTreeMap, BTreeSet};

pub(super) fn compare_marker(
    input: &DialogueInput<'_>,
    output: &DialogueAnalysis,
    measured: &DisjointSpans<Source>,
    transcript: Option<&AsrTranscript>,
) -> Result<DialogueMarkers> {
    let Some(ObservationState::Observed(ObservationValue::Marker(marker))) =
        input.marker.map(Observation::state)
    else {
        return Ok(DialogueMarkers::Unavailable);
    };
    let first_speech = transcript
        .into_iter()
        .flat_map(|t| &t.segments)
        .find(|s| s.position == AsrPositionEvidence::ProviderVerified)
        .map(|s| s.range.start().value());
    let mut first_by_line = BTreeMap::new();
    let mut restart_edges = Vec::new();
    for read in &output.reads {
        let first = first_by_line
            .entry(&read.dialogue_id)
            .or_insert(read.coarse);
        if first.end().value() <= read.coarse.start().value() {
            if let (Some(lexical), Some(retained)) = (read.lexical, read.retained) {
                restart_edges.push((lexical.start(), retained));
            }
        }
    }
    for split in &output.restarts {
        let alignment = output
            .alignments
            .iter()
            .find(|o| o.id() == &split.alignment_id)
            .expect("checked restart alignment");
        if let ObservationState::Observed(ObservationValue::CtcAlignment(aligned)) =
            alignment.state()
        {
            if let Some(token) = aligned
                .tokens
                .iter()
                .find(|t| t.range.start().value() >= split.restart_source.start().value())
            {
                restart_edges.push((token.range.start(), split.restart_source));
            }
        }
    }
    let mut matches = Vec::new();
    for &pulse in &marker.pulses {
        let measured_pulse = measured.contains(pulse.range).map_err(plan_error)?;
        let mut matching = restart_edges
            .iter()
            .filter(|(edge, retained)| {
                retained.contains_point(pulse.at).unwrap_or(false)
                    && point_span(input.audible, edge.value())
                        .is_some_and(|r| r.contains_point(pulse.at).unwrap_or(false))
            })
            .map(|(edge, _)| edge.value());
        let edge = matching.next();
        let unique = edge.filter(|edge| matching.all(|other| other == *edge));
        let sounding = input.audible.intersects(pulse.range).map_err(plan_error)?;
        let (relation, restart_at) = match (measured_pulse, unique) {
            (false, _) => (MarkerRelation::Unmeasured, None),
            (true, Some(at)) => (MarkerRelation::CorroboratedRestart, Some(at)),
            (true, None)
                if !sounding
                    && first_speech.is_some_and(|start| pulse.range.end().value() <= start) =>
            {
                (MarkerRelation::PossibleSlate, None)
            }
            (true, None) => (MarkerRelation::Uncorroborated, None),
        };
        matches.push(MarkerMatch {
            pulse,
            relation,
            restart_at,
        });
    }
    let mut counts = BTreeMap::new();
    for matched in &matches {
        if let Some(at) = matched.restart_at {
            counts
                .entry(at)
                .or_insert_with(BTreeSet::new)
                .insert(matched.pulse.at.value());
        }
    }
    for matched in &mut matches {
        if matched.restart_at.is_some_and(|at| counts[&at].len() > 1) {
            matched.relation = MarkerRelation::Uncorroborated;
            matched.restart_at = None;
        }
    }
    Ok(DialogueMarkers::Observed(matches))
}
