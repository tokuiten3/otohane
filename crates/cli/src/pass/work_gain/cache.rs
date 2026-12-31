use super::{
    apply_voice_fades, pauses::pause_bounds_from_work, plan_track, timing::PauseQuietKey,
    ObservedEditTiming,
};
use crate::pass::{analysis::LoadedAnalysis, edit};
use crate::util::invalid;
use otohane_foundation::single_flight::SingleFlight;
use otohane_io::work::{PreparationContext, PreparedTrack, Work};
use otohane_plan::{
    edit_v3::{ReadyEditLedgerV3, VoicePlanInput},
    pause_bounds::PausePlan,
    se::GainDb,
    snapshot::ContentHash,
};
use otohane_render::gain::RetainedMeasurementCache;
use sha2::{Digest, Sha256};
use std::io;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct RetainedPlanKey {
    snapshot_sha256: ContentHash,
    analysis_id: ContentHash,
    decisions_sha256: ContentHash,
    plan_inputs_sha256: ContentHash,
    build_settings_sha256: ContentHash,
}

#[derive(Debug, Default)]
pub(crate) struct PassCache {
    pub(super) pause_quiet: SingleFlight<PauseQuietKey, ObservedEditTiming>,
    retained_plans: SingleFlight<RetainedPlanKey, PausePlan>,
    pub(crate) retained_measurements: RetainedMeasurementCache,
}

pub(super) fn retained_plan(
    track: &PreparedTrack,
    work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    plan: &VoicePlanInput,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> io::Result<PausePlan> {
    let input = VoicePlanInput {
        gain: GainDb::unity(),
        ..plan.clone()
    };
    let key = retained_plan_key(track, archive.analysis_id, ready, &input, work)?;
    let compute = || {
        let (mut voice, overlap) = plan_track(track, work, archive, ready, input, cache, context)?;
        voice.ir = apply_voice_fades(
            voice.ir,
            work,
            archive,
            ready,
            plan.seam_requests.is_empty(),
            &overlap,
        )?;
        Ok::<_, io::Error>(voice)
    };
    let Some(key) = key else { return compute() };
    let cached = match cache.retained_plans.get_ready(&key) {
        Some(plan) => plan,
        None => cache.retained_plans.get_or_try_init(key, compute)?,
    };
    Ok(PausePlan {
        ir: cached.ir.clone(),
        kept: cached.kept.clone(),
    })
}

fn retained_plan_key(
    track: &PreparedTrack,
    analysis_id: ContentHash,
    ready: &ReadyEditLedgerV3,
    input: &VoicePlanInput,
    work: &Work,
) -> io::Result<Option<RetainedPlanKey>> {
    if !input.seam_requests.is_empty() {
        return Ok(None);
    }
    let mut plan = Sha256::new();
    plan.update(b"otohane.retained-plan-inputs.v1\0");
    plan.update(input.program_clock.id().to_le_bytes());
    plan.update(input.program_clock.rate().hz().to_le_bytes());
    plan.update(input.clean.spans().len().to_le_bytes());
    for span in input.clean.spans() {
        plan.update(span.start().value().to_le_bytes());
        plan.update(span.end().value().to_le_bytes());
    }
    plan.update(input.split_points.len().to_le_bytes());
    for point in &input.split_points {
        plan.update(point.clock().id().to_le_bytes());
        plan.update(point.clock().rate().hz().to_le_bytes());
        plan.update(point.value().to_le_bytes());
    }
    plan.update(input.gain.db().to_bits().to_le_bytes());
    if let Some(config) = pause_bounds_from_work(work) {
        plan.update(config.min_s.to_bits().to_le_bytes());
        plan.update(config.max_s.to_bits().to_le_bytes());
    }
    let fade = work.resolved_settings.editing.fade;
    for ms in [
        fade.cut_in_ms,
        fade.cut_out_ms,
        fade.quiet_crossfade_ms,
        fade.nondialogue_crossfade_ms,
        fade.sounding_crossfade_ms,
    ] {
        plan.update(ms.to_bits().to_le_bytes());
    }
    let plan_inputs_sha256 =
        ContentHash::parse_hex(&format!("{:x}", plan.finalize())).map_err(invalid)?;
    Ok(Some(RetainedPlanKey {
        snapshot_sha256: track.snapshot.identity(),
        analysis_id,
        decisions_sha256: edit::identity(ready.ledger())?,
        plan_inputs_sha256,
        build_settings_sha256: track.build_settings_sha256,
    }))
}
