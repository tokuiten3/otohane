use otohane_plan::{
    gap_discovery::GapDiscovery,
    interval::{DisjointSpans, SourceRange},
    observation::{AsrTranscript, Observation, ObservationState, ObservationValue},
    time::Source,
};

use super::super::{
    check_line_reading,
    dialogue::{
        ctc_labels_supported, envelope_coverage, merged, DialogueAnalysis, DialogueInput,
        DialogueRead,
    },
    plan_error,
};
use crate::Result;

const RETAKE_CALL: &[&str] = &["a", "r", "i", "t", "e", "i", "k", "u"];
const CAL_09_OPERATING_SCALE_MS: i64 = 650;

struct AcceptedTail {
    read: usize,
    tail: SourceRange,
    alignment: Observation,
    call: Option<(SourceRange, Observation)>,
}

struct TailContext<'a> {
    input: &'a DialogueInput<'a>,
    transcript: Option<&'a AsrTranscript>,
    measured: &'a DisjointSpans<Source>,
    emission: &'a Observation,
    protected: &'a DisjointSpans<Source>,
}

pub(super) fn ask_hidden_retake(
    input: &DialogueInput<'_>,
    dialogue: &mut DialogueAnalysis,
    gaps: &GapDiscovery,
) -> Result<()> {
    let Some(emission) = input.emissions else {
        return Ok(());
    };
    if input.script_readings.is_empty() || dialogue.reads.len() < 2 {
        return Ok(());
    }
    let extent = input.snapshot.bundle().extent();
    let clock = extent.clock();
    let rate = i64::from(clock.rate().hz());
    let min_tail_frames = (rate * CAL_09_OPERATING_SCALE_MS + 500) / 1_000;
    let transcript = match input.asr.state() {
        ObservationState::Observed(ObservationValue::Asr(transcript)) => Some(transcript),
        _ => None,
    };
    let measured = envelope_coverage(input.envelope)?;
    let context = TailContext {
        input,
        transcript,
        measured: &measured,
        emission,
        protected: &dialogue.protected,
    };
    let mut asked: Vec<(i64, i64)> = gaps
        .candidates
        .iter()
        .chain(&dialogue.candidates)
        .map(|candidate| (candidate.start, candidate.end))
        .collect();
    // A CTC-recovered reading has already been judged against this audio. A
    // second hidden-retake pass must not cut it again or claim its tail.
    for read in &dialogue.reads {
        if let (true, Some(retained)) = (read.marker_recovery.is_some(), read.retained) {
            asked.push((retained.start().value(), retained.end().value()));
        }
    }
    let mut accepted = Vec::new();
    for index in 0..dialogue.reads.len() - 1 {
        let prior = &dialogue.reads[index];
        let next = &dialogue.reads[index + 1];
        if prior.marker_recovery.is_some() || next.marker_recovery.is_some() {
            continue;
        }
        let (Some(lexical), Some(retained)) = (prior.lexical, prior.retained) else {
            continue;
        };
        if next.lexical.is_none() {
            continue;
        }
        let Some(position) = input
            .script_readings
            .iter()
            .position(|&(id, _)| id == prior.dialogue_id)
        else {
            continue;
        };
        let Some(&(next_id, next_labels)) = input.script_readings.get(position + 1) else {
            continue;
        };
        if next_id != next.dialogue_id {
            continue;
        }
        let Ok(tail) =
            SourceRange::from_values(clock, lexical.end().value(), retained.end().value())
        else {
            continue;
        };
        if tail.len() < min_tail_frames
            || !input.audible.contains(tail).map_err(plan_error)?
            || input.protected.intersects(tail).map_err(plan_error)?
            || asked
                .iter()
                .any(|&(a, b)| a < tail.end().value() && tail.start().value() < b)
        {
            continue;
        }
        let mut shadowed = false;
        for (other, read) in dialogue.reads.iter().enumerate() {
            if other != index && read_overlaps(read, tail)? {
                shadowed = true;
                break;
            }
        }
        if shadowed {
            continue;
        }
        let mut attempts: Vec<(usize, &[&str])> = vec![(1, next_labels)];
        if let (Some(&(second_id, second_labels)), Some(after)) = (
            input.script_readings.get(position + 2),
            dialogue.reads.get(index + 2),
        ) {
            if second_id == after.dialogue_id && after.lexical.is_some() {
                attempts.push((2, second_labels));
            }
        }
        let mut found = None;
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
                found = Some(check.alignment);
                break;
            }
        }
        let Some(alignment) = found else {
            continue;
        };
        asked.push((tail.start().value(), tail.end().value()));
        let call = retake_call(&context, &asked, index, retained, next)?;
        if let Some((gap, _)) = &call {
            asked.push((gap.start().value(), gap.end().value()));
        }
        accepted.push(AcceptedTail {
            read: index,
            tail,
            alignment,
            call,
        });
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
        let read = &mut dialogue.reads[item.read];
        if let (Some(retained), Some(lexical)) = (read.retained, read.lexical) {
            read.retained = Some(
                SourceRange::from_values(clock, retained.start().value(), lexical.end().value())
                    .map_err(plan_error)?,
            );
        }
    }
    if tails.is_empty() {
        return Ok(());
    }
    let tails = merged(extent, tails)?;
    dialogue.protected = dialogue.protected.difference(&tails).map_err(plan_error)?;
    Ok(())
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
    if read.held_range().intersects(tail).map_err(plan_error)? {
        return Ok(true);
    }
    if let Some(lexical) = read.lexical {
        if lexical.intersects(tail).map_err(plan_error)? {
            return Ok(true);
        }
    }
    read.coarse.intersects(tail).map_err(plan_error)
}

fn retake_call(
    context: &TailContext<'_>,
    asked: &[(i64, i64)],
    index: usize,
    retained: SourceRange,
    next: &DialogueRead,
) -> Result<Option<(SourceRange, Observation)>> {
    let Some(transcript) = context.transcript else {
        return Ok(None);
    };
    let input = context.input;
    let clock = retained.clock();
    let rate = i64::from(clock.rate().hz());
    let boundary = next
        .held_range()
        .start()
        .value()
        .min(next.coarse.start().value());
    let Ok(gap) = SourceRange::from_values(clock, retained.end().value(), boundary) else {
        return Ok(None);
    };
    if gap.len() > rate * 5
        || !context.measured.contains(gap).map_err(plan_error)?
        || !transcript.coverage.contains(gap).map_err(plan_error)?
        || context.protected.intersects(gap).map_err(plan_error)?
        || input.protected.intersects(gap).map_err(plan_error)?
        || !input.audible.intersects(gap).map_err(plan_error)?
        || asked
            .iter()
            .any(|&(a, b)| a < gap.end().value() && gap.start().value() < b)
    {
        return Ok(None);
    }
    for segment in &transcript.segments {
        if segment.range.intersects(gap).map_err(plan_error)? {
            return Ok(None);
        }
    }
    if !ctc_labels_supported(context.emission, gap, RETAKE_CALL)? {
        return Ok(None);
    }
    let check = check_line_reading(
        input.snapshot,
        context.emission,
        format!("hidden-call-ctc-{index}"),
        gap,
        RETAKE_CALL,
    )?;
    Ok(check.matched.map(|_| (gap, check.alignment)))
}
