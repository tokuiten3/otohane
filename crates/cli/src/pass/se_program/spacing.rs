use super::bindings::{active_cues, bind_se_anchors, check_continuous_order, SeBindings};
use super::continuous::{continuous_fade_limit, require_voice_overlap, switch_plans};
use super::layers::{bound_label, frames, override_frames};
use super::{anchor, resolve_program_point};
use crate::pass::{acoustics::LoadedAcoustics, edit::dialogue_ranges};
use crate::util::{ensure, invalid, InvalidResultExt};
use otohane_foundation::config::ContinuousSeOnset;
use otohane_io::{
    script::{CueMode, Line, LineKind},
    se::{Binding, Material},
    work::PreparedTrack,
};
use otohane_plan::{
    decisions::SourcePoint,
    edit_v3::ReadyEditLedgerV3,
    interval::{DisjointSpans, SourceRange},
    se::continuous_fade_frames,
    se_plan::{Anchor, CueTiming, Spacing},
    time::{ProgramFrame, SampleRate, Source, SourceFrame},
    timeline::TimelineIr,
};
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy)]
pub(in crate::pass) struct SeInputs<'a> {
    pub track: &'a PreparedTrack,
    pub ready: &'a ReadyEditLedgerV3,
    pub dialogue_positions: &'a BTreeMap<String, Vec<SourceRange>>,
    pub cue_candidates: Option<&'a BTreeMap<String, Vec<i64>>>,
    pub acoustics: Option<&'a LoadedAcoustics>,
    pub spacing_audible: Option<&'a DisjointSpans<Source>>,
}

pub(in crate::pass) fn needs_spacing_activity(
    track: &PreparedTrack,
    rate: SampleRate,
) -> io::Result<bool> {
    let Some(labels) = &track.labels else {
        return Ok(false);
    };
    for line in &track.script.lines {
        let LineKind::Se {
            mode: mode @ (CueMode::Start | CueMode::OneShot),
            label,
            ..
        } = &line.kind
        else {
            continue;
        };
        if *mode == CueMode::Start
            && track.continuous_se_onset == ContinuousSeOnset::RequireVoiceOverlap
        {
            return Ok(true);
        }
        let event = track.script.events.get(&line.id);
        if event.is_some_and(|e| !e.is_standalone()) {
            continue;
        }
        let Some(binding) = labels.bindings.get(label) else {
            continue;
        };
        if binding.after_se_gap_s.is_some()
            || event.and_then(|e| e.gap_override_s()).is_some()
            || frames(binding.after_voice_gap_s.as_ref(), rate)? > 0
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn retained_boundary(
    line: &Line,
    ready: &ReadyEditLedgerV3,
    ordinary: &BTreeMap<String, Vec<SourceRange>>,
    ir: &TimelineIr,
    audible: Option<&DisjointSpans<Source>>,
    end: bool,
) -> io::Result<Option<(SourceFrame, ProgramFrame)>> {
    let ranges = dialogue_ranges(ready.ledger(), &line.id, ordinary)?;
    let use_audible_start = !end
        && ordinary.get(&line.id).is_some_and(|readings| {
            !readings.is_empty()
                && !ranges.iter().any(|range| {
                    readings
                        .iter()
                        .any(|&reading| range.intersects(reading) == Ok(true))
                })
        });
    let mut boundary: Option<(SourceFrame, i64)> = None;
    for clip in ir.items().iter().filter_map(|item| item.voice()) {
        for &range in &ranges {
            let Some(retained) = clip.source().intersection(range).or_invalid()? else {
                continue;
            };
            let activity = || {
                let spans = audible?.spans();
                let first = spans.partition_point(|s| s.end().value() <= retained.start().value());
                let limit = spans.partition_point(|s| s.start().value() < retained.end().value());
                let matches = &spans[first..limit];
                let span = if end {
                    matches.last()?
                } else {
                    matches.first()?
                };
                span.intersection(retained).ok().flatten()
            };
            let source_frame = match (end, use_audible_start && audible.is_some()) {
                (true, _) => activity().map(|span| span.end()),
                (false, true) => activity().map(|span| span.start()),
                _ => Some(retained.start()),
            };
            if let Some(source_frame) = source_frame {
                let offset = source_frame.value() - clip.source().start().value();
                let program_frame = clip
                    .program()
                    .start()
                    .value()
                    .checked_add(offset)
                    .ok_or_else(|| invalid("retained boundary overflows program"))?;
                let better = boundary.is_none_or(|(_, other)| match end {
                    true => program_frame > other,
                    false => program_frame < other,
                });
                if better {
                    boundary = Some((source_frame, program_frame));
                }
            }
        }
    }
    boundary
        .map(|(source, frame)| Ok((source, ir.clock().at(frame).or_invalid()?)))
        .transpose()
}

pub(super) fn silence_insertion_is_safe(
    ir: &TimelineIr,
    at: ProgramFrame,
    acoustics: Option<&LoadedAcoustics>,
    spacing_audible: Option<&DisjointSpans<Source>>,
) -> otohane_plan::Result<bool> {
    let items = ir.items();
    let index = items.partition_point(|item| item.program().end().value() <= at.value());
    let Some(right) = items.get(index).and_then(|item| item.voice()) else {
        return Ok(true);
    };
    let offset = at.value() - right.program().start().value();
    if offset == 0 {
        let left = index.checked_sub(1).and_then(|i| items[i].voice());
        if !left.is_some_and(|left| {
            left.material().bundle() == right.material().bundle()
                && left.source().end() == right.source().start()
        }) {
            return Ok(true);
        }
    }
    let Some(acoustics) = acoustics else {
        return Ok(false);
    };
    let cut = right.source().start().checked_add(offset)?;
    let next = cut.checked_add(1)?;
    let following = SourceRange::new(cut, next)?;
    let across_cut = SourceRange::new(cut.checked_add(-1)?, next)?;
    if !acoustics.quiet.contains(following)? || acoustics.protected.intersects(across_cut)? {
        return Ok(false);
    }
    match spacing_audible {
        Some(audible) => Ok(!audible.intersects(following)?),
        None => Ok(true),
    }
}

pub(super) struct ResolvedCue<'a> {
    pub line: &'a Line,
    pub label: &'a str,
    pub binding: &'a Binding,
    pub continuous: Option<ContinuousSpan<'a>>,
    pub gap: CueGap,
}

pub(super) struct ContinuousSpan<'a> {
    pub stop: &'a Line,
    pub stop_point: &'a SourcePoint,
    pub post_roll: i64,
    pub switch_to: Option<&'a Line>,
    pub fades: [Option<i64>; 2],
}

pub(super) enum CueGap {
    Planned(GapPlan),
    Review {
        reason: &'static str,
        blocks_check: bool,
    },
}

#[derive(Default)]
pub(super) struct GapPlan {
    pub timing: Option<CueTiming>,
    pub spacing: Option<Spacing>,
    splits: Vec<SourceFrame>,
}

pub(super) fn resolve_cues<'a>(
    inputs: SeInputs<'a>,
    bindings: &'a SeBindings<'_>,
    ir: &TimelineIr,
) -> io::Result<Vec<ResolvedCue<'a>>> {
    let SeInputs {
        track,
        ready,
        dialogue_positions,
        acoustics,
        spacing_audible,
        ..
    } = inputs;
    let labels = track
        .labels
        .as_ref()
        .ok_or_else(|| invalid("script SE has no bound labels"))?;
    if needs_spacing_activity(track, ir.clock().rate())?
        && acoustics.is_some()
        && spacing_audible.is_none()
    {
        return Err(invalid(
            "SE spacing activity was not prepared for audio.edit",
        ));
    }
    let script = &track.script.lines;
    let switches = switch_plans(script, &labels.bindings, bindings, ir)?;
    let mut linked_stops = bindings.linked_stops.clone();
    let mut planned: Vec<i64> = Vec::new();
    let mut cues = Vec::new();
    for (index, line, label, mode) in active_cues(script) {
        let binding = bound_label(&labels.bindings, label)?;
        let start_point = &bindings.bound[line.id.as_str()];
        let incoming = index.checked_sub(1).and_then(|index| switches.get(&index));
        let (final_index, continuous) = if *mode == CueMode::Start {
            let (stop_index, stop) = linked_stops.remove(line.id.as_str()).ok_or_else(|| {
                invalid(format!(
                    "continuous SE on line {} has no selected stop",
                    line.line_number
                ))
            })?;
            let stop_point = &bindings.bound[stop.id.as_str()];
            check_continuous_order(ir, line, label, start_point, stop, stop_point)?;
            let outgoing = switches.get(&stop_index);
            let span = ContinuousSpan {
                stop,
                stop_point,
                post_roll: outgoing.map_or(0, |switch| switch.post_roll),
                switch_to: outgoing.and_then(|_| script.get(stop_index + 1)),
                fades: [incoming, outgoing].map(|switch| switch.map(|switch| switch.fade)),
            };
            (stop_index, Some(span))
        } else {
            (index, None)
        };
        let anchor_program = resolve_program_point(ir, start_point)?;
        let stop_extent = match &continuous {
            Some(span) => resolve_program_point(ir, span.stop_point)?.map(|frame| StopExtent {
                moves_with_next: matches!(anchor(span.stop_point), Anchor::Point(_)),
                end: frame.saturating_add(span.post_roll).min(ir.length()),
            }),
            None => None,
        };
        if track.continuous_se_onset == ContinuousSeOnset::RequireVoiceOverlap {
            if let Some(span) = &continuous {
                let (Some(start), Some(StopExtent { end, .. })) = (anchor_program, stop_extent)
                else {
                    return Err(invalid("継続 SE のアンカーが保持区間の外です"));
                };
                let rate = ir.clock().rate();
                let default =
                    continuous_fade_frames(rate, continuous_fade_limit(binding, rate, start, end)?);
                let [fade_in, fade_out] = span.fades.map(|fade| fade.unwrap_or(default).max(1));
                require_voice_overlap(
                    line,
                    ir,
                    spacing_audible,
                    start,
                    start.saturating_add(fade_in).min(ir.length()),
                )?;
                require_voice_overlap(
                    span.stop,
                    ir,
                    spacing_audible,
                    (end - fade_out).max(0),
                    end,
                )?;
            }
        }
        let prev = script[..index]
            .iter()
            .rev()
            .find(|line| matches!(line.kind, LineKind::Dialogue(_)));
        let next = script[final_index + 1..]
            .iter()
            .find(|line| matches!(line.kind, LineKind::Dialogue(_)));
        let event = track.script.events.get(&line.id);
        let gap = if event.is_some_and(|e| !e.is_standalone()) {
            CueGap::Planned(GapPlan::default())
        } else {
            cue_gap(
                binding,
                CuePosition {
                    gap_override_s: event.and_then(|e| e.gap_override_s()),
                    anchor_program,
                    stop: stop_extent,
                },
                CueNeighbors {
                    previous: prev,
                    next,
                    switch_in: incoming.is_some(),
                    switch_out: continuous
                        .as_ref()
                        .is_some_and(|span| span.switch_to.is_some()),
                },
                CueTimeline {
                    ready,
                    dialogue_positions,
                    ir,
                    audible: spacing_audible,
                    acoustics,
                },
                &mut planned,
            )?
        };
        cues.push(ResolvedCue {
            line,
            label,
            binding,
            continuous,
            gap,
        });
    }
    ensure!(
        linked_stops.is_empty(),
        "SE stop points to a missing script start"
    );
    Ok(cues)
}

pub(super) struct CueNeighbors<'a> {
    pub previous: Option<&'a Line>,
    pub next: Option<&'a Line>,
    pub switch_in: bool,
    pub switch_out: bool,
}

pub(super) struct CuePosition {
    pub gap_override_s: Option<f64>,
    pub anchor_program: Option<i64>,
    pub stop: Option<StopExtent>,
}

#[derive(Clone, Copy)]
pub(super) struct StopExtent {
    pub moves_with_next: bool,
    pub end: i64,
}

pub(super) struct CueTimeline<'a> {
    pub ready: &'a ReadyEditLedgerV3,
    pub dialogue_positions: &'a BTreeMap<String, Vec<SourceRange>>,
    pub ir: &'a TimelineIr,
    pub audible: Option<&'a DisjointSpans<Source>>,
    pub acoustics: Option<&'a LoadedAcoustics>,
}

pub(super) fn cue_gap(
    binding: &Binding,
    position: CuePosition,
    neighbors: CueNeighbors<'_>,
    timeline: CueTimeline<'_>,
    planned: &mut Vec<i64>,
) -> io::Result<CueGap> {
    let CuePosition {
        gap_override_s,
        anchor_program,
        stop,
    } = position;
    let CueNeighbors {
        previous: prev,
        next,
        switch_in,
        switch_out,
    } = neighbors;
    let CueTimeline {
        ready,
        dialogue_positions,
        ir,
        audible,
        acoustics,
    } = timeline;
    let rate = ir.clock().rate();
    let gap = if switch_in {
        0
    } else {
        frames(binding.after_voice_gap_s.as_ref(), rate)?
    };
    let tail = frames(binding.end_post_roll_s.as_ref(), rate)?;
    let post = if switch_out {
        None
    } else if let Some(seconds) = gap_override_s {
        Some(override_frames(seconds, rate)?)
    } else {
        binding
            .after_se_gap_s
            .as_ref()
            .map(|seconds| frames(Some(seconds), rate))
            .transpose()?
    };
    if gap == 0 && tail == 0 && post.is_none() {
        return Ok(CueGap::Planned(GapPlan::default()));
    }
    let needs_lead = gap > 0 && prev.is_some();
    let want_post = post.is_some() && next.is_some();
    let boundary = |line: Option<&Line>, previous| {
        line.map(|line| retained_boundary(line, ready, dialogue_positions, ir, audible, previous))
            .transpose()
            .map(Option::flatten)
    };
    let (previous, following) = if needs_lead || want_post {
        (boundary(prev, true)?, boundary(next, false)?)
    } else {
        (None, None)
    };
    let review = |reason| {
        Ok(CueGap::Review {
            reason,
            blocks_check: want_post,
        })
    };
    if needs_lead && previous.is_none() {
        return review("preceding dialogue has no verified retained voice end for SE timing");
    }
    if (needs_lead || want_post) && next.is_some() && following.is_none() {
        return review("following dialogue has no verified retained start for SE timing");
    }
    let previous_frame = previous.map(|(_, program)| program.value());
    let next_frame = following.map(|(_, program)| program.value());
    if previous_frame
        .zip(next_frame)
        .is_some_and(|(prev, next)| prev > next)
    {
        return review("preceding dialogue ends after the following voice starts");
    }
    if needs_lead
        && previous_frame
            .zip(anchor_program)
            .is_some_and(|(prev, anchor)| prev > anchor)
    {
        return review("preceding dialogue ends after the chosen SE anchor");
    }
    if want_post {
        let next = next_frame.expect("following voice was checked");
        match stop {
            Some(StopExtent { end, .. }) if next < end => {
                return review("following dialogue is before the continuous SE stop")
            }
            Some(StopExtent {
                moves_with_next: true,
                end,
            }) if next == end && post.is_some_and(|gap| gap > 0) => return review(
                "SE and the next voice move together, so insertion cannot provide the required gap",
            ),
            None if anchor_program.is_some_and(|anchor| next < anchor) => {
                return review("following dialogue is before the chosen SE anchor")
            }
            _ => {}
        }
    }
    let timing = if gap > 0 || tail > 0 {
        Some(CueTiming {
            previous_voice_end: previous.map(|(_, program)| program),
            following_voice_start: following.map(|(_, program)| program),
            minimum_after_voice: if prev.is_some() { gap } else { 0 },
            tail_after_se: if next.is_none() { tail } else { 0 },
        })
    } else {
        None
    };
    let mut spacing = None;
    let mut splits = Vec::new();
    if want_post {
        let (source, program) = following.expect("want_post has following");
        spacing = Some(Spacing {
            next_voice: source,
            minimum_gap: post.unwrap_or(0),
        });
        let ample = ir.is_item_boundary(program.value())
            || cue_end(binding, anchor_program, stop, rate)?.is_some_and(|end| {
                end.checked_add(post.unwrap_or(0))
                    .is_some_and(|required| required <= program.value())
            });
        if !ample && silence_insertion_is_safe(ir, program, acoustics, audible).or_invalid()? {
            splits.push(source);
            planned.push(program.value());
        }
    }
    if needs_lead {
        if let (Some((prev_source, prev_program)), Some(anchor)) = (previous, anchor_program) {
            if anchor
                .checked_sub(prev_program.value())
                .is_some_and(|room| gap > room)
            {
                let mut separated = prev_program.value() == 0
                    || planned
                        .iter()
                        .any(|&at| prev_program.value() <= at && at <= anchor);
                let items = ir.items();
                let first = items
                    .partition_point(|item| item.program().end().value() < prev_program.value());
                for end in items[first..]
                    .iter()
                    .map(|item| item.program().end())
                    .take_while(|end| end.value() <= anchor)
                {
                    if silence_insertion_is_safe(ir, end, acoustics, audible).or_invalid()? {
                        separated = true;
                        break;
                    }
                }
                if !separated
                    && silence_insertion_is_safe(ir, prev_program, acoustics, audible)
                        .or_invalid()?
                {
                    splits.push(prev_source);
                    planned.push(prev_program.value());
                }
            }
        }
    }
    Ok(CueGap::Planned(GapPlan {
        timing,
        spacing,
        splits,
    }))
}

fn cue_end(
    binding: &Binding,
    anchor_program: Option<i64>,
    stop: Option<StopExtent>,
    rate: SampleRate,
) -> io::Result<Option<i64>> {
    if let Some(stop) = stop {
        return Ok(Some(stop.end));
    }
    let (Material::Asset(input), Some(anchor)) = (&binding.material, anchor_program) else {
        return Ok(None);
    };
    anchor
        .checked_add(input.program_frames(rate)?)
        .map(Some)
        .ok_or_else(|| invalid("SE placement overflows program"))
}

pub(in crate::pass) fn se_split_points(
    inputs: SeInputs<'_>,
    ir: &TimelineIr,
) -> io::Result<Vec<SourceFrame>> {
    let bindings = bind_se_anchors(inputs)?;
    if bindings.bound.is_empty() {
        return Ok(Vec::new());
    }
    let splits = resolve_cues(inputs, &bindings, ir)?
        .into_iter()
        .filter_map(|cue| match cue.gap {
            CueGap::Planned(plan) => Some(plan.splits),
            CueGap::Review { .. } => None,
        })
        .flatten()
        .collect();
    Ok(splits)
}

pub(in crate::pass) fn interior_se_splits(
    inputs: SeInputs<'_>,
    ir: &TimelineIr,
) -> io::Result<Vec<SourceFrame>> {
    let mut interior = Vec::new();
    for point in se_split_points(inputs, ir)? {
        if interior.contains(&point) {
            continue;
        }
        let program = ir
            .map_source_point(point)
            .or_invalid()?
            .ok_or_else(|| invalid("SE split point is outside the retained source"))?
            .value();
        if ir.items().iter().any(|item| {
            item.program().start().value() < program && program < item.program().end().value()
        }) {
            interior.push(point);
        }
    }
    Ok(interior)
}
