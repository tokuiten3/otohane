use otohane_foundation::config::ProjectConfig;
use std::collections::{BTreeMap, BTreeSet};

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{AsrPositionEvidence, AsrTranscript, CtcEmissions, Observation},
    time::Source,
};

use crate::dialogue::retake::{is_pure_retake_cue, is_speechlike};
use crate::Result;

use super::words::{slice_text, timed_words, WordTimeline};
use super::{
    cover, extend_sound, is_tail_pickup, plan_error, point_span, DialogueInput, DialogueRead,
    InsideRead,
};

pub(super) struct PreparedRead {
    pub occurrence: usize,
    pub first: DialogueRead,
    pub outside: Option<SourceRange>,
    pub reread: Option<Reread>,
}

pub(super) struct Reread {
    pub read: DialogueRead,
    pub prefix: SourceRange,
    pub original_suffix: Option<SourceRange>,
}

struct Context<'a> {
    input: &'a DialogueInput<'a>,
    transcript: &'a AsrTranscript,
    measured: &'a DisjointSpans<Source>,
    emissions: &'a CtcEmissions,
}

struct Timed {
    coarse: SourceRange,
    held: SourceRange,
    spans: Vec<SourceRange>,
    evidence: Observation,
}

#[derive(Clone, Copy)]
struct StaffTrim {
    head_labels: usize,
    head_words: usize,
    onset: i64,
}

pub(super) fn discover(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    resolved: &BTreeSet<usize>,
    alignments: &mut Vec<Observation>,
    project_config: &ProjectConfig,
) -> Result<Vec<PreparedRead>> {
    if input.script_readings.is_empty() || input.restart_targets.is_empty() {
        return Ok(Vec::new());
    }
    let Some((_, emissions)) = input.emission_data() else {
        return Ok(Vec::new());
    };
    let ctx = Context {
        input,
        transcript,
        measured,
        emissions,
    };
    let (owners, mut shared) = segment_owners(input);
    shared.extend(resolved);
    let mut line_counts = BTreeMap::new();
    for occurrence in input.occurrences {
        if is_tail_pickup(occurrence.segments, input.pickup_segments) {
            continue;
        }
        *line_counts.entry(occurrence.dialogue_id).or_insert(0usize) += 1;
    }
    let mut claimed = BTreeSet::new();
    let mut prepared = Vec::new();
    for (index, occurrence) in input.occurrences.iter().enumerate() {
        if is_tail_pickup(occurrence.segments, input.pickup_segments)
            || occurrence
                .segments
                .iter()
                .any(|segment| shared.contains(segment))
        {
            continue;
        }
        let Some(script) = input
            .script_readings
            .iter()
            .find(|(id, _)| *id == occurrence.dialogue_id)
            .map(|(_, labels)| *labels)
            .filter(|labels| !labels.is_empty())
        else {
            continue;
        };
        let Some(&first_segment) = occurrence.segments.first() else {
            continue;
        };
        let Some(first) = WordTimeline::verified(&ctx, &[first_segment])? else {
            continue;
        };
        let singleton = line_counts
            .get(occurrence.dialogue_id)
            .is_some_and(|count| *count == 1)
            && occurrence.segments.windows(2).all(|pair| pair[0] < pair[1]);
        if singleton && occurrence.segments.len() > 2 {
            if let Some((first, reread, split)) =
                grouped_candidate(&ctx, occurrence.segments, occurrence.dialogue_id, script)?
            {
                if let Some(read) = assemble_reread(
                    &ctx,
                    alignments,
                    index,
                    occurrence.dialogue_id,
                    script,
                    &first,
                    &reread,
                    split,
                    project_config,
                )? {
                    prepared.push(read);
                    continue;
                }
            }
        } else if singleton {
            if let Some((segment, words, split)) = reread_candidate(
                &ctx,
                first_segment,
                &first,
                occurrence.dialogue_id,
                script,
                &owners,
                &shared,
                &claimed,
                index,
                &occurrence.segments[1..],
            )? {
                if let Some(read) = assemble_reread(
                    &ctx,
                    alignments,
                    index,
                    occurrence.dialogue_id,
                    script,
                    &first,
                    &words,
                    split,
                    project_config,
                )? {
                    claimed.insert(segment);
                    prepared.push(read);
                    continue;
                }
            }
        }
        if occurrence.segments.len() == 1 && first.labels.len() > script.len() {
            if let Some(read) = assemble_staff_trim(
                &ctx,
                alignments,
                index,
                occurrence.dialogue_id,
                script,
                &first,
                project_config,
            )? {
                prepared.push(read);
            }
        }
    }
    Ok(prepared)
}

impl<'a> WordTimeline<'a> {
    fn verified(ctx: &Context<'a>, segments: &[usize]) -> Result<Option<Self>> {
        if segments.is_empty() {
            return Ok(None);
        }
        for &segment in segments {
            if !verified(ctx.transcript, segment, ctx.measured)? {
                return Ok(None);
            }
        }
        Ok(Self::collect(ctx.input, segments))
    }
}

impl Context<'_> {
    fn time(&self, words: &WordTimeline<'_>) -> Result<Option<Timed>> {
        let segment = words.segments[0];
        let first = self.transcript.segments[segment].range;
        let last = self.transcript.segments
            [*words.segments.last().expect("nonempty timed segments")]
        .range;
        let coarse = cover(first, last)?;
        let held = extend_sound(coarse, self.input.audible)?;
        let usable = self.measured.contains(held).map_err(plan_error)?
            && !self.input.protected.intersects(held).map_err(plan_error)?
            && self
                .transcript
                .segments
                .iter()
                .enumerate()
                .all(|(index, other)| {
                    words.segments.contains(&index) || !other.range.intersects(held).unwrap_or(true)
                });
        if !usable {
            return Ok(None);
        }
        let mut scratch = Vec::new();
        let Some(spans) = timed_words(
            self.input,
            self.transcript,
            format!("midline-ctc-{segment}"),
            coarse,
            words,
            &mut scratch,
            self.emissions,
        )?
        else {
            return Ok(None);
        };
        let lexical = SourceRange::from_values(
            held.clock(),
            spans[0].start().value(),
            spans[spans.len() - 1].end().value(),
        )
        .map_err(plan_error)?;
        if !self.input.audible.intersects(lexical).map_err(plan_error)? {
            return Ok(None);
        }
        let evidence = scratch.pop().expect("timed words record one alignment");
        Ok(Some(Timed {
            coarse,
            held,
            spans,
            evidence,
        }))
    }
}

impl Timed {
    fn onset_ok(&self, onset: i64) -> bool {
        onset > self.coarse.start().value() && onset < self.held.end().value()
    }

    fn outside(&self, onset: i64) -> Option<SourceRange> {
        SourceRange::from_values(self.held.clock(), onset, self.held.end().value()).ok()
    }

    fn to_read(
        &self,
        line: &str,
        segments: &[usize],
        words_kept: usize,
        onset: Option<i64>,
        alignment_index: Option<usize>,
    ) -> Result<DialogueRead> {
        let clock = self.held.clock();
        let range =
            |start: i64, end: i64| SourceRange::from_values(clock, start, end).map_err(plan_error);
        Ok(DialogueRead {
            dialogue_id: line.to_owned(),
            segments: segments.to_vec(),
            coarse: range(
                self.coarse.start().value(),
                onset.unwrap_or(self.coarse.end().value()),
            )?,
            lexical: Some(range(
                self.spans[0].start().value(),
                self.spans[words_kept - 1].end().value(),
            )?),
            retained: Some(range(
                self.held.start().value(),
                onset.unwrap_or(self.held.end().value()),
            )?),
            alignment_index,
            marker_recovery: None,
            boundary_issues: Vec::new(),
            inside: InsideRead::default(),
            resolution: super::SourceResolution::Coarse,
        })
    }
}

fn segment_owners(input: &DialogueInput<'_>) -> (BTreeMap<usize, usize>, BTreeSet<usize>) {
    let mut owners = BTreeMap::new();
    let mut shared = BTreeSet::new();
    for (index, occurrence) in input.occurrences.iter().enumerate() {
        for &segment in occurrence.segments {
            if owners
                .insert(segment, index)
                .is_some_and(|previous| previous != index)
            {
                shared.insert(segment);
            }
        }
    }
    owners.retain(|segment, _| !shared.contains(segment));
    (owners, shared)
}

fn verified(
    transcript: &AsrTranscript,
    segment: usize,
    measured: &DisjointSpans<Source>,
) -> Result<bool> {
    let Some(segment) = transcript.segments.get(segment) else {
        return Ok(false);
    };
    Ok(segment.position == AsrPositionEvidence::ProviderVerified
        && transcript
            .coverage
            .contains(segment.range)
            .map_err(plan_error)?
        && measured.contains(segment.range).map_err(plan_error)?)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The split compares the original and competing word timelines and search constraints"
)]
fn reread_candidate<'a>(
    ctx: &Context<'a>,
    first_segment: usize,
    first: &WordTimeline<'a>,
    line: &str,
    script: &[&str],
    owners: &BTreeMap<usize, usize>,
    shared: &BTreeSet<usize>,
    claimed: &BTreeSet<usize>,
    own: usize,
    tail: &[usize],
) -> Result<Option<(usize, WordTimeline<'a>, SuffixSplit)>> {
    let mut found = None;
    for segment in (first_segment + 1)..ctx.transcript.segments.len() {
        if shared.contains(&segment) {
            break;
        }
        if owners.get(&segment).is_some_and(|&owner| owner != own) {
            break;
        }
        if let [anchor] = tail {
            if segment > *anchor {
                break;
            }
            if segment != *anchor {
                continue;
            }
        }
        if claimed.contains(&segment) {
            continue;
        }
        let Some(words) = WordTimeline::verified(ctx, &[segment])? else {
            continue;
        };
        let Some(split) = strict_suffix(script, &words, first, ctx.input.script_readings, line)
        else {
            continue;
        };
        if found.is_some() {
            return Ok(None);
        }
        found = Some((segment, words, split));
    }
    Ok(found)
}

fn grouped_candidate<'a>(
    ctx: &Context<'a>,
    segments: &[usize],
    line: &str,
    script: &[&str],
) -> Result<Option<(WordTimeline<'a>, WordTimeline<'a>, SuffixSplit)>> {
    if !segments
        .windows(2)
        .all(|pair| pair[0].checked_add(1) == Some(pair[1]))
    {
        return Ok(None);
    }
    let mut previous_end = None;
    for &segment in segments {
        let Some(range) = ctx.transcript.segments.get(segment).map(|s| s.range) else {
            return Ok(None);
        };
        if previous_end.is_some_and(|end| range.start().value() < end) {
            return Ok(None);
        }
        previous_end = Some(range.end().value());
    }
    let Some(whole) = WordTimeline::verified(ctx, segments)? else {
        return Ok(None);
    };
    let mut found = None;
    for (word, pair) in whole.words.windows(2).enumerate() {
        if pair[0].segment == pair[1].segment
            || !script.ends_with(&whole.labels[whole.offsets[word + 1]..])
        {
            continue;
        }
        let boundary = pair[1].segment_slot;
        let (left, right) = segments.split_at(boundary);
        let (Some(first), Some(reread)) = (
            WordTimeline::verified(ctx, left)?,
            WordTimeline::verified(ctx, right)?,
        ) else {
            return Ok(None);
        };
        let Some(split) = strict_suffix(script, &reread, &first, ctx.input.script_readings, line)
        else {
            continue;
        };
        if found.is_some() {
            return Ok(None);
        }
        found = Some((first, reread, split));
    }
    Ok(found)
}

struct SuffixSplit {
    labels: usize,
    words: usize,
}

fn strict_suffix(
    script: &[&str],
    reread: &WordTimeline<'_>,
    first: &WordTimeline<'_>,
    readings: &[(&str, &[&str])],
    line: &str,
) -> Option<SuffixSplit> {
    let observed = reread.labels.as_slice();
    if observed.len() < 2 || observed.len() >= script.len() {
        return None;
    }
    let split = script.len() - observed.len();
    if split < 2
        || observed != &script[split..]
        || observed == &script[..observed.len()]
        || readings.iter().any(|(id, labels)| {
            *id != line && (labels.starts_with(observed) || labels.ends_with(observed))
        })
        || first.labels.len() < split
        || first.labels[..split] != script[..split]
    {
        return None;
    }
    let repeated = first.labels[split..]
        .iter()
        .zip(observed)
        .take_while(|(a, b)| a == b)
        .count();
    if !reread.offsets.iter().copied().any(|end| {
        end >= 2 && end <= repeated && first.offsets.binary_search(&(split + end)).is_ok()
    }) {
        return None;
    }
    let words = first.offsets.binary_search(&split).ok()?;
    Some(SuffixSplit {
        labels: split,
        words,
    })
}

fn extra_onset(ctx: &Context<'_>, spans: &[SourceRange], word: usize) -> Result<Option<i64>> {
    let extra = spans[word];
    let previous = spans[word - 1];
    let Some(run) = point_span(ctx.input.audible, extra.start().value()) else {
        return Ok(None);
    };
    let previous_run = point_span(ctx.input.audible, previous.start().value())
        .or_else(|| point_span(ctx.input.audible, previous.end().value() - 1));
    let Some(previous_run) = previous_run else {
        return Ok(None);
    };
    if previous_run.end().value() >= run.start().value()
        || previous.end().value() > run.start().value()
    {
        return Ok(None);
    }
    let quiet =
        SourceRange::from_values(run.clock(), previous_run.end().value(), run.start().value())
            .map_err(plan_error)?;
    if !ctx.measured.contains(quiet).map_err(plan_error)? {
        return Ok(None);
    }
    Ok(Some(run.start().value()))
}

fn staff_trim(
    ctx: &Context<'_>,
    line: &str,
    script: &[&str],
    words: &WordTimeline<'_>,
    split: Option<usize>,
    spans: &[SourceRange],
    project_config: &ProjectConfig,
) -> Result<Option<StaffTrim>> {
    let mut found = None;
    for (word, &head) in words
        .offsets
        .iter()
        .enumerate()
        .take(words.words.len())
        .skip(1)
    {
        if head >= words.labels.len() {
            continue;
        }
        let supported = match split {
            None => &words.labels[..head] == script,
            Some(split) => {
                head >= split && head <= script.len() && words.labels[..head] == script[..head]
            }
        };
        if !supported {
            continue;
        }
        let extra = &words.labels[head..];
        let text = slice_text(&words.words, word, words.words.len(), ctx.transcript);
        if !(is_speechlike(&text, project_config) || is_pure_retake_cue(&text, project_config)) {
            continue;
        }
        let hits_line = script.get(head..).is_some_and(|rest| {
            !rest.is_empty() && (rest.starts_with(extra) || extra.starts_with(rest))
        }) || ctx.input.script_readings.iter().any(|(id, labels)| {
            *id != line && (labels.starts_with(extra) || labels.ends_with(extra))
        });
        if hits_line {
            continue;
        }
        let Some(onset) = extra_onset(ctx, spans, word)? else {
            continue;
        };
        if found.is_some() {
            return Ok(None);
        }
        found = Some(StaffTrim {
            head_labels: head,
            head_words: word,
            onset,
        });
    }
    Ok(found)
}

#[expect(
    clippy::too_many_arguments,
    reason = "A recovered read combines independent lexical, acoustic and scoring evidence"
)]
fn assemble_reread<'a>(
    ctx: &Context<'a>,
    alignments: &mut Vec<Observation>,
    occurrence: usize,
    line: &str,
    script: &[&str],
    first: &WordTimeline<'a>,
    reread: &WordTimeline<'a>,
    split: SuffixSplit,
    project_config: &ProjectConfig,
) -> Result<Option<PreparedRead>> {
    let SuffixSplit {
        labels: split,
        words: boundary,
    } = split;
    let Some(first_t) = ctx.time(first)? else {
        return Ok(None);
    };
    let Some(reread_t) = ctx.time(reread)? else {
        return Ok(None);
    };
    if first_t.held.intersects(reread_t.held).map_err(plan_error)? {
        return Ok(None);
    }
    let trim = staff_trim(
        ctx,
        line,
        script,
        first,
        Some(split),
        &first_t.spans,
        project_config,
    )?
    .filter(|trim| first_t.onset_ok(trim.onset));
    let head_labels = trim.map_or(first.labels.len(), |trim| trim.head_labels);
    let head_words = trim.map_or(first.words.len(), |trim| trim.head_words);
    let kept_end = trim.map_or(first_t.held.end().value(), |trim| trim.onset);
    if head_labels <= split || !script.starts_with(&first.labels[..head_labels]) {
        return Ok(None);
    }
    let clock = first_t.held.clock();
    let next = first_t.spans[boundary];
    let previous = first_t.spans[boundary - 1];
    let cut = match point_span(ctx.input.audible, next.start().value()) {
        Some(run) if run.start().value() >= previous.end().value() => run.start().value(),
        _ if first.words[boundary].segment == first.words[boundary - 1].segment => {
            next.start().value()
        }
        _ => {
            let start = ctx.transcript.segments[first.words[boundary].segment]
                .range
                .start()
                .value();
            if start < previous.end().value() {
                return Ok(None);
            }
            start
        }
    };
    let complete = head_labels == script.len();
    let range = |start: i64, end: i64| SourceRange::from_values(clock, start, end).ok();
    let Some(prefix) = range(first_t.held.start().value(), cut) else {
        return Ok(None);
    };
    let original_suffix = if complete {
        let Some(suffix) = range(cut, kept_end) else {
            return Ok(None);
        };
        Some(suffix)
    } else {
        None
    };
    let (words_kept, onset) = if complete {
        (head_words, trim.map(|trim| trim.onset))
    } else {
        (boundary, Some(cut))
    };
    if !complete && !first_t.onset_ok(cut) {
        return Ok(None);
    }
    let last_segment = first.words[words_kept - 1].segment;
    let first_segments = first
        .segments
        .iter()
        .copied()
        .take_while(|&segment| segment <= last_segment)
        .collect::<Vec<_>>();
    let base = alignments.len();
    let first_read = first_t.to_read(
        line,
        &first_segments,
        words_kept,
        onset,
        onset.is_none().then_some(base),
    )?;
    let reread_read = reread_t.to_read(
        line,
        &reread.segments,
        reread_t.spans.len(),
        None,
        Some(base + 1),
    )?;
    let outside = onset.and_then(|onset| first_t.outside(onset));
    alignments.push(first_t.evidence);
    alignments.push(reread_t.evidence);
    Ok(Some(PreparedRead {
        occurrence,
        first: first_read,
        outside,
        reread: Some(Reread {
            read: reread_read,
            prefix,
            original_suffix,
        }),
    }))
}

fn assemble_staff_trim<'a>(
    ctx: &Context<'a>,
    alignments: &mut Vec<Observation>,
    occurrence: usize,
    line: &str,
    script: &[&str],
    first: &WordTimeline<'a>,
    project_config: &ProjectConfig,
) -> Result<Option<PreparedRead>> {
    let Some(timed) = ctx.time(first)? else {
        return Ok(None);
    };
    let Some(trim) = staff_trim(ctx, line, script, first, None, &timed.spans, project_config)?
        .filter(|trim| timed.onset_ok(trim.onset))
    else {
        return Ok(None);
    };
    let read = timed.to_read(
        line,
        &first.segments,
        trim.head_words,
        Some(trim.onset),
        None,
    )?;
    let Some(outside) = timed.outside(trim.onset) else {
        return Ok(None);
    };
    alignments.push(timed.evidence);
    Ok(Some(PreparedRead {
        occurrence,
        first: read,
        outside: Some(outside),
        reread: None,
    }))
}
