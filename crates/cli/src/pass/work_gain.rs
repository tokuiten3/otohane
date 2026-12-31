mod cache;
#[cfg(test)]
#[path = "../../tests/pass/pause_bounds.rs"]
mod pause_bounds_soundcraft;
mod pauses;
mod review;
#[cfg(test)]
mod tests;
mod timing;
mod voice;

use crate::pass::{analysis::load_analysis, edit, se_program::PlannedSe, VoicePassOptions};
use crate::util::invalid;
pub(crate) use cache::PassCache;
use otohane_io::work::PreparedTrack;
use otohane_plan::{
    decisions::Id,
    edit::GainReference,
    edit_v3::ReadyEditLedgerV3,
    gain_plan::{GainInputIssue, GainOutcome, GainPlan, RetainedVoice},
    measurement::{MeasurementResult, MeasurementState},
    pause_bounds::{KeptPause, KeptPauseReason, PausePlan},
    se::GainDb,
    snapshot::{ContentHash, InputSnapshot},
    time::{Clock, Program},
};
use otohane_render::{
    gain::{
        measure_track_gain_with_reference_cached, measure_work_gain_for_work_cached,
        RetainedGainCache, RetainedTrack,
    },
    voice_build::{BuildStage, VoiceBuildError},
};
pub(super) use review::check_offset_boost;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, io, path::Path, sync::Arc};
pub(crate) use voice::lane_plan;
pub(super) use voice::VoicePlanner;

pub(super) const MAX_OFFSET_BOOST_DB: f64 = 6.0;

pub struct WorkGainTrack<'a> {
    pub track: &'a PreparedTrack,
    pub analysis_root: &'a Path,
    pub analysis_id: ContentHash,
    pub edit: &'a ReadyEditLedgerV3,
    pub program_clock: Clock<Program>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum GainReferencePolicy {
    FreezeIfMissing,
    RequireFrozen,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct GainReceipt {
    pub median_lufs: f64,
    pub common_gain_db: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_reference: Option<GainReference>,
    pub tracks: BTreeMap<String, TrackGainReceipt>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TrackGainReceipt {
    snapshot_sha256: String,
    analysis_id: String,
    decisions_sha256: Option<String>,
    retained_ir_sha256: String,
    retained_pcm_sha256: String,
    integrated_lufs: f64,
    sample_peak_dbfs: f64,
    offset_db: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) applied_gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    kept_pauses: Vec<KeptPauseReceipt>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct KeptPauseReceipt {
    left_item_idx: usize,
    reason: String,
}

struct RetainedPlan<'a> {
    snapshot: &'a InputSnapshot,
    voice: Arc<PausePlan>,
    analysis: ContentHash,
    decisions: ContentHash,
}

struct WorkGain {
    gain: GainPlan,
    measurements: Vec<MeasurementResult<RetainedVoice>>,
    reference: Option<GainReference>,
    frozen: Option<GainReference>,
}

fn stopped(source: io::Error) -> VoiceBuildError {
    VoiceBuildError::Stopped {
        stage: BuildStage::Gain,
        source,
    }
}

pub(super) fn resolve(
    planner: VoicePlanner<'_>,
    options: &VoicePassOptions<'_>,
    reference_policy: GainReferencePolicy,
) -> Result<(PlannedSe, GainReceipt, Option<GainReference>), VoiceBuildError> {
    let not_run = VoiceBuildError::NotRun;
    let snapshot = &planner.track.snapshot;
    let mut plans = vec![retained_track(snapshot, planner, options.work_root).map_err(not_run)?];
    let target_lufs = planner.work.resolved_settings.editing.voice.target_lufs;
    if target_lufs.is_none() {
        for extra in options.work_gain_tracks {
            let snapshot = &extra.track.snapshot;
            let archive = load_analysis(extra.analysis_root, snapshot, extra.analysis_id)
                .map_err(|error| not_run(invalid(error)))?;
            let planner = VoicePlanner {
                track: extra.track,
                archive: &archive,
                ready: extra.edit,
                program_clock: extra.program_clock,
                ..planner
            };
            plans.push(retained_track(snapshot, planner, options.work_root).map_err(not_run)?);
        }
    }
    let WorkGain {
        gain,
        measurements,
        reference,
        frozen,
    } = measure_gain(planner, options, &plans, reference_policy)?;
    let selected = snapshot.source_binding().track_id();
    let (voice_gain, tracks) =
        track_receipts(&plans, &measurements, &gain, selected).map_err(stopped)?;
    let program = planner.program(voice_gain, Some(&gain))?;
    Ok((
        program,
        GainReceipt {
            median_lufs: gain.median_lufs,
            common_gain_db: gain.common_gain.db(),
            gain_reference: reference,
            tracks,
        },
        frozen,
    ))
}

fn retained_track<'a>(
    snapshot: &'a InputSnapshot,
    planner: VoicePlanner<'_>,
    work_root: &Path,
) -> io::Result<RetainedPlan<'a>> {
    let voice = planner.retained_plan()?;
    let decisions = otohane_io::work::load_track_decisions(
        work_root,
        snapshot.source_binding().track_id().as_str(),
    )?;
    let ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
        planner.ready.ledger().clone(),
        decisions.as_ref(),
    )?;
    Ok(RetainedPlan {
        snapshot,
        voice,
        analysis: planner.archive.analysis_id,
        decisions: edit::identity(&ledger)?,
    })
}

fn measure_gain(
    planner: VoicePlanner<'_>,
    options: &VoicePassOptions<'_>,
    plans: &[RetainedPlan<'_>],
    reference_policy: GainReferencePolicy,
) -> Result<WorkGain, VoiceBuildError> {
    let not_run = VoiceBuildError::NotRun;
    let VoicePlanner {
        work,
        cache,
        context,
        ..
    } = planner;
    let tracks: Vec<_> = plans
        .iter()
        .map(|plan| RetainedTrack {
            snapshot: plan.snapshot,
            ir: &plan.voice.ir,
        })
        .collect();
    let editorial_binding = plans
        .iter()
        .map(|plan| {
            let mut digest = Sha256::new();
            digest.update(b"otohane.retained-voice-edit-state.v1\0");
            digest.update(plan.analysis.as_bytes());
            digest.update(plan.decisions.as_bytes());
            let hash =
                ContentHash::parse_hex(&format!("{:x}", digest.finalize())).map_err(invalid)?;
            Ok((
                plan.snapshot.source_binding().track_id().as_str().into(),
                hash,
            ))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()
        .map_err(not_run)?;
    let state = options.output.join(work.state_dir_name());
    let existing = otohane_io::work::load_gain_reference(&state.join("gain-reference.json"))
        .map_err(not_run)?;
    let summary_root = state.join("retained-gain");
    let summaries = Some(RetainedGainCache {
        root: &summary_root,
        editorial_binding: &editorial_binding,
        publish: reference_policy == GainReferencePolicy::FreezeIfMissing,
    });
    let verified = context.map(|context| context.verified_sources());
    let Some(target) = work.resolved_settings.editing.voice.target_lufs else {
        if existing.is_some() {
            return Err(stopped(invalid(
                "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
            )));
        }
        let evidence = measure_work_gain_for_work_cached(
            work,
            &tracks,
            summaries,
            &cache.retained_measurements,
            verified,
        )
        .map_err(stopped)?;
        return Ok(WorkGain {
            gain: ready_gain(evidence.outcome)?,
            measurements: evidence.measurements,
            reference: None,
            frozen: None,
        });
    };
    match existing {
        None if reference_policy == GainReferencePolicy::RequireFrozen => {
            return Err(stopped(invalid(
                "frozen gain-reference.json is missing during published verification",
            )));
        }
        Some(existing) if (existing.output_lufs - target).abs() > 1e-6 => {
            return Err(stopped(invalid(format!(
                "editing.voice.target_lufs ({target}) differs from frozen gain-reference.json ({})",
                existing.output_lufs
            ))));
        }
        _ => {}
    }
    let evidence = measure_track_gain_with_reference_cached(
        work,
        &tracks[0],
        target,
        existing.as_ref(),
        summaries,
        &cache.retained_measurements,
        verified,
    )
    .map_err(stopped)?;
    Ok(WorkGain {
        gain: ready_gain(evidence.outcome)?,
        measurements: evidence.measurements,
        reference: evidence.reference,
        frozen: evidence.reference.filter(|_| existing.is_none()),
    })
}

fn ready_gain(outcome: GainOutcome) -> Result<GainPlan, VoiceBuildError> {
    match outcome {
        GainOutcome::Ready(gain) => Ok(gain),
        GainOutcome::InvalidInputs { issues }
            if !issues.iter().any(|issue| {
                matches!(
                    issue,
                    GainInputIssue::Unmeasured { .. }
                        | GainInputIssue::Inaudible { .. }
                        | GainInputIssue::StopFinding { .. }
                        | GainInputIssue::NotApplicable { .. }
                )
            }) =>
        {
            Err(VoiceBuildError::NotRun(invalid(format!(
                "CAL-03: {issues:?}"
            ))))
        }
        failure => Err(stopped(invalid(format!(
            "CAL-03 gain stopped: {failure:?}"
        )))),
    }
}

fn track_receipts(
    plans: &[RetainedPlan<'_>],
    measurements: &[MeasurementResult<RetainedVoice>],
    gain: &GainPlan,
    selected: &Id,
) -> io::Result<(GainDb, BTreeMap<String, TrackGainReceipt>)> {
    let mut selected_gain = None;
    let mut receipts = BTreeMap::new();
    for (plan, (measurement, applied)) in plans.iter().zip(measurements.iter().zip(&gain.tracks)) {
        let target = measurement.context().target();
        let MeasurementState::Measured(value) = measurement.state() else {
            return Err(invalid("CAL-03 gain requires a measured voice"));
        };
        let track = plan.snapshot.source_binding().track_id();
        if track != &applied.track_id {
            return Err(invalid("CAL-03 gain does not match the measured track"));
        }
        if track == selected {
            selected_gain = Some(applied.voice_gain);
        }
        receipts.insert(
            track.as_str().into(),
            TrackGainReceipt {
                snapshot_sha256: target.snapshot_id().to_hex(),
                analysis_id: plan.analysis.to_hex(),
                decisions_sha256: (track != selected).then(|| plan.decisions.to_hex()),
                retained_ir_sha256: target.ir_hash().to_hex(),
                retained_pcm_sha256: target.pcm_hash().to_hex(),
                integrated_lufs: value.integrated_lufs.value(),
                sample_peak_dbfs: value.sample_peak_dbfs.value(),
                offset_db: applied.offset_db,
                applied_gain_db: Some(applied.voice_gain.db()),
                kept_pauses: pause_receipts(&plan.voice.kept),
            },
        );
    }
    let selected_gain =
        selected_gain.ok_or_else(|| invalid("CAL-03 did not return selected track gain"))?;
    Ok((selected_gain, receipts))
}

fn pause_receipts(kept: &[KeptPause]) -> Vec<KeptPauseReceipt> {
    kept.iter()
        .map(|pause| KeptPauseReceipt {
            left_item_idx: pause.left_item_idx,
            reason: match pause.reason {
                KeptPauseReason::NonQuietBreath => "kept_non_quiet_breath",
                KeptPauseReason::ContinuousSe => "kept_continuous_se",
                KeptPauseReason::MidLine => "kept_mid_line",
            }
            .into(),
        })
        .collect()
}
