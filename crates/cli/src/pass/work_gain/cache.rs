use super::{
    pauses::pause_bounds_from_work,
    timing::{ObservedEditTiming, PauseQuietKey},
    VoicePlanner,
};
use crate::pass::edit;
use crate::util::invalid;
use otohane_foundation::single_flight::SingleFlight;
use otohane_plan::{pause_bounds::PausePlan, se::GainDb, snapshot::ContentHash};
use otohane_render::gain::RetainedMeasurementCache;
use sha2::{Digest, Sha256};
use std::{io, sync::Arc};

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

impl VoicePlanner<'_> {
    pub(super) fn retained_plan(self) -> io::Result<Arc<PausePlan>> {
        let key = self.retained_plan_key()?;
        if let Some(plan) = self.cache.retained_plans.get_ready(&key) {
            return Ok(plan);
        }
        self.cache.retained_plans.get_or_try_init(key, || {
            let voice = self.plan_track(GainDb::unity())?;
            Ok(PausePlan {
                ir: self.with_fades(voice.pauses.ir, &voice.overlap)?,
                kept: voice.pauses.kept,
            })
        })
    }

    fn retained_plan_key(self) -> io::Result<RetainedPlanKey> {
        let mut plan = Sha256::new();
        plan.update(b"otohane.retained-plan-inputs.v1\0");
        plan.update(self.program_clock.id().to_le_bytes());
        plan.update(self.program_clock.rate().hz().to_le_bytes());
        if let Some(config) = pause_bounds_from_work(self.work) {
            plan.update(config.min_s.to_bits().to_le_bytes());
            plan.update(config.max_s.to_bits().to_le_bytes());
        }
        let fade = self.work.resolved_settings.editing.fade;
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
            snapshot_sha256: self.track.snapshot.identity(),
            analysis_id: self.archive.analysis_id,
            decisions_sha256: edit::identity(self.ready.ledger())?,
            plan_inputs_sha256,
            build_settings_sha256: self.track.build_settings_sha256,
        })
    }
}
