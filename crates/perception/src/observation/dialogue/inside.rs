use otohane_foundation::config::ProjectConfig;
use std::ops::Range;

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::Observation,
    time::Source,
};

use crate::dialogue::performed_sound::{classify_sound, SoundKind};
use crate::dialogue::retake::{clause_delimiter, is_pure_retake_cue, is_speechlike};
use crate::observation::line_reading::{check_line_reading, MIN_LOCATED_LABELS};

use super::words::{slice_text, word_spans, WordTimeline};
use super::{
    ctc_labels_supported, DialogueAnalysis, DialogueInput, DialogueOccurrence, DialogueRead,
    InsideEditKind, InsideRead, Side,
};
use crate::Result;

pub(super) fn analyze(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    index: usize,
    coarse: SourceRange,
    output: &mut DialogueAnalysis,
) -> Result<InsideRead> {
    let super::ReadingEvidence {
        input, transcript, ..
    } = ctx;
    let reads = &output.reads;
    let alignments = &mut output.alignments;
    let Some((emission, emissions)) = input.emission_data() else {
        return Ok(InsideRead::Whole);
    };
    let Some(timeline) = WordTimeline::collect(input, occurrence.segments) else {
        return Ok(InsideRead::Whole);
    };
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = &timeline;
    if observed.is_empty() {
        return Ok(InsideRead::Whole);
    }
    let mut pending = None;
    if !occurrence.labels.is_empty() && observed.as_slice() != occurrence.labels {
        let hypotheses = insertions(observed, occurrence.labels, cum);
        let mut verdicts: Vec<_> = hypotheses
            .into_iter()
            .filter_map(|(i, j)| {
                let verdict = classify(ctx, occurrence, &timeline, i, j)?;
                Some(Insertion {
                    words: i..j,
                    verdict,
                })
            })
            .collect();
        pending = match verdicts.len() {
            1 => verdicts.pop(),
            n if n > 1
                && verdicts
                    .iter()
                    .all(|v| matches!(v.verdict, Verdict::Edit(InsideEditKind::Restart))) =>
            {
                verdicts
                    .into_iter()
                    .min_by_key(|v| (v.words.start, v.words.end))
            }
            _ => None,
        };
        if pending.is_none() {
            pending = edge_partial(ctx, occurrence, &timeline);
        }
    }
    let neighbor_pending = matches!(
        pending,
        Some(Insertion {
            verdict: Verdict::Neighbor(_),
            ..
        })
    );
    let restart = if neighbor_pending {
        None
    } else {
        segment_restart_range(ctx, occurrence, reads, &timeline, coarse)?
    };
    if let Some(range) = restart {
        return Ok(InsideRead::Edit {
            range,
            kind: InsideEditKind::Restart,
            lexical: None,
        });
    }
    if let Some(Insertion {
        words: indices,
        verdict,
    }) = pending
    {
        let (i, j) = (indices.start, indices.end);
        let spans = if let Some(alignment) = super::local_alignment(
            input,
            format!("inside-ctc-{index}"),
            coarse,
            observed,
            false,
        )? {
            let spans = word_spans(transcript, &timeline, &alignment, emissions)?;
            alignments.push(alignment);
            spans
        } else {
            None
        };
        if let Some(word_spans) = spans {
            let span = SourceRange::from_values(
                word_spans[0].clock(),
                word_spans[i].start().value(),
                word_spans[j - 1].end().value(),
            )?;
            let mut kept: Vec<usize> = (0..words.len()).collect();
            kept.retain(|w| !indices.contains(w));
            let kept_ranges: Vec<SourceRange> = kept.iter().map(|&w| word_spans[w]).collect();
            let endpoints = input.audible.intersects(word_spans[i])?
                && input.audible.intersects(word_spans[j - 1])?;
            let range = extend_over_audible(span, &kept_ranges, input.audible);
            let mut safe = endpoints;
            for candidate in [span, range] {
                safe &= inside_edit_safe(ctx, occurrence, reads, coarse, candidate)?;
            }
            if safe {
                let lexical = kept_lexical(&word_spans, &kept);
                return Ok(match verdict {
                    Verdict::Edit(kind) => InsideRead::Edit {
                        range,
                        kind,
                        lexical,
                    },
                    Verdict::Neighbor(side) => InsideRead::Neighbor {
                        side,
                        range,
                        lexical,
                    },
                });
            }
        }
    }
    if observed.as_slice() != occurrence.labels {
        if let Some(candidate) = head_cue(ctx, occurrence, &timeline, index, emission, alignments)?
        {
            if inside_edit_safe(ctx, occurrence, reads, coarse, candidate)? {
                return Ok(InsideRead::Edit {
                    range: candidate,
                    kind: InsideEditKind::Cue,
                    lexical: None,
                });
            }
        }
    }
    Ok(InsideRead::Whole)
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
    Neighbor(Side),
}

struct Insertion {
    words: Range<usize>,
    verdict: Verdict,
}

fn classify(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
    i: usize,
    j: usize,
) -> Option<Verdict> {
    let super::ReadingEvidence {
        input,
        transcript,
        project_config,
        ..
    } = ctx;
    let script = occurrence.labels;
    let WordTimeline {
        words,
        labels: observed,
        offsets: cum,
        ..
    } = timeline;
    let insertion = &observed[cum[i]..cum[j]];
    let position = input.script_position(occurrence.dialogue_id);
    if i == 0 {
        if let Some(previous) = position
            .filter(|p| *p > 0)
            .and_then(|p| input.script.get(p - 1))
        {
            if previous.labels == insertion {
                return Some(Verdict::Neighbor(Side::Before));
            }
        }
    }
    if j == words.len() {
        if let Some(next) = position.and_then(|p| input.script.get(p + 1)) {
            if next.labels == insertion {
                return Some(Verdict::Neighbor(Side::After));
            }
        }
    }
    if input
        .other_lines(occurrence.dialogue_id)
        .any(|labels| labels == insertion)
    {
        return None;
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
            return Some(Verdict::Edit(InsideEditKind::Restart));
        }
    }
    let text = slice_text(words, i, j, transcript);
    if is_pure_retake_cue(&text, project_config) {
        return Some(Verdict::Edit(InsideEditKind::Cue));
    }
    if is_speechlike(&text, project_config) {
        return Some(Verdict::Edit(InsideEditKind::ExtraSpeech));
    }
    None
}

fn edge_partial(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
) -> Option<Insertion> {
    let super::ReadingEvidence {
        input,
        transcript,
        project_config,
        ..
    } = ctx;
    let position = input.script_position(occurrence.dialogue_id);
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
        .and_then(|p| input.script.get(p));
    let next = position.and_then(|p| input.script.get(p + 1));
    for (b, &head) in cum.iter().enumerate().take(words.len()).skip(1) {
        let (front, tail) = observed.split_at(head);
        for (kept, extra, neighbor, verdict, i, j) in [
            (tail, front, previous, Verdict::Neighbor(Side::Before), 0, b),
            (
                front,
                tail,
                next,
                Verdict::Neighbor(Side::After),
                b,
                words.len(),
            ),
        ] {
            if kept.is_empty() || !(script.starts_with(kept) || script.ends_with(kept)) {
                continue;
            }
            if neighbor.is_some_and(|line| line.labels == extra) {
                proposals.push(Insertion {
                    words: i..j,
                    verdict,
                });
            } else if is_pure_retake_cue(&slice_text(words, i, j, transcript), project_config) {
                proposals.push(Insertion {
                    words: i..j,
                    verdict: Verdict::Edit(InsideEditKind::Cue),
                });
            }
        }
    }
    if proposals.len() == 1 {
        proposals.pop()
    } else {
        None
    }
}

fn inside_edit_safe(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    reads: &[DialogueRead],
    coarse: SourceRange,
    range: SourceRange,
) -> Result<bool> {
    let super::ReadingEvidence {
        input,
        transcript,
        measured,
        ..
    } = ctx;
    if !coarse.contains(range)?
        || !measured.contains(range)?
        || !input.audible.intersects(range)?
        || input.protected.intersects(range)?
    {
        return Ok(false);
    }
    for (index, segment) in transcript.segments.iter().enumerate() {
        if !occurrence.segments.contains(&index) && segment.range.intersects(range)? {
            return Ok(false);
        }
    }
    for read in reads {
        if read.held_range().intersects(range)?
            || read
                .lexical
                .is_some_and(|lexical| lexical.intersects(range).unwrap_or(false))
        {
            return Ok(false);
        }
    }
    Ok(true)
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

fn segment_restart_range(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    reads: &[DialogueRead],
    timeline: &WordTimeline,
    coarse: SourceRange,
) -> Result<Option<SourceRange>> {
    let super::ReadingEvidence {
        input,
        transcript,
        project_config,
        ..
    } = ctx;
    let Some((segment, fragment)) = segment_restart(timeline, occurrence.labels) else {
        return Ok(None);
    };
    let fragment = &timeline.labels[fragment];
    let target = &transcript.segments[segment];
    if !is_speechlike(&target.text, project_config)
        || is_pure_retake_cue(&target.text, project_config)
        || input
            .other_lines(occurrence.dialogue_id)
            .any(|labels| labels == fragment)
    {
        return Ok(None);
    }
    let range = target.range;
    Ok(inside_edit_safe(ctx, occurrence, reads, coarse, range)?.then_some(range))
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

fn head_cue(
    ctx: super::ReadingEvidence<'_>,
    occurrence: &DialogueOccurrence<'_>,
    timeline: &WordTimeline,
    index: usize,
    emission: &Observation,
    alignments: &mut Vec<Observation>,
) -> Result<Option<SourceRange>> {
    let super::ReadingEvidence {
        input,
        transcript,
        project_config,
        ..
    } = ctx;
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
                .other_lines(occurrence.dialogue_id)
                .any(|labels| labels == &observed[..head])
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
            if !input.audible.intersects(cue)? || !input.audible.intersects(kept)? {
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
                .intersects(transcript.segments[words[j].segment].range)?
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

fn locate_reading(
    input: &DialogueInput<'_>,
    emission: &Observation,
    window: SourceRange,
    labels: &[&str],
    id: String,
    alignments: &mut Vec<Observation>,
) -> Result<Option<SourceRange>> {
    if labels.len() < MIN_LOCATED_LABELS || !ctc_labels_supported(emission, window, labels)? {
        return Ok(None);
    }
    let check = check_line_reading(input.snapshot, emission, id, window, labels)?;
    alignments.push(check.alignment);
    Ok(check
        .matched
        .map(|m| m.range)
        .filter(|range| range.start().value() > window.start().value()))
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
