use otohane_plan::{
    gap_discovery::GapDiscovery,
    interval::{DisjointSpans, SourceRange},
    observation::{AsrTranscript, Observation},
    time::Source,
};

use super::super::{
    check_line_reading,
    dialogue::{
        ctc_labels_supported, envelope_coverage, DialogueAnalysis, DialogueInput, DialogueRead,
    },
};
use crate::Result;

const RETAKE_CALL: &[&str] = &["a", "r", "i", "t", "e", "i", "k", "u"];
const CAL_09_OPERATING_SCALE_MS: i64 = 650;

struct AcceptedTail {
    read: usize,
    tail: SourceRange,
    kept: SourceRange,
    alignment: Observation,
    call: Option<(SourceRange, Observation)>,
}

struct TailContext<'a> {
    input: &'a DialogueInput<'a>,
    transcript: Option<&'a AsrTranscript>,
    measured: &'a DisjointSpans<Source>,
    min_tail_frames: i64,
    protected: &'a DisjointSpans<Source>,
}

pub(super) fn ask_hidden_retake(
    input: &DialogueInput<'_>,
    dialogue: &mut DialogueAnalysis,
    gaps: &GapDiscovery,
) -> Result<()> {
    if input.emission_data().is_none() {
        return Ok(());
    }
    if input.script.is_empty() || dialogue.reads.len() < 2 {
        return Ok(());
    }
    let extent = input.snapshot.bundle().extent();
    let clock = extent.clock();
    let rate = i64::from(clock.rate().hz());
    let min_tail_frames = (rate * CAL_09_OPERATING_SCALE_MS + 500) / 1_000;
    let measured = envelope_coverage(input.envelope)?;
    let context = TailContext {
        input,
        transcript: input.asr.asr(),
        measured: &measured,
        min_tail_frames,
        protected: &dialogue.protected,
    };
    let mut asked: Vec<(i64, i64)> = gaps
        .candidates
        .iter()
        .chain(&dialogue.candidates)
        .map(|candidate| (candidate.start, candidate.end))
        .collect();
    for read in &dialogue.reads {
        if let (true, Some(retained)) = (read.marker_recovery.is_some(), read.retained) {
            asked.push((retained.start().value(), retained.end().value()));
        }
    }
    let mut accepted = Vec::new();
    for index in 0..dialogue.reads.len() - 1 {
        let Some(mut item) = hidden_tail(&context, &dialogue.reads, &asked, index)? else {
            continue;
        };
        let tail = item.tail;
        asked.push((tail.start().value(), tail.end().value()));
        item.call = retake_call(&context, &asked, index, tail, &dialogue.reads[index + 1])?;
        if let Some((gap, _)) = &item.call {
            asked.push((gap.start().value(), gap.end().value()));
        }
        accepted.push(item);
    }
    let mut tails = Vec::new();
    for item in accepted {
        tails.push(item.tail);
        let (start, end) = (item.tail.start().value(), item.tail.end().value());
        push_group(
            dialogue,
            format!("hidden-retake-{start}-{end}"),
            item.tail,
            item.alignment,
        );
        if let Some((gap, alignment)) = item.call {
            let (start, end) = (gap.start().value(), gap.end().value());
            push_group(
                dialogue,
                format!("hidden-retake-call-{start}-{end}"),
                gap,
                alignment,
            );
        }
        dialogue.reads[item.read].retained = Some(item.kept);
    }
    if tails.is_empty() {
        return Ok(());
    }
    let tails = DisjointSpans::covering(clock, tails)?;
    dialogue.protected = dialogue.protected.difference(&tails)?;
    Ok(())
}

fn hidden_tail(
    context: &TailContext<'_>,
    reads: &[DialogueRead],
    asked: &[(i64, i64)],
    index: usize,
) -> Result<Option<AcceptedTail>> {
    let input = context.input;
    let emission = input.emissions;
    let clock = input.audible.clock();
    let prior = &reads[index];
    let next = &reads[index + 1];
    if prior.marker_recovery.is_some() || next.marker_recovery.is_some() {
        return Ok(None);
    }
    let (Some(lexical), Some(retained)) = (prior.lexical, prior.retained) else {
        return Ok(None);
    };
    if next.lexical.is_none() {
        return Ok(None);
    }
    let Some(position) = input.script_position(&prior.dialogue_id) else {
        return Ok(None);
    };
    let Some(next_line) = input.script.get(position + 1) else {
        return Ok(None);
    };
    if next_line.id != next.dialogue_id {
        return Ok(None);
    }
    let Ok(tail) = SourceRange::from_values(clock, lexical.end().value(), retained.end().value())
    else {
        return Ok(None);
    };
    if tail.len() < context.min_tail_frames
        || !input.audible.contains(tail)?
        || input.protected.intersects(tail)?
        || overlaps_any(asked, tail)
    {
        return Ok(None);
    }
    for (other, read) in reads.iter().enumerate() {
        if other != index && read_overlaps(read, tail)? {
            return Ok(None);
        }
    }
    let mut attempts: Vec<(usize, &[&str])> = vec![(1, next_line.labels)];
    if let (Some(second_line), Some(after)) = (input.script.get(position + 2), reads.get(index + 2))
    {
        if second_line.id == after.dialogue_id && after.lexical.is_some() {
            attempts.push((2, second_line.labels));
        }
    }
    for (offset, labels) in attempts {
        if !ctc_labels_supported(emission, tail, labels)? {
            continue;
        }
        let check = check_line_reading(
            input.snapshot,
            emission,
            format!("hidden-line-ctc-{index}-{offset}"),
            tail,
            labels,
        )?;
        if check.matched.is_some() {
            let kept = SourceRange::new(retained.start(), lexical.end())?;
            return Ok(Some(AcceptedTail {
                read: index,
                tail,
                kept,
                alignment: check.alignment,
                call: None,
            }));
        }
    }
    Ok(None)
}

fn overlaps_any(asked: &[(i64, i64)], range: SourceRange) -> bool {
    asked
        .iter()
        .any(|&(a, b)| a < range.end().value() && range.start().value() < b)
}

fn push_group(
    dialogue: &mut DialogueAnalysis,
    id: String,
    range: SourceRange,
    alignment: Observation,
) {
    dialogue.alignments.push(alignment);
    dialogue.push_span(id, range);
}

fn read_overlaps(read: &DialogueRead, tail: SourceRange) -> Result<bool> {
    if read.held_range().intersects(tail)? {
        return Ok(true);
    }
    if let Some(lexical) = read.lexical {
        if lexical.intersects(tail)? {
            return Ok(true);
        }
    }
    read.coarse.intersects(tail).map_err(Into::into)
}

fn retake_call(
    context: &TailContext<'_>,
    asked: &[(i64, i64)],
    index: usize,
    tail: SourceRange,
    next: &DialogueRead,
) -> Result<Option<(SourceRange, Observation)>> {
    let Some(transcript) = context.transcript else {
        return Ok(None);
    };
    let input = context.input;
    let clock = tail.clock();
    let rate = i64::from(clock.rate().hz());
    let boundary = next
        .held_range()
        .start()
        .value()
        .min(next.coarse.start().value());
    let Ok(gap) = SourceRange::from_values(clock, tail.end().value(), boundary) else {
        return Ok(None);
    };
    if gap.len() > rate * 5
        || !context.measured.contains(gap)?
        || !transcript.coverage.contains(gap)?
        || context.protected.intersects(gap)?
        || !input.audible.intersects(gap)?
        || overlaps_any(asked, gap)
    {
        return Ok(None);
    }
    for segment in &transcript.segments {
        if segment.range.intersects(gap)? {
            return Ok(None);
        }
    }
    if !ctc_labels_supported(input.emissions, gap, RETAKE_CALL)? {
        return Ok(None);
    }
    let check = check_line_reading(
        input.snapshot,
        input.emissions,
        format!("hidden-call-ctc-{index}"),
        gap,
        RETAKE_CALL,
    )?;
    Ok(check.matched.map(|_| (gap, check.alignment)))
}
