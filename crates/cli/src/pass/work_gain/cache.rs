use super::{
    apply_voice_fades, pauses::pause_bounds_from_work, plan_track, timing::PauseQuietKey,
    voice_input, ObservedEditTiming,
};
use crate::pass::{analysis::LoadedAnalysis, edit};
use crate::util::invalid;
use otohane_foundation::single_flight::SingleFlight;
use otohane_io::work::{PreparationContext, PreparedTrack, Work};
use otohane_plan::{
    edit_v3::ReadyEditLedgerV3,
    pause_bounds::PausePlan,
    se::GainDb,
    snapshot::ContentHash,
    time::{Clock, Program},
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
    program_clock: Clock<Program>,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> io::Result<PausePlan> {
    let key = retained_plan_key(track, archive.analysis_id, ready, program_clock, work)?;
    let compute = || {
        let input = voice_input(track, program_clock, GainDb::unity());
        let (mut voice, overlap) = plan_track(track, work, archive, ready, input, cache, context)?;
        voice.ir = apply_voice_fades(voice.ir, work, archive, ready, &overlap)?;
        Ok::<_, io::Error>(voice)
    };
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
    program_clock: Clock<Program>,
    work: &Work,
) -> io::Result<RetainedPlanKey> {
    let mut plan = Sha256::new();
    plan.update(b"otohane.retained-plan-inputs.v1\0");
    plan.update(program_clock.id().to_le_bytes());
    plan.update(program_clock.rate().hz().to_le_bytes());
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
    Ok(RetainedPlanKey {
        snapshot_sha256: track.snapshot.identity(),
        analysis_id,
        decisions_sha256: edit::identity(ready.ledger())?,
        plan_inputs_sha256,
        build_settings_sha256: track.build_settings_sha256,
    })
}
