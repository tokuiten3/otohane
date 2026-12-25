use std::ops::Range;

use otohane_plan::{
    interval::SourceRange,
    observation::{AsrTranscript, CtcEmissions, Observation, ObservationState, ObservationValue},
};

use super::{lexical_range, local_alignment, plan_error, DialogueInput};
use crate::Result;

pub(super) struct FlatWord {
    pub(super) segment: usize,
    pub(super) segment_slot: usize,
    pub(super) text: Range<usize>,
    pub(super) labels: Range<usize>,
}

pub(super) struct WordTimeline<'a> {
    pub(super) segments: Vec<usize>,
    pub(super) words: Vec<FlatWord>,
    pub(super) labels: Vec<&'a str>,
    pub(super) offsets: Vec<usize>,
}

pub(super) fn segment_words<'a>(
    input: &DialogueInput<'a>,
    segment: usize,
) -> Option<&'a [super::RestartWord<'a>]> {
    Some(
        input
            .restart_targets
            .iter()
            .find(|target| target.segment == segment)?
            .words,
    )
}

impl<'a> WordTimeline<'a> {
    pub(super) fn collect(input: &DialogueInput<'a>, segments: &[usize]) -> Option<Self> {
        let mut words = Vec::new();
        let mut labels = Vec::new();
        let mut offsets = vec![0];
        for (segment_slot, &segment) in segments.iter().enumerate() {
            let items = segment_words(input, segment)?;
            if items.is_empty() {
                return None;
            }
            for word in items {
                if word.labels.is_empty() {
                    return None;
                }
                let start = labels.len();
                labels.extend_from_slice(word.labels);
                offsets.push(labels.len());
                words.push(FlatWord {
                    segment,
                    segment_slot,
                    text: word.text.clone(),
                    labels: start..labels.len(),
                });
            }
        }
        Some(Self {
            segments: segments.to_vec(),
            words,
            labels,
            offsets,
        })
    }

    pub(super) fn clause_boundary(&self, transcript: &AsrTranscript, at: usize) -> bool {
        if at == 0 || at == self.words.len() {
            return true;
        }
        let left = &self.words[at - 1];
        let right = &self.words[at];
        transcript.segments[right.segment]
            .text
            .chars()
            .skip(left.text.end.saturating_sub(1))
            .take(right.text.start.saturating_sub(left.text.end) + 1)
            .any(crate::dialogue::retake::clause_delimiter)
    }
}

pub(super) fn timed_words(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    id: String,
    coarse: SourceRange,
    timeline: &WordTimeline,
    alignments: &mut Vec<Observation>,
    emissions: &CtcEmissions,
) -> Result<Option<Vec<SourceRange>>> {
    let WordTimeline {
        words,
        labels: observed,
        ..
    } = timeline;
    let (Some(alignment), _) = local_alignment(input, alignments, id, coarse, observed, false)?
    else {
        return Ok(None);
    };
    let observation = &alignments[alignment];
    let ObservationState::Observed(ObservationValue::CtcAlignment(aligned)) = observation.state()
    else {
        return Ok(None);
    };
    if aligned.tokens.len() != observed.len() {
        return Ok(None);
    }
    let mut spans = Vec::with_capacity(words.len());
    for word in words {
        let tokens = &aligned.tokens[word.labels.clone()];
        let Some(range) = lexical_range(tokens, emissions)? else {
            return Ok(None);
        };
        let Some(range) = range
            .intersection(transcript.segments[word.segment].range)
            .map_err(plan_error)?
        else {
            return Ok(None);
        };
        spans.push(range);
    }
    Ok(Some(spans))
}

pub(super) fn slice_text(
    words: &[FlatWord],
    a: usize,
    b: usize,
    transcript: &AsrTranscript,
) -> String {
    let mut text = String::new();
    let mut i = a;
    while i < b {
        let segment = words[i].segment;
        let start = words[i].text.start;
        let mut end = words[i].text.end;
        i += 1;
        while i < b && words[i].segment == segment {
            end = words[i].text.end;
            i += 1;
        }
        let raw = &transcript.segments[segment].text;
        text.push_str(
            &raw.chars()
                .skip(start)
                .take(end.saturating_sub(start))
                .collect::<String>(),
        );
        if i < b {
            text.push('、');
        }
    }
    text
}
