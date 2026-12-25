use super::bindings::{active_cues, bind_se_anchors, check_continuous_order, SeBindings};
use super::continuous::{continuous_fade_limit, require_voice_overlap, switch_plans};
use super::layers::{asset_program_frames, frames, override_frames};
use super::{anchor, resolve_program_point};
use crate::commands::util::{ensure, InvalidResultExt};
use crate::pass::{acoustics::LoadedAcoustics, edit::dialogue_ranges, invalid};
use otohane_io::{
    script::{CueMode, Line, LineKind},
    se::{Binding, Material},
    work::{ContinuousSeOnset, PreparedTrack},
};
use otohane_plan::{
    decisions::SourcePoint,
    edit_v3::ReadyEditLedgerV3,
    edit_v3::VoicePlanInput,
    interval::{DisjointSpans, SourceRange},
    se::continuous_fade_frames,
    se_plan::{Anchor, CueTiming, NextVoice, Spacing},
    time::{ProgramFrame, SampleRate, Source, SourceFrame},
    timeline::TimelineIr,
};
use std::{collections::BTreeMap, io};

#[derive(Clone, Copy)]
pub(in crate::pass) struct SeTimingEvidence<'a> {
    pub cue_candidates: Option<&'a BTreeMap<String, Vec<i64>>>,
    pub acoustics: Option<&'a LoadedAcoustics>,
    pub spacing_audible: Option<&'a DisjointSpans<Source>>,
}

impl<'a> SeTimingEvidence<'a> {
    fn legacy(self) -> io::Result<Option<DisjointSpans<Source>>> {
        self.acoustics
            .map(|acoustics| acoustics.measured.difference(&acoustics.quiet))
            .transpose()
            .or_invalid()
    }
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
            mode: CueMode::Start | CueMode::OneShot,
            label,
            ..
        } = &line.kind
        else {
            continue;
        };
        let event = track.script.events.get(&line.id);
        if event.is_some_and(|e| !e.standalone) {
            continue;
        }
        let Some(binding) = labels.bindings.get(label) else {
            continue;
        };
        if binding.after_se_gap_s.is_some()
            || event.and_then(|e| e.gap_override_s).is_some()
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
    // If the positioned reading was dropped, the v3 range is the authored Use.
    // Its leading silence can still provide room between the cue and the voice.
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

#[derive(Default)]
pub(super) struct CueSpace<'a> {
    pub(super) stop: Option<(usize, &'a Line, &'a SourcePoint)>,
    pub(super) post_roll: i64,
    pub(super) switch_to: Option<&'a Line>,
    pub(super) continuous_fades: [Option<i64>; 2],
    pub(super) timing: Option<CueTiming>,
    pub(super) spacing: Option<Spacing>,
    pub(super) review: Option<(&'static str, bool)>,
    splits: Vec<SourceFrame>,
}

pub(super) fn cue_spaces<'a>(
    track: &'a PreparedTrack,
    bindings: &'a SeBindings<'_>,
    ready: &ReadyEditLedgerV3,
    ir: &TimelineIr,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
    evidence: SeTimingEvidence<'_>,
) -> io::Result<BTreeMap<usize, CueSpace<'a>>> {
    let labels = track
        .labels
        .as_ref()
        .ok_or_else(|| invalid("script SE has no bound labels"))?;
    if needs_spacing_activity(track, ir.clock().rate())?
        && evidence.acoustics.is_some()
        && evidence.spacing_audible.is_none()
    {
        return Err(invalid(
            "SE spacing activity was not prepared for audio.edit",
        ));
    }
    let legacy_audible = evidence.legacy()?;
    let spacing_audible = evidence.spacing_audible.or(legacy_audible.as_ref());
    let script = &track.script.lines;
    let switches = switch_plans(script, &labels.bindings, bindings, ir)?;
    let mut linked_stops = bindings.linked_stops.clone();
    let mut planned: Vec<i64> = Vec::new();
    let mut spaces = BTreeMap::new();
    for (index, line, label, mode) in active_cues(script) {
        let binding = labels
            .bindings
            .get(label)
            .ok_or_else(|| invalid(format!("unbound SE label {label}")))?;
        let (final_index, stop) = if *mode == CueMode::Start {
            let (stop_index, stop) = linked_stops.remove(line.id.as_str()).ok_or_else(|| {
                invalid(format!(
                    "continuous SE on line {} has no selected stop",
                    line.line_number
                ))
            })?;
            let point = &bindings.bound[stop.id.as_str()];
            check_continuous_order(
                ir,
                line,
                label,
                &bindings.bound[line.id.as_str()],
                stop,
                point,
            )?;
            (stop_index, Some((stop_index, stop, point)))
        } else {
            (index, None)
        };
        let anchor_program = resolve_program_point(ir, &bindings.bound[line.id.as_str()])?;
        let outgoing = stop.and_then(|(index, _, _)| switches.get(&index));
        let incoming = index.checked_sub(1).and_then(|index| switches.get(&index));
        let post_roll = outgoing.map_or(0, |switch| switch.post_roll);
        let continuous_fades = [
            incoming.map(|switch| switch.fade),
            outgoing.map(|switch| switch.fade),
        ];
        let stop_extent = stop
            .map(|(_, _, point)| {
                resolve_program_point(ir, point).map(|program| {
                    program.map(|frame| {
                        (
                            matches!(anchor(point), Anchor::Point(_)),
                            frame.saturating_add(post_roll).min(ir.length()),
                        )
                    })
                })
            })
            .transpose()?
            .flatten();
        if track.continuous_se_onset == ContinuousSeOnset::RequireVoiceOverlap {
            if let Some((_, stop, _)) = stop {
                let (Some(start), Some((_, end))) = (anchor_program, stop_extent) else {
                    return Err(invalid("継続 SE のアンカーが保持区間の外です"));
                };
                let rate = ir.clock().rate();
                let default =
                    continuous_fade_frames(rate, continuous_fade_limit(binding, rate, start, end)?);
                let [fade_in, fade_out] =
                    continuous_fades.map(|fade| fade.unwrap_or(default).max(1));
                require_voice_overlap(
                    line,
                    ir,
                    legacy_audible.as_ref(),
                    start,
                    start.saturating_add(fade_in).min(ir.length()),
                )?;
                require_voice_overlap(
                    stop,
                    ir,
                    legacy_audible.as_ref(),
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
        let mut space = if event.is_some_and(|e| !e.standalone) {
            CueSpace::default()
        } else {
            cue_space(
                binding,
                CuePosition {
                    gap_override_s: event.and_then(|e| e.gap_override_s),
                    anchor_program,
                    stop: stop_extent,
                },
                CueNeighbors {
                    previous: prev,
                    next,
                    switch_in: incoming.is_some(),
                    switch_out: outgoing.is_some(),
                },
                CueTimeline {
                    ready,
                    dialogue_positions,
                    ir,
                    audible: spacing_audible,
                    acoustics: evidence.acoustics,
                },
                &mut planned,
            )?
        };
        space.stop = stop;
        space.post_roll = post_roll;
        space.switch_to = outgoing.and_then(|_| script.get(final_index + 1));
        space.continuous_fades = continuous_fades;
        spaces.insert(index, space);
    }
    ensure!(
        linked_stops.is_empty(),
        "SE stop points to a missing script start"
    );
    Ok(spaces)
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
    pub stop: Option<(bool, i64)>,
}

pub(super) struct CueTimeline<'a> {
    pub ready: &'a ReadyEditLedgerV3,
    pub dialogue_positions: &'a BTreeMap<String, Vec<SourceRange>>,
    pub ir: &'a TimelineIr,
    pub audible: Option<&'a DisjointSpans<Source>>,
    pub acoustics: Option<&'a LoadedAcoustics>,
}

pub(super) fn cue_space<'a>(
    binding: &Binding,
    position: CuePosition,
    neighbors: CueNeighbors<'_>,
    timeline: CueTimeline<'_>,
    planned: &mut Vec<i64>,
) -> io::Result<CueSpace<'a>> {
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
        return Ok(CueSpace::default());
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
        Ok(CueSpace {
            review: Some((reason, want_post)),
            ..Default::default()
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
            Some((_, end)) if next < end => {
                return review("following dialogue is before the continuous SE stop")
            }
            Some((true, end)) if next == end && post.is_some_and(|gap| gap > 0) => return review(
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
            next_voice: NextVoice::Point(source),
            minimum_gap: post.unwrap_or(0),
            insertion_at: Some(program),
        });
        let items = ir.items();
        let boundary = program.value() == 0
            || items
                .get(items.partition_point(|item| item.program().end().value() < program.value()))
                .is_some_and(|item| item.program().end() == program);
        let ample = boundary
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
    Ok(CueSpace {
        timing,
        spacing,
        splits,
        ..CueSpace::default()
    })
}

fn cue_end(
    binding: &Binding,
    anchor_program: Option<i64>,
    stop: Option<(bool, i64)>,
    rate: SampleRate,
) -> io::Result<Option<i64>> {
    if let Some((_, stop_program)) = stop {
        return Ok(Some(stop_program));
    }
    let (Material::Asset(input), Some(anchor)) = (&binding.material, anchor_program) else {
        return Ok(None);
    };
    anchor
        .checked_add(asset_program_frames(input, rate)?)
        .map(Some)
        .ok_or_else(|| invalid("SE placement overflows program"))
}

pub(in crate::pass) fn se_split_points(
    track: &PreparedTrack,
    ready: &ReadyEditLedgerV3,
    ir: &TimelineIr,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
    evidence: SeTimingEvidence<'_>,
) -> io::Result<Vec<SourceFrame>> {
    let bindings = bind_se_anchors(track, ready, evidence, dialogue_positions)?;
    if bindings.bound.is_empty() {
        return Ok(Vec::new());
    }
    Ok(
        cue_spaces(track, &bindings, ready, ir, dialogue_positions, evidence)?
            .into_values()
            .flat_map(|space| space.splits)
            .collect(),
    )
}

pub(in crate::pass) fn apply_se_splits(
    input: &mut VoicePlanInput,
    base: &TimelineIr,
    splits: &[SourceFrame],
) -> io::Result<bool> {
    let mut added: Vec<(SourceFrame, i64)> = Vec::new();
    for point in splits {
        if input.split_points.contains(point) || added.iter().any(|(p, _)| *p == *point) {
            continue;
        }
        let program = base
            .map_source_point(*point)
            .or_invalid()?
            .ok_or_else(|| invalid("SE split point is outside the retained source"))?;
        let value = program.value();
        if base.items().iter().any(|item| {
            item.program().start().value() < value && value < item.program().end().value()
        }) {
            added.push((*point, value));
        }
    }
    if added.is_empty() {
        return Ok(false);
    }
    for request in &mut input.seam_requests {
        let index = request.boundary_index();
        let Some(item) = base.items().get(index) else {
            return Err(invalid("SE split conflicts with a requested seam"));
        };
        let at = item.program().end().value();
        let shift = added.iter().filter(|(_, p)| *p < at).count();
        *request = request.with_index(index + shift);
    }
    input.split_points.extend(added.into_iter().map(|(p, _)| p));
    Ok(true)
}
