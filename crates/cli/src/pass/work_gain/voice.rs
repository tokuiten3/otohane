use super::pauses::{collect_pause_targets, pause_bounds_from_work, plan_pauses, wait_drops};
use super::{prepare_track_timing, PassCache};
use crate::pass::{
    analysis::{load_analysis, LoadedAnalysis},
    dialogue_gaps::merge_source_spans,
    se_program::{self},
};
use crate::util::invalid;
use otohane_io::work::{PreparationContext, PreparedTrack, Work};
use otohane_plan::{
    clean_handles::derive_clean_handles_from_ranges_with_fade,
    edit_v3::{plan_voice_v3, ReadyEditLedgerV3, SegmentKindV3, VoicePlanInput},
    interval::DisjointSpans,
    pause_bounds::PausePlan,
    se::GainDb,
    snapshot::{ContentHash, InputSnapshot},
    time::{Clock, Program},
    timeline::{Cal10FadeConfig, TimelineIr},
};
use std::{collections::BTreeSet, io, path::Path};

pub(in crate::pass) fn voice_input(
    track: &PreparedTrack,
    program_clock: Clock<Program>,
    gain: GainDb,
) -> VoicePlanInput {
    VoicePlanInput {
        program_clock,
        clean: DisjointSpans::empty(track.snapshot.bundle().clock()),
        split_points: vec![],
        gain,
        seam_requests: vec![],
    }
}

fn fade_config(work: &Work) -> Cal10FadeConfig {
    let fade = work.resolved_settings.editing.fade;
    Cal10FadeConfig {
        cut_in_ms: fade.cut_in_ms,
        cut_out_ms: fade.cut_out_ms,
        quiet_crossfade_ms: fade.quiet_crossfade_ms,
        nondialogue_crossfade_ms: fade.nondialogue_crossfade_ms,
        sounding_crossfade_ms: fade.sounding_crossfade_ms,
    }
}

pub(super) fn make_voice_plan_with_work(
    snapshot: &InputSnapshot,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    input: VoicePlanInput,
) -> io::Result<TimelineIr> {
    make_voice_plan_with_fade(snapshot, &fade_config(work), archive, ready, input)
}

fn make_voice_plan_with_fade(
    snapshot: &InputSnapshot,
    fade: &Cal10FadeConfig,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    mut input: VoicePlanInput,
) -> io::Result<TimelineIr> {
    let plan = |input| plan_voice_v3(snapshot, ready, input).map_err(invalid);
    let Some(acoustics) = &archive.acoustics else {
        return plan(input);
    };
    input.clean = acoustics.confirmed_clean.clone();
    let Some(evidence) = &acoustics.clean_evidence else {
        return plan(input);
    };
    let base = plan(input.clone())?;
    let clean = derive_clean_handles_from_ranges_with_fade(
        evidence,
        wait_drops(ready).collect(),
        &base,
        fade,
    )
    .map_err(invalid)?;
    if clean.spans().is_empty() {
        return Ok(base);
    }
    input.clean = input.clean.union(&clean).map_err(invalid)?;
    plan(input)
}

type LanePlan = (
    TimelineIr,
    Vec<[i64; 2]>,
    Option<otohane_io::timeline_v3::EdgeEvidence>,
);

pub(crate) fn lane_plan(
    track: &PreparedTrack,
    work: &Work,
    root: &Path,
    id: ContentHash,
    ready: &ReadyEditLedgerV3,
    program_clock: Clock<Program>,
    cache: &PassCache,
) -> Result<LanePlan, crate::pass::VoicePassError> {
    let archive = load_analysis(root, &track.snapshot, id)?;
    let input = voice_input(track, program_clock, GainDb::unity());
    let (plan, overlap) = plan_track(track, work, &archive, ready, input, cache, None)?;
    let mut quiet = Vec::new();
    if let Some(a) = &archive.acoustics {
        let timing = prepare_track_timing(track, &archive, ready, cache, None, true)?;
        let observed = timing
            .raw_pause_quiet
            .ok_or_else(|| invalid("missing lane quiet evidence"))?;
        let mut safe = a
            .quiet
            .intersection(&a.measured)
            .and_then(|s| s.difference(&a.protected))
            .and_then(|s| s.intersection(&observed.pause_quiet))
            .and_then(|s| s.difference(&observed.channel_active))
            .map_err(invalid)?;
        let performances=ready.ledger().resolved_segments().filter_map(|(seg,r)|matches!(&seg.kind,SegmentKindV3::Use{performance_lines,..} if !performance_lines.is_empty()).then_some(r)).collect();
        safe = safe
            .difference(&DisjointSpans::new(safe.clock(), performances).map_err(invalid)?)
            .map_err(invalid)?;
        quiet = safe
            .spans()
            .iter()
            .map(|r| [r.start().value(), r.end().value()])
            .collect();
    }
    Ok((
        apply_voice_fades(plan.ir, work, &archive, ready, &overlap)?,
        quiet,
        archive
            .acoustics
            .map(|a| [a.measured, a.quiet, a.protected]),
    ))
}

pub(super) fn apply_voice_fades(
    ir: TimelineIr,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    overlap: &BTreeSet<String>,
) -> io::Result<TimelineIr> {
    let overrides = ready.ledger().crossfade_overrides();
    match &archive.acoustics {
        Some(acoustics) => ir
            .with_cal10_script_joins_and_config(
                &acoustics.measured,
                &acoustics.quiet,
                &acoustics.protected,
                overrides,
                overlap,
                &fade_config(work),
            )
            .map_err(invalid),
        None => ir.with_seam_crossfades(overrides).map_err(invalid),
    }
}

pub(super) fn plan_track(
    track: &PreparedTrack,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    mut input: VoicePlanInput,
    pause_cache: &PassCache,
    context: Option<&PreparationContext>,
) -> io::Result<(PausePlan, BTreeSet<String>)> {
    let snapshot = &track.snapshot;
    let targets = track.script.pause_targets()?;
    let pause_bounds = pause_bounds_from_work(work);
    let Some(acoustics) = archive
        .acoustics
        .as_ref()
        .filter(|_| pause_bounds.is_some() || !targets.is_empty())
    else {
        if !targets.is_empty() {
            return Err(invalid(
                "script pause or transition requires measured voice timing",
            ));
        }
        return Ok((
            PausePlan {
                ir: make_voice_plan_with_work(snapshot, work, archive, ready, input)?,
                kept: vec![],
            },
            BTreeSet::new(),
        ));
    };
    let timing = prepare_track_timing(track, archive, ready, pause_cache, context, true)?;
    let (mut split_points, source_targets, overlap_starts) =
        collect_pause_targets(&targets, ready, &archive.analysis.dialogue_positions)?;
    input.split_points.append(&mut split_points);
    let ir = make_voice_plan_with_work(snapshot, work, archive, ready, input)?;
    let observed = timing
        .raw_pause_quiet
        .as_ref()
        .ok_or_else(|| invalid("pause bounds audio.edit observation was not prepared"))?;
    let speech = merge_source_spans(
        observed.pause_quiet.clock(),
        archive
            .analysis
            .source_asr
            .as_deref()
            .unwrap_or_default()
            .iter()
            .map(|seg| seg.range)
            .chain(
                archive
                    .analysis
                    .dialogue_positions
                    .values()
                    .flatten()
                    .copied(),
            )
            .collect(),
    )?;
    let pause_quiet = observed
        .pause_quiet
        .intersection(&acoustics.measured)
        .and_then(|measured| measured.difference(&speech))
        .map_err(invalid)?;
    let overlap = ir
        .items()
        .iter()
        .filter_map(|item| item.voice())
        .filter(|clip| overlap_starts.contains(&clip.source().start().value()))
        .map(|clip| clip.id().to_owned())
        .collect();
    let mut voice = plan_pauses(
        track,
        archive,
        acoustics,
        ready,
        &ir,
        pause_bounds,
        &source_targets,
        &pause_quiet,
    )?;
    if ready.ledger().binding().voice().speaker.is_some() {
        return Ok((voice, overlap));
    }
    let splits = se_program::se_split_points(
        track,
        ready,
        &voice.ir,
        &archive.analysis.dialogue_positions,
        timing.evidence(archive),
    )?;
    voice.split_voice_at(&splits).map_err(invalid)?;
    Ok((voice, overlap))
}

#[expect(
    clippy::too_many_arguments,
    reason = "The split planner uses independent authored constraints and source/program evidence"
)]
pub(super) fn add_program_splits(
    track: &PreparedTrack,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    input: &mut VoicePlanInput,
    base: &TimelineIr,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> io::Result<bool> {
    if archive.acoustics.is_some()
        && (pause_bounds_from_work(work).is_some() || !track.script.pause_targets()?.is_empty())
    {
        return Ok(false);
    }
    let timing = prepare_track_timing(track, archive, ready, cache, context, false)?;
    let splits = se_program::se_split_points(
        track,
        ready,
        base,
        &archive.analysis.dialogue_positions,
        timing.evidence(archive),
    )?;
    se_program::apply_se_splits(input, base, &splits)
}

pub(in crate::pass) fn validate_crossfade_geometry_cached(
    track: &PreparedTrack,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    program_clock: Clock<Program>,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> io::Result<()> {
    let mut input = voice_input(track, program_clock, GainDb::unity());
    let (base, overlap) = plan_track(track, work, archive, ready, input.clone(), cache, context)?;
    let base = base.ir;
    let ir = if add_program_splits(
        track, work, archive, ready, &mut input, &base, cache, context,
    )? {
        make_voice_plan_with_work(&track.snapshot, work, archive, ready, input)?
    } else {
        base
    };
    let timing = prepare_track_timing(track, archive, ready, cache, context, false)?;
    let program = se_program::plan(
        track,
        ready,
        ir,
        None,
        &archive.analysis.dialogue_positions,
        timing.evidence(archive),
    )?;
    apply_voice_fades(program.ir, work, archive, ready, &overlap)?;
    Ok(())
}
