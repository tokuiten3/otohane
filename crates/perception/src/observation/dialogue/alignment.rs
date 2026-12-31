use super::restart::{self, RestartSplit, WordTimingInput};
use super::{align_ctc, DialogueInput, RestartTarget};
use crate::{Error, Result};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{
    AsrPositionEvidence, CtcEmissions, CtcToken, Observation, ASR_MIN_CTC_SCORE,
};
use otohane_plan::time::Source;

pub(super) fn local_alignment(
    input: &DialogueInput<'_>,
    id: String,
    range: SourceRange,
    labels: &[&str],
    outer_wildcards: bool,
) -> Result<Option<Observation>> {
    let Some((emission, _)) = input.emission_data() else {
        return Ok(None);
    };
    if !ctc_labels_supported(emission, range, labels)? {
        return Ok(None);
    }
    let wrapped;
    let target = if outer_wildcards {
        wrapped = crate::observation::line_reading::with_wildcards(labels);
        &wrapped
    } else {
        labels
    };
    align_ctc(input.snapshot, emission, id, range, target).map(Some)
}

pub(super) fn aligned_lexical(
    input: &DialogueInput<'_>,
    alignment: &Observation,
) -> Result<Option<SourceRange>> {
    match (alignment.ctc_alignment(), input.emission_data()) {
        (Some(value), Some((_, emissions))) => lexical_range(&value.tokens, emissions),
        _ => Ok(None),
    }
}

pub fn ctc_labels_supported(
    emission: &Observation,
    range: SourceRange,
    labels: &[&str],
) -> Result<bool> {
    if labels.is_empty() || !emission.subject().range.contains(range)? {
        return Ok(false);
    }
    if let Some(value) = emission.ctc_emissions() {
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
    ctx: super::ReadingEvidence<'_>,
    target: &RestartTarget<'_>,
    index: usize,
    veto: &DisjointSpans<Source>,
    alignments: &mut Vec<Observation>,
) -> Result<Option<RestartSplit>> {
    let super::ReadingEvidence {
        input,
        transcript,
        measured,
        ..
    } = ctx;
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
    let Some(alignment) = local_alignment(
        input,
        format!("restart-ctc-{index}"),
        segment.range,
        &labels,
        false,
    )?
    else {
        return Ok(None);
    };
    let index_in_output = alignments.len();
    alignments.push(alignment);
    let observation = &alignments[index_in_output];
    if aligned_lexical(input, observation)?.is_none() {
        return Ok(None);
    }
    let (Some(aligned), Some((_, emissions))) =
        (observation.ctc_alignment(), input.emission_data())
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
        &input
            .script
            .iter()
            .map(|line| line.text)
            .collect::<Vec<_>>(),
        veto,
    )?;
    if let Some(split) = &proposal {
        let omitted = SourceRange::new(split.first_source.end(), split.restart_source.start())?;
        if !measured.contains(omitted)? {
            return Ok(None);
        }
    }
    Ok(proposal)
}
