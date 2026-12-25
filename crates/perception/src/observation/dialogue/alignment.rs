use super::{align_ctc, plan_error, DialogueInput, RestartTarget};
use crate::{Error, Result};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{
    AsrPositionEvidence, AsrTranscript, CtcEmissions, CtcToken, Observation, ObservationState,
    ObservationValue, ASR_MIN_CTC_SCORE,
};
use otohane_plan::restart::{self, RestartSplit, WordTimingInput};
use otohane_plan::time::Source;

pub(super) fn local_alignment(
    input: &DialogueInput<'_>,
    alignments: &mut Vec<Observation>,
    id: String,
    range: SourceRange,
    labels: &[&str],
    outer_wildcards: bool,
) -> Result<(Option<usize>, Option<SourceRange>)> {
    let Some(emission) = input.emissions else {
        return Ok((None, None));
    };
    if !ctc_labels_supported(emission, range, labels)? {
        return Ok((None, None));
    }
    let wrapped;
    let target = if outer_wildcards {
        wrapped = crate::observation::line_reading::with_wildcards(labels);
        &wrapped
    } else {
        labels
    };
    let aligned = align_ctc(input.snapshot, emission, id, range, target)?;
    let lexical = match (aligned.state(), emission.state()) {
        (
            ObservationState::Observed(ObservationValue::CtcAlignment(value)),
            ObservationState::Observed(ObservationValue::CtcEmissions(emissions)),
        ) => lexical_range(&value.tokens, emissions)?,
        _ => None,
    };
    let index = alignments.len();
    alignments.push(aligned);
    Ok((Some(index), lexical))
}

pub(in crate::observation) fn ctc_labels_supported(
    emission: &Observation,
    range: SourceRange,
    labels: &[&str],
) -> Result<bool> {
    if labels.is_empty()
        || !emission
            .subject()
            .range
            .contains(range)
            .map_err(plan_error)?
    {
        return Ok(false);
    }
    if let ObservationState::Observed(ObservationValue::CtcEmissions(value)) = emission.state() {
        if labels.iter().any(|label| {
            *label == "*"
                || !value
                    .labels
                    .iter()
                    .enumerate()
                    .any(|(i, v)| i != value.blank_index && v == *label)
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn lexical_range(
    tokens: &[CtcToken],
    emissions: &CtcEmissions,
) -> Result<Option<SourceRange>> {
    Ok(
        crate::observation::line_reading::lexical_score(tokens, emissions, ASR_MIN_CTC_SCORE)?
            .filter(|score| score.mean_probability >= ASR_MIN_CTC_SCORE)
            .map(|score| score.range),
    )
}

pub(super) fn refine_restart(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    target: &RestartTarget<'_>,
    index: usize,
    veto: &DisjointSpans<Source>,
    measured: &DisjointSpans<Source>,
    alignments: &mut Vec<Observation>,
) -> Result<Option<RestartSplit>> {
    let segment = transcript
        .segments
        .get(target.segment)
        .filter(|s| s.position == AsrPositionEvidence::ProviderVerified)
        .ok_or_else(|| Error::value("restart target needs position-verified ASR"))?;
    if target.words.iter().any(|w| w.labels.is_empty()) {
        return Ok(None);
    }
    let labels: Vec<_> = target
        .words
        .iter()
        .flat_map(|word| word.labels.iter().copied())
        .collect();
    let (Some(alignment), Some(_)) = local_alignment(
        input,
        alignments,
        format!("restart-ctc-{index}"),
        segment.range,
        &labels,
        false,
    )?
    else {
        return Ok(None);
    };
    let observation = &alignments[alignment];
    let (ObservationState::Observed(ObservationValue::CtcAlignment(aligned)), Some((_, emissions))) =
        (observation.state(), input.emission_data())
    else {
        return Ok(None);
    };
    let mut words = Vec::with_capacity(target.words.len());
    let mut offset = 0;
    for word in target.words {
        let end = offset + word.labels.len();
        let tokens = &aligned.tokens[offset..end];
        let source = lexical_range(tokens, emissions)?;
        if source.is_none() {
            return Ok(None);
        }
        words.push(WordTimingInput {
            text: word.text.clone(),
            source,
            pronunciation: word.pronunciation,
        });
        offset = end;
    }
    let proposal = restart::propose(
        input.snapshot,
        input.asr,
        target.segment,
        observation,
        &words,
        input.script,
        veto,
    )
    .map_err(plan_error)?;
    if let Some(split) = &proposal {
        let omitted = SourceRange::new(split.first_source.end(), split.restart_source.start())
            .map_err(plan_error)?;
        if !measured.contains(omitted).map_err(plan_error)? {
            return Ok(None);
        }
    }
    Ok(proposal)
}
