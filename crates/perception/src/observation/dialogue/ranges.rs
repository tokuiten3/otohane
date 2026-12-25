use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    ops::Range,
};

use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        AcousticEnvelope, AsrPositionEvidence, AsrTranscript, CtcEmissions, CtcToken, Observation,
        ObservationState, ObservationValue,
    },
    time::Source,
};

use crate::{
    dialogue::{
        kana::{fold_text, normalized_distance},
        performed_sound::{classify_sound, SoundKind},
        retake::is_pure_retake_cue,
        text_alignment::REPEAT_MAX_DISTANCE,
    },
    Result,
};

use super::{
    inside::{supported_line_range, MIN_LOCATED_LABELS},
    local_alignment, plan_error, point_span,
    words::{FlatWord, WordTimeline},
    DialogueInput, DialogueRead, InsideRead,
};

const VALLEY_PROMINENCE_DB: f64 = 12.0;
const VALLEY_BOTTOM_BAND_DB: f64 = 3.0;
const MAX_NEARBY_LINE_DISTANCE: usize = 3;

#[derive(Debug)]
pub struct DialogueSourceRange {
    pub asr_index: Option<usize>,
    pub text: Option<Range<usize>>,
    pub range: SourceRange,
    pub dialogue_id: Option<String>,
    pub lexical: Option<SourceRange>,
    pub pickup: bool,
}

#[derive(Debug)]
pub struct DialogueBoundary {
    pub frame: i64,
    pub alternatives: Vec<i64>,
}

#[derive(Default)]
pub(super) struct Resolved {
    pub parts: Vec<DialogueSourceRange>,
    pub reads: Vec<DialogueRead>,
    pub boundaries: Vec<DialogueBoundary>,
    pub replaced: BTreeSet<usize>,
}

#[derive(Clone)]
struct Phrase {
    words: Range<usize>,
    line: usize,
    kind: Match,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Match {
    PerformedTail,
    Partial,
    AdjacentVariant,
    Variant,
    Exact,
}

struct WordGroup {
    words: Range<usize>,
    phrase: Option<Phrase>,
    lexical: Option<SourceRange>,
}

#[derive(Clone, Copy)]
struct Valley {
    frame: i64,
    level: f64,
}

pub(super) struct Valleys {
    samples: Vec<(i64, f64)>,
    shoulder: i64,
    stride: i64,
}

impl Valleys {
    pub(super) fn new(envelope: &Observation) -> Self {
        let rate = i64::from(envelope.subject().range.clock().rate().hz());
        let samples = match envelope.state() {
            ObservationState::Observed(ObservationValue::Envelope(AcousticEnvelope {
                windows,
            })) => windows
                .iter()
                .map(|window| {
                    let rms = window
                        .channels
                        .iter()
                        .map(|channel| channel.rms)
                        .fold(0.0, f64::max);
                    let at = window.range.start().value() + window.range.len() / 2;
                    (at, 20.0 * rms.max(f64::MIN_POSITIVE).log10())
                })
                .collect(),
            _ => Vec::new(),
        };
        Self {
            samples,
            shoulder: rate * 2 / 5,
            stride: rate / 50,
        }
    }

    fn in_window(&self, start: i64, end: i64) -> Vec<Valley> {
        let from = self.samples.partition_point(|&(at, _)| at < start).max(1);
        let to = self
            .samples
            .partition_point(|&(at, _)| at <= end)
            .min(self.samples.len().saturating_sub(1));
        (from..to)
            .filter_map(|index| {
                let (at, level) = self.samples[index];
                if self.samples[index - 1].0 < at - self.stride
                    || self.samples[index + 1].0 > at + self.stride
                    || level >= self.samples[index - 1].1
                    || level > self.samples[index + 1].1
                {
                    return None;
                }
                let left = self.samples[..index]
                    .iter()
                    .rev()
                    .take_while(|&&(frame, _)| frame >= at - self.shoulder)
                    .map(|&(_, db)| db)
                    .fold(level, f64::max);
                let right = self.samples[index + 1..]
                    .iter()
                    .take_while(|&&(frame, _)| frame <= at + self.shoulder)
                    .map(|&(_, db)| db)
                    .fold(level, f64::max);
                (left.min(right) - level >= VALLEY_PROMINENCE_DB)
                    .then_some(Valley { frame: at, level })
            })
            .collect()
    }
}

pub(super) fn resolve(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    measured: &DisjointSpans<Source>,
    alignments: &mut Vec<Observation>,
    valleys: &Valleys,
) -> Result<Resolved> {
    let mut result = Resolved::default();
    let Some((_, emissions)) = input.emission_data() else {
        return Ok(result);
    };
    let line_by_id: BTreeMap<_, _> = input
        .script_readings
        .iter()
        .enumerate()
        .map(|(line, &(id, _))| (id, line))
        .collect();
    let mut owners = BTreeMap::new();
    let mut grouped = BTreeSet::new();
    for occurrence in input.occurrences {
        if let Some(&line) = line_by_id.get(occurrence.dialogue_id) {
            for &index in occurrence.segments {
                if owners.insert(index, line).is_some() || occurrence.segments.len() != 1 {
                    grouped.insert(index);
                }
            }
        }
    }
    for target in input.restart_targets {
        let index = target.segment;
        if grouped.contains(&index) || input.pickup_segments.contains(&index) {
            continue;
        }
        let Some(segment) = transcript.segments.get(index) else {
            continue;
        };
        if segment.position != AsrPositionEvidence::ProviderVerified
            || !measured.contains(segment.range).map_err(plan_error)?
            || input
                .protected
                .intersects(segment.range)
                .map_err(plan_error)?
            || transcript.segments.iter().enumerate().any(|(other, item)| {
                other != index && item.range.intersects(segment.range).unwrap_or(true)
            })
        {
            continue;
        }
        let Some(timeline) = WordTimeline::collect(input, &[index]) else {
            continue;
        };
        let WordTimeline {
            words,
            labels: observed,
            offsets,
            ..
        } = &timeline;
        let owner = owners.get(&index).copied();
        let previous = owners.range(..index).next_back().map(|(_, line)| *line);
        let next = owners.range((index + 1)..).next().map(|(_, line)| *line);
        let Some(nearby) = nearby_lines(input.script_readings.len(), owner, previous, next) else {
            continue;
        };
        let phrases = match_phrases(input, transcript, &timeline, nearby, owner, next);
        if phrases.len() < 2 || owner.is_some_and(|line| !phrases.iter().any(|p| p.line == line)) {
            continue;
        }
        // Full readings and performed tails establish ownership. Two partial
        // text matches alone can also be accidental repetitions of particles.
        if !phrases.iter().any(|p| p.kind != Match::Partial)
            || !phrases.windows(2).all(|pair| pair[0].line <= pair[1].line)
        {
            continue;
        }
        let mut scratch = Vec::new();
        let (Some(alignment), _) = local_alignment(
            input,
            &mut scratch,
            format!("source-words-ctc-{index}"),
            segment.range,
            observed,
            false,
        )?
        else {
            continue;
        };
        let ObservationState::Observed(ObservationValue::CtcAlignment(ctc)) =
            scratch[alignment].state()
        else {
            continue;
        };
        if ctc.tokens.len() != observed.len() {
            continue;
        }
        let Some((parts, boundaries)) = lay_out(
            input,
            segment.range,
            index,
            words,
            offsets,
            &ctc.tokens,
            emissions,
            valleys,
            &phrases,
        )?
        else {
            continue;
        };
        let alignment = alignments.len();
        alignments.append(&mut scratch);
        for part in &parts {
            let Some(dialogue_id) = &part.dialogue_id else {
                continue;
            };
            result.reads.push(DialogueRead {
                dialogue_id: dialogue_id.clone(),
                segments: vec![index],
                coarse: part.range,
                lexical: part.lexical,
                retained: Some(part.range),
                alignment_index: part.lexical.map(|_| alignment),
                marker_recovery: None,
                boundary_issues: Vec::new(),
                inside: InsideRead::default(),
                resolution: super::SourceResolution::ResolvedParts,
            });
        }
        result.replaced.insert(index);
        result.parts.extend(parts);
        result.boundaries.extend(boundaries);
    }
    for pair in transcript
        .segments
        .windows(2)
        .enumerate()
        .filter_map(|(i, pair)| {
            (result.replaced.contains(&i) || result.replaced.contains(&(i + 1))).then_some(pair)
        })
    {
        let Ok(range) = SourceRange::new(pair[0].range.end(), pair[1].range.start()) else {
            continue;
        };
        if measured.contains(range).map_err(plan_error)?
            && input.audible.intersects(range).map_err(plan_error)?
        {
            result.parts.push(DialogueSourceRange {
                asr_index: None,
                text: None,
                range,
                dialogue_id: None,
                lexical: None,
                pickup: false,
            });
        }
    }
    Ok(result)
}

fn nearby_lines(
    count: usize,
    owner: Option<usize>,
    previous: Option<usize>,
    next: Option<usize>,
) -> Option<Range<usize>> {
    if let Some(line) = owner {
        return Some(line.saturating_sub(1)..(line + 2).min(count));
    }
    let (previous, next) = (previous?, next?);
    (previous <= next && next - previous <= MAX_NEARBY_LINE_DISTANCE).then_some(previous..next + 1)
}

fn match_phrases(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    timeline: &WordTimeline,
    nearby: Range<usize>,
    owner: Option<usize>,
    next: Option<usize>,
) -> Vec<Phrase> {
    let WordTimeline {
        words,
        labels,
        offsets,
        ..
    } = timeline;
    let observed = labels.as_slice();
    let mut proposals = Vec::new();
    for line in nearby {
        let (_, expected) = input.script_readings[line];
        if expected.is_empty() || expected == observed {
            continue;
        }
        let expected_text = expected.concat();
        let has_exact = observed
            .windows(expected.len())
            .any(|window| window == expected);
        for start in 0..words.len() {
            for end in start + 1..=words.len() {
                if start == 0 && end == words.len() {
                    continue;
                }
                let actual = &observed[offsets[start]..offsets[end]];
                let edges = timeline.clause_boundary(transcript, start)
                    && timeline.clause_boundary(transcript, end);
                let kind = if actual == expected {
                    Match::Exact
                } else if edges
                    && has_exact
                    && actual.len() >= MIN_LOCATED_LABELS
                    && normalized_distance(&actual.concat(), &expected_text) <= REPEAT_MAX_DISTANCE
                {
                    Match::Variant
                } else if (owner == Some(line)
                    || next == Some(line)
                    || owner.is_some_and(|owner| line == owner + 1 && next == Some(line + 1)))
                    && edges
                    && actual.len() >= MIN_LOCATED_LABELS
                    && expected.starts_with(actual)
                {
                    Match::Partial
                } else if owner == Some(line + 1)
                    && start == 0
                    && timeline.clause_boundary(transcript, end)
                    && expected.ends_with(&[actual, actual].concat())
                {
                    Match::PerformedTail
                } else if owner.is_some_and(|owner| owner + 1 == line)
                    && next == Some(line + 1)
                    && start > 0
                    && end == words.len()
                    && edges
                    && expected.len() < MIN_LOCATED_LABELS
                    && input.script.len() == input.script_readings.len()
                    && short_adjacent_variant(
                        &super::words::slice_text(words, start, end, transcript),
                        input.script[line],
                    )
                {
                    Match::AdjacentVariant
                } else {
                    continue;
                };
                proposals.push(Phrase {
                    words: start..end,
                    line,
                    kind,
                });
            }
        }
    }
    proposals.sort_by_key(|p| {
        (
            std::cmp::Reverse(p.kind),
            std::cmp::Reverse(offsets[p.words.end] - offsets[p.words.start]),
            owner != Some(p.line),
            p.words.start,
        )
    });
    let mut phrases: Vec<Phrase> = Vec::new();
    for proposal in proposals {
        if phrases.iter().any(|p| {
            (p.words.start < proposal.words.end && proposal.words.start < p.words.end)
                || (p.words.end <= proposal.words.start && p.line > proposal.line)
                || (proposal.words.end <= p.words.start && proposal.line > p.line)
        }) {
            continue;
        }
        let corroborated = match proposal.kind {
            Match::PerformedTail => phrases
                .iter()
                .any(|p| p.words.start == proposal.words.end && p.line == proposal.line + 1),
            Match::AdjacentVariant => phrases.iter().any(|p| {
                p.words.end == proposal.words.start
                    && p.line + 1 == proposal.line
                    && p.kind == Match::Exact
            }),
            _ => true,
        };
        if !corroborated {
            continue;
        }
        phrases.push(proposal);
    }
    phrases.sort_by_key(|p| p.words.start);
    phrases
}

fn short_adjacent_variant(actual: &str, expected: &str) -> bool {
    let actual = fold_text(actual);
    let expected = fold_text(expected);
    let a: Vec<_> = actual.chars().collect();
    let b: Vec<_> = expected.chars().collect();
    a.len() > 1
        && a.len() == b.len()
        && a.last() == b.last()
        && a.iter().zip(&b).filter(|(a, b)| a != b).count() == 1
}

#[expect(
    clippy::too_many_arguments,
    reason = "The layout maps independent phrase alignment and neighboring range evidence"
)]
fn lay_out(
    input: &DialogueInput<'_>,
    source: SourceRange,
    index: usize,
    words: &[FlatWord],
    offsets: &[usize],
    tokens: &[CtcToken],
    emissions: &CtcEmissions,
    valleys: &Valleys,
    phrases: &[Phrase],
) -> Result<Option<(Vec<DialogueSourceRange>, Vec<DialogueBoundary>)>> {
    let mut groups = Vec::new();
    let mut cursor = 0;
    for phrase in phrases.iter() {
        if cursor < phrase.words.start {
            groups.push(WordGroup {
                words: cursor..phrase.words.start,
                phrase: None,
                lexical: None,
            });
        }
        groups.push(WordGroup {
            words: phrase.words.clone(),
            phrase: Some(phrase.clone()),
            lexical: None,
        });
        cursor = phrase.words.end;
    }
    if cursor < words.len() {
        groups.push(WordGroup {
            words: cursor..words.len(),
            phrase: None,
            lexical: None,
        });
    }
    for group in &mut groups {
        let slice = &tokens[offsets[group.words.start]..offsets[group.words.end]];
        if slice.len() >= MIN_LOCATED_LABELS {
            group.lexical = supported_line_range(slice, emissions)?
                .and_then(|range| range.intersection(source).ok().flatten());
        }
    }
    if !groups
        .iter()
        .any(|group| group.phrase.is_some() && group.lexical.is_some())
    {
        return Ok(None);
    }
    let mut edges = vec![source.start().value()];
    let mut boundaries = Vec::new();
    let room = valleys.shoulder;
    for (index, pair) in groups.windows(2).enumerate() {
        let left = &pair[0];
        let right = &pair[1];
        let (before, after) = match (left.lexical, right.lexical) {
            (Some(left), Some(right)) => (left.end().value(), right.start().value()),
            (Some(left), None) => (left.end().value(), left.end().value() + room),
            (None, Some(right)) => (right.start().value() - room, right.start().value()),
            (None, None) => return Ok(None),
        };
        let estimate = before + (after - before) / 2;
        let performed = left
            .phrase
            .as_ref()
            .is_some_and(|p| p.kind == Match::PerformedTail);
        let mut low = left
            .lexical
            .map_or(estimate - room, |range| range.end().value())
            .max(*edges.last().expect("source start") + 1);
        let mut high = right
            .lexical
            .map_or(estimate + room, |range| range.start().value())
            .min(source.end().value() - 1);
        if let (Some(left), None, Some(next)) = (
            left.lexical,
            right.lexical,
            groups.get(index + 2).and_then(|group| group.lexical),
        ) {
            high = high.min(left.end().value() + (next.start().value() - left.end().value()) / 2);
        }
        if let (Some(previous), None, Some(right)) = (
            index.checked_sub(1).and_then(|index| groups[index].lexical),
            left.lexical,
            right.lexical,
        ) {
            low = low
                .max(previous.end().value() + (right.start().value() - previous.end().value()) / 2);
        }
        let search_end = if performed {
            (high + room).min(source.end().value() - 1)
        } else {
            high
        };
        let cuts = valleys.in_window(low, search_end);
        let usable = cuts.iter().filter(|cut| cut.frame <= high);
        let lowest = usable
            .clone()
            .map(|cut| cut.level)
            .fold(f64::INFINITY, f64::min);
        let mut quiet = usable.filter(|cut| cut.level <= lowest + VALLEY_BOTTOM_BAND_DB);
        let cut = if left.phrase.is_some() {
            quiet.next_back()
        } else {
            quiet.min_by_key(|cut| cut.frame.abs_diff(estimate))
        };
        let Some(cut) = cut else { return Ok(None) };
        edges.push(cut.frame);
        boundaries.push(DialogueBoundary {
            frame: cut.frame,
            alternatives: cuts.iter().map(|valley| valley.frame).collect(),
        });
    }
    edges.push(source.end().value());
    let clock = source.clock();
    let mut parts = Vec::new();
    for (group, bound) in groups.into_iter().zip(edges.windows(2)) {
        let range = SourceRange::from_values(clock, bound[0], bound[1]).map_err(plan_error)?;
        let dialogue_id = group
            .phrase
            .map(|phrase| input.script_readings[phrase.line].0.to_owned());
        if dialogue_id.is_some() && !input.audible.intersects(range).map_err(plan_error)? {
            return Ok(None);
        }
        parts.push(DialogueSourceRange {
            asr_index: Some(index),
            text: Some(words[group.words.start].text.start..words[group.words.end - 1].text.end),
            range,
            dialogue_id,
            pickup: false,
            lexical: group
                .lexical
                .and_then(|lexical| lexical.intersection(range).ok().flatten()),
        });
    }
    Ok(Some((parts, boundaries)))
}

pub(super) fn attach_performed_head(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    read: &mut DialogueRead,
    bound: &BTreeSet<usize>,
    unbound: &mut Vec<SourceRange>,
    project_config: &ProjectConfig,
) -> Result<()> {
    let Some(index) = read.segments.first().copied() else {
        return Ok(());
    };
    let rate = i64::from(read.coarse.clock().rate().hz());
    let mut start = read.coarse.start().value();
    for (index, segment) in transcript.segments[..index].iter().enumerate().rev() {
        let gap = start - segment.range.end().value();
        if !(0..=rate / 5).contains(&gap)
            || classify_sound(&segment.text, project_config) != SoundKind::Performed
            || bound.contains(&index)
        {
            break;
        }
        start = segment.range.start().value();
        unbound.retain(|&range| range != segment.range);
    }
    if start < read.coarse.start().value() {
        let floor = transcript.segments[..index]
            .iter()
            .rev()
            .find(|segment| segment.range.end().value() <= start)
            .map_or(0, |segment| segment.range.end().value());
        let start = point_span(input.audible, start)
            .map_or(start, |range| range.start().value().max(floor));
        let held = SourceRange::from_values(read.coarse.clock(), start, read.coarse.end().value())
            .map_err(plan_error)?;
        read.retained = Some(held);
    }
    Ok(())
}

pub(super) fn reread_onset(
    input: &DialogueInput<'_>,
    transcript: &AsrTranscript,
    reads: &[DialogueRead],
    read: &DialogueRead,
    valleys: &Valleys,
    project_config: &ProjectConfig,
) -> Result<Option<DialogueBoundary>> {
    let (Some(retained), Some(lexical)) = (read.retained, read.lexical) else {
        return Ok(None);
    };
    let Some(index) = read.segments.first().copied() else {
        return Ok(None);
    };
    let Some(previous) = index
        .checked_sub(1)
        .and_then(|i| transcript.segments.get(i))
    else {
        return Ok(None);
    };
    if read.resolution == super::SourceResolution::ResolvedParts
        || !is_pure_retake_cue(&previous.text, project_config)
        || !reads.iter().any(|other| {
            other.resolution == super::SourceResolution::ResolvedParts
                && other.dialogue_id == read.dialogue_id
                && other.segments.last() < Some(&index)
        })
    {
        return Ok(None);
    }
    let cuts = valleys.in_window(
        (lexical.start().value() - valleys.shoulder).max(previous.range.end().value()),
        read.coarse.start().value(),
    );
    let Some(first) = cuts.first() else {
        return Ok(None);
    };
    if first.frame >= retained.start().value() {
        return Ok(None);
    }
    let extension =
        SourceRange::from_values(retained.clock(), first.frame, retained.start().value())
            .map_err(plan_error)?;
    if input.protected.intersects(extension).map_err(plan_error)? {
        return Ok(None);
    }
    Ok(Some(DialogueBoundary {
        frame: first.frame,
        alternatives: cuts.iter().map(|valley| valley.frame).collect(),
    }))
}
