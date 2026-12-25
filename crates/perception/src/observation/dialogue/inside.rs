use otohane_foundation::config::ProjectConfig;
use std::ops::Range;

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrTranscript, CtcEmissions, CtcToken, Observation, ObservationState, ObservationValue,
        LINE_READING_MIN_CTC_SCORE,
    },
    time::Source,
};

use crate::dialogue::performed_sound::{classify_sound, SoundKind};
use crate::dialogue::retake::{clause_delimiter, is_pure_retake_cue, is_speechlike};
use crate::observation::{align_ctc, line_reading};

use super::words::{slice_text, timed_words, WordTimeline};
use super::{
    ctc_labels_supported, plan_error, DialogueAnalysis, DialogueInput, DialogueOccurrence,
    DialogueRead, InsideEdit, InsideEditKind, InsideRead,
};
use crate::Result;

#[expect(
    clippy::too_many_arguments,
    reason = "pass the immutable project alongside the existing analysis inputs"
)]
pub(super) fn analyze(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    index: usize,
    coarse: SourceRange,
    measured: &DisjointSpans<Source>,
    output: &mut DialogueAnalysis,
    project_config: &ProjectConfig,
) -> Result<InsideRead> {
    let reads = &output.reads;
    let alignments = &mut output.alignments;
    let mut inside = InsideRead::default();
    let Some((emission, emissions)) = input.emission_data() else {
        return Ok(inside);
    };
    let Some(timeline) = WordTimeline::collect(input, occurrence.segments) else {
        return Ok(inside);
    };
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = &timeline;
    if observed.is_empty() {
        return Ok(inside);
    }
    let mut pending: Option<(usize, usize, Verdict)> = None;
    if !occurrence.labels.is_empty() && observed.as_slice() != occurrence.labels {
        let hypotheses = insertions(observed, occurrence.labels, cum);
        let mut verdicts: Vec<(usize, usize, Verdict)> = hypotheses
            .iter()
            .map(|&(i, j)| {
                (
                    i,
                    j,
                    classify(
                        input,
                        transcript,
                        occurrence,
                        &timeline,
                        i,
                        j,
                        project_config,
                    ),
                )
            })
            .filter(|(_, _, verdict)| !matches!(verdict, Verdict::Reject))
            .collect();
        pending = match verdicts.len() {
            1 => verdicts.pop(),
            n if n > 1
                && verdicts
                    .iter()
                    .all(|(_, _, v)| matches!(v, Verdict::Edit(InsideEditKind::Restart))) =>
            {
                verdicts.into_iter().min_by_key(|(i, j, _)| (*i, *j))
            }
            _ => None,
        };
        if pending.is_none() {
            pending = edge_partial(input, transcript, occurrence, &timeline, project_config);
        }
    }
    let neighbor_pending = matches!(
        pending,
        Some((_, _, Verdict::NeighborBefore | Verdict::NeighborAfter))
    );
    let restart = if neighbor_pending {
        None
    } else {
        segment_restart_range(
            input,
            transcript,
            occurrence,
            reads,
            &timeline,
            coarse,
            measured,
            project_config,
        )?
    };
    if let Some(range) = restart {
        inside.edits.push(InsideEdit {
            range,
            kind: InsideEditKind::Restart,
        });
    } else if let Some((i, j, verdict)) = pending {
        if let Some(word_spans) = timed_words(
            input,
            transcript,
            format!("inside-ctc-{index}"),
            coarse,
            &timeline,
            alignments,
            emissions,
        )? {
            let span = SourceRange::from_values(
                word_spans[0].clock(),
                word_spans[i].start().value(),
                word_spans[j - 1].end().value(),
            )
            .map_err(plan_error)?;
            let mut kept: Vec<usize> = (0..words.len()).collect();
            kept.retain(|w| !(*w >= i && *w < j));
            let kept_ranges: Vec<SourceRange> = kept.iter().map(|&w| word_spans[w]).collect();
            let endpoints = input
                .audible
                .intersects(word_spans[i])
                .map_err(plan_error)?
                && input
                    .audible
                    .intersects(word_spans[j - 1])
                    .map_err(plan_error)?;
            let range = extend_over_audible(span, &kept_ranges, input.audible);
            let mut safe = endpoints;
            for candidate in [span, range] {
                safe &= coarse.contains(candidate).map_err(plan_error)?
                    && measured.contains(candidate).map_err(plan_error)?
                    && input.audible.intersects(candidate).map_err(plan_error)?
                    && !vetoed(input, transcript, occurrence, reads, candidate)?;
            }
            if safe {
                match verdict {
                    Verdict::Edit(kind) => inside.edits.push(InsideEdit { range, kind }),
                    Verdict::NeighborBefore => inside.neighbor_before = Some(range),
                    Verdict::NeighborAfter => inside.neighbor_after = Some(range),
                    Verdict::Reject => {}
                }
                inside.lexical = kept_lexical(&word_spans, &kept);
            }
        }
    }
    if inside == InsideRead::default() && observed.as_slice() != occurrence.labels {
        if let Some(candidate) = head_cue(
            input,
            transcript,
            occurrence,
            &timeline,
            index,
            (emission, emissions),
            alignments,
            project_config,
        )? {
            if inside_edit_safe(
                input, transcript, occurrence, reads, coarse, measured, candidate,
            )? {
                inside.edits.push(InsideEdit {
                    range: candidate,
                    kind: InsideEditKind::Cue,
                });
            }
        }
    }
    Ok(inside)
}

fn insertions(observed: &[&str], script: &[&str], cum: &[usize]) -> Vec<(usize, usize)> {
    let Some(extra) = observed
        .len()
        .checked_sub(script.len())
        .filter(|extra| *extra > 0)
    else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for i in 0..cum.len() - 1 {
        let head = cum[i];
        if head > script.len() {
            break;
        }
        if observed[..head] != script[..head] {
            break;
        }
        let Ok(j) = cum.binary_search(&(head + extra)) else {
            continue;
        };
        if observed[cum[j]..] == script[head..] {
            found.push((i, j));
        }
    }
    found
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Edit(InsideEditKind),
    NeighborBefore,
    NeighborAfter,
    Reject,
}

fn classify(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
    i: usize,
    j: usize,
    project_config: &ProjectConfig,
) -> Verdict {
    let script = occurrence.labels;
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = timeline;
    let insertion = &observed[cum[i]..cum[j]];
    let position = input
        .script_readings
        .iter()
        .position(|(id, _)| *id == occurrence.dialogue_id);
    if i == 0 {
        if let Some(previous) = position
            .filter(|p| *p > 0)
            .and_then(|p| input.script_readings.get(p - 1))
        {
            if previous.1 == insertion {
                return Verdict::NeighborBefore;
            }
        }
    }
    if j == words.len() {
        if let Some(next) = position.and_then(|p| input.script_readings.get(p + 1)) {
            if next.1 == insertion {
                return Verdict::NeighborAfter;
            }
        }
    }
    if input
        .script_readings
        .iter()
        .enumerate()
        .any(|(p, (_, labels))| Some(p) != position && *labels == insertion)
    {
        return Verdict::Reject;
    }
    let resumed = &script[cum[i].min(script.len())..];
    for k in (i + 1)..=j {
        let fragment = &observed[cum[i]..cum[k]];
        if fragment.len() < 2 {
            continue;
        }
        if !(resumed.starts_with(fragment) || script.ends_with(fragment)) {
            continue;
        }
        if k == j || is_pure_retake_cue(&slice_text(words, k, j, transcript), project_config) {
            return Verdict::Edit(InsideEditKind::Restart);
        }
    }
    let text = slice_text(words, i, j, transcript);
    if is_pure_retake_cue(&text, project_config) {
        return Verdict::Edit(InsideEditKind::Cue);
    }
    if is_speechlike(&text, project_config) {
        return Verdict::Edit(InsideEditKind::ExtraSpeech);
    }
    Verdict::Reject
}

fn edge_partial(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
    project_config: &ProjectConfig,
) -> Option<(usize, usize, Verdict)> {
    let position = input
        .script_readings
        .iter()
        .position(|(id, _)| *id == occurrence.dialogue_id);
    let script = occurrence.labels;
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = timeline;
    let mut proposals = Vec::new();
    let previous = position
        .and_then(|p| p.checked_sub(1))
        .and_then(|p| input.script_readings.get(p));
    let next = position.and_then(|p| input.script_readings.get(p + 1));
    for (b, &head) in cum.iter().enumerate().take(words.len()).skip(1) {
        let (front, tail) = observed.split_at(head);
        for (kept, extra, neighbor, verdict, i, j) in [
            (tail, front, previous, Verdict::NeighborBefore, 0, b),
            (front, tail, next, Verdict::NeighborAfter, b, words.len()),
        ] {
            if kept.is_empty() || !(script.starts_with(kept) || script.ends_with(kept)) {
                continue;
            }
            if neighbor.is_some_and(|(_, labels)| *labels == extra) {
                proposals.push((i, j, verdict));
            } else if is_pure_retake_cue(&slice_text(words, i, j, transcript), project_config) {
                proposals.push((i, j, Verdict::Edit(InsideEditKind::Cue)));
            }
        }
    }
    match proposals.as_slice() {
        [(i, j, verdict)] => Some((*i, *j, *verdict)),
        _ => None,
    }
}

fn inside_edit_safe(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    reads: &[DialogueRead],
    coarse: SourceRange,
    measured: &DisjointSpans<Source>,
    range: SourceRange,
) -> Result<bool> {
    Ok(coarse.contains(range).map_err(plan_error)?
        && measured.contains(range).map_err(plan_error)?
        && !vetoed(input, transcript, occurrence, reads, range)?)
}

fn segment_restart(timeline: &WordTimeline, script: &[&str]) -> Option<(usize, Range<usize>)> {
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = timeline;
    let extra = observed
        .len()
        .checked_sub(script.len())
        .filter(|extra| *extra >= 2)?;
    if script.is_empty() {
        return None;
    }
    let mut found = None;
    let mut i = 0;
    while i < words.len() {
        let segment = words[i].segment;
        let j = i + words[i..].partition_point(|word| word.segment == segment);
        let (head, end) = (cum[i], cum[j]);
        if j < words.len()
            && words[j].segment == segment + 1
            && end - head == extra
            && head < script.len()
            && observed[..head] == script[..head]
            && observed[end..] == script[head..]
            && script[head..].starts_with(&observed[head..end])
            && extra < script.len() - head
        {
            if found.is_some() {
                return None;
            }
            found = Some((segment, head..end));
        }
        i = j;
    }
    found
}

#[expect(
    clippy::too_many_arguments,
    reason = "pass the immutable project alongside the existing analysis inputs"
)]
fn segment_restart_range(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    reads: &[DialogueRead],
    timeline: &WordTimeline,
    coarse: SourceRange,
    measured: &DisjointSpans<Source>,
    project_config: &ProjectConfig,
) -> Result<Option<SourceRange>> {
    let Some((segment, fragment)) = segment_restart(timeline, occurrence.labels) else {
        return Ok(None);
    };
    let fragment = &timeline.labels[fragment];
    let target = &transcript.segments[segment];
    if !is_speechlike(&target.text, project_config)
        || is_pure_retake_cue(&target.text, project_config)
        || input
            .script_readings
            .iter()
            .any(|(id, labels)| *id != occurrence.dialogue_id && *labels == fragment)
    {
        return Ok(None);
    }
    let range = target.range;
    Ok(inside_edit_safe(
        input, transcript, occurrence, reads, coarse, measured, range,
    )?
    .then_some(range))
}

fn cue_has_performed_sound(text: &str, project_config: &ProjectConfig) -> bool {
    text.split(clause_delimiter)
        .filter(|clause| !clause.is_empty())
        .any(|clause| {
            clause != "あ"
                && matches!(
                    classify_sound(clause, project_config),
                    SoundKind::Performed | SoundKind::Cough | SoundKind::Swallow
                )
        })
}

#[expect(
    clippy::too_many_arguments,
    reason = "pass the immutable project alongside the existing analysis inputs"
)]
fn head_cue(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
    index: usize,
    (emission, emissions): (&Observation, &CtcEmissions),
    alignments: &mut Vec<Observation>,
    project_config: &ProjectConfig,
) -> Result<Option<SourceRange>> {
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = timeline;
    let Some(first_segment) = words.first().map(|word| word.segment) else {
        return Ok(None);
    };
    let first_len = words.partition_point(|word| word.segment == first_segment);
    let segment = &transcript.segments[first_segment];
    let mut found = None;
    for j in 1..=first_len.min(words.len() - 1) {
        let head = cum[j];
        let end = cum[j + 1];
        let first_kept = &observed[head..end];
        let anchors_script = occurrence.labels.starts_with(first_kept)
            || occurrence.labels.ends_with(&observed[head..])
            || words
                .get(j + 1)
                .filter(|word| word.segment == words[j].segment)
                .is_some_and(|_| {
                    let two_words = &observed[head..cum[j + 2]];
                    occurrence
                        .labels
                        .windows(two_words.len())
                        .any(|window| window == two_words)
                });
        let cue_text = slice_text(words, 0, j, transcript);
        if first_kept.len() < 2
            || !anchors_script
            || occurrence.labels.starts_with(&observed[..head])
            || input
                .script_readings
                .iter()
                .any(|(id, labels)| *id != occurrence.dialogue_id && *labels == &observed[..head])
            || !is_pure_retake_cue(&cue_text, project_config)
            || cue_has_performed_sound(&cue_text, project_config)
        {
            continue;
        }
        let range = if words[j].segment == first_segment {
            let from = words[j - 1].text.end;
            let to = words[j].text.start;
            if to < from || words[j - 1].text.is_empty() {
                continue;
            }
            if !timeline.clause_boundary(transcript, j) {
                continue;
            }
            let rest = cum[first_len];
            let located = locate_reading(
                input,
                emission,
                emissions,
                segment.range,
                &observed[head..rest],
                format!("inside-head-rest-ctc-{index}-{j}"),
                alignments,
            )?;
            let (cue, kept) = if let Some(kept) = located {
                let Ok(cue) = SourceRange::new(segment.range.start(), kept.start()) else {
                    continue;
                };
                (cue, kept)
            } else {
                let envelope_window = i64::from(segment.range.clock().rate().hz()) / 50;
                let runs = input.audible.spans();
                let mut sounds = runs[runs
                    .partition_point(|run| run.end().value() <= segment.range.start().value())..]
                    .iter()
                    .take_while(|run| run.start().value() < segment.range.end().value())
                    .filter_map(|run| segment.range.intersection(*run).ok().flatten())
                    .filter(|run| run.len() >= envelope_window * 2);
                let (Some(cue), Some(kept)) = (sounds.next(), sounds.next()) else {
                    continue;
                };
                if cue.start().value() - segment.range.start().value() > envelope_window * 6
                    || kept.start().value() - cue.end().value() < envelope_window
                {
                    continue;
                }
                (cue, kept)
            };
            if !input.audible.intersects(cue).map_err(plan_error)?
                || !input.audible.intersects(kept).map_err(plan_error)?
            {
                continue;
            }
            let extended = extend_over_audible(cue, &[kept], input.audible);
            if segment.range.contains(extended).unwrap_or(false)
                && extended.end().value() <= kept.start().value()
            {
                extended
            } else {
                cue
            }
        } else if words[j].segment == first_segment + 1
            && segment.range.end().value()
                <= transcript.segments[words[j].segment].range.start().value()
            && input
                .audible
                .intersects(transcript.segments[words[j].segment].range)
                .map_err(plan_error)?
        {
            segment.range
        } else {
            continue;
        };
        if found.is_some() {
            return Ok(None);
        }
        found = Some(range);
    }
    Ok(found)
}

pub(super) const MIN_LOCATED_LABELS: usize = 6;

fn locate_reading(
    input: &DialogueInput<'_>,
    emission: &Observation,
    emissions: &CtcEmissions,
    window: SourceRange,
    labels: &[&str],
    id: String,
    alignments: &mut Vec<Observation>,
) -> Result<Option<SourceRange>> {
    if labels.len() < MIN_LOCATED_LABELS || !ctc_labels_supported(emission, window, labels)? {
        return Ok(None);
    }
    let target = crate::observation::line_reading::with_wildcards(labels);
    let observation = align_ctc(input.snapshot, emission, id, window, &target)?;
    let located = match observation.state() {
        ObservationState::Observed(ObservationValue::CtcAlignment(aligned))
            if aligned.tokens.len() == target.len() =>
        {
            supported_line_range(&aligned.tokens[1..target.len() - 1], emissions)?
        }
        _ => None,
    };
    alignments.push(observation);
    Ok(located.filter(|range| range.start().value() > window.start().value()))
}

pub(super) fn supported_line_range(
    tokens: &[CtcToken],
    emissions: &CtcEmissions,
) -> Result<Option<SourceRange>> {
    Ok(
        line_reading::lexical_score(tokens, emissions, LINE_READING_MIN_CTC_SCORE)?
            .filter(line_reading::supported)
            .map(|score| score.range),
    )
}

fn kept_lexical(spans: &[SourceRange], kept: &[usize]) -> Option<SourceRange> {
    let first = kept.first()?;
    let last = kept.last()?;
    SourceRange::from_values(
        spans[0].clock(),
        spans[*first].start().value(),
        spans[*last].end().value(),
    )
    .ok()
}

fn extend_over_audible(
    range: SourceRange,
    kept: &[SourceRange],
    audible: &DisjointSpans<Source>,
) -> SourceRange {
    let runs = audible.spans();
    let first = runs.partition_point(|run| run.end().value() < range.end().value());
    runs.get(first)
        .copied()
        .filter(|run| {
            *run != range
                && run.contains(range).unwrap_or(false)
                && !kept
                    .iter()
                    .any(|kept| kept.intersects(*run).unwrap_or(false))
        })
        .unwrap_or(range)
}

fn vetoed(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    occurrence: &DialogueOccurrence<'_>,
    reads: &[DialogueRead],
    range: SourceRange,
) -> Result<bool> {
    if !input.audible.intersects(range).map_err(plan_error)?
        || input.protected.intersects(range).map_err(plan_error)?
    {
        return Ok(true);
    }
    for (index, segment) in transcript.segments.iter().enumerate() {
        if !occurrence.segments.contains(&index)
            && segment.range.intersects(range).map_err(plan_error)?
        {
            return Ok(true);
        }
    }
    for read in reads {
        if read.held_range().intersects(range).map_err(plan_error)?
            || read
                .lexical
                .is_some_and(|lexical| lexical.intersects(range).unwrap_or(false))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_plan::{
        observation::CtcFrame,
        time::{Clock, SampleRate},
    };

    fn supported_range(probability: f64) -> Option<SourceRange> {
        let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let emissions = CtcEmissions {
            labels: ["-", "a", "*"].map(str::to_owned).to_vec(),
            blank_index: 0,
            frames: (0..6)
                .map(|index| CtcFrame {
                    range: range(index * 10, index * 10 + 10),
                    log_probs: vec![0.0; 3],
                })
                .collect(),
        };
        let tokens: Vec<_> = (0..6)
            .map(|index| CtcToken {
                label: "a".into(),
                range: range(index * 10, index * 10 + 10),
                log_probability: probability.ln(),
            })
            .collect();
        supported_line_range(&tokens, &emissions).unwrap()
    }

    #[test]
    fn supported_line_range_rejects_055_and_accepts_060() {
        assert!(supported_range(0.55).is_none());
        assert!(supported_range(0.60).is_some());
    }
}
