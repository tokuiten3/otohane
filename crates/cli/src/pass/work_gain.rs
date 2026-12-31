#[cfg(test)]
use otohane_io::script::LineKind;
#[cfg(test)]
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    time::Source,
};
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

use crate::pass::{
    analysis::{load_analysis, LoadedAnalysis},
    edit,
    se_program::{self, PlannedSe},
    se_spacing_activity::SpacingActivity,
    VoicePassOptions,
};
use crate::util::invalid;
use cache::retained_plan;
pub(crate) use cache::PassCache;
use otohane_io::work::{PreparationContext, PreparedTrack, Work};
use otohane_plan::{
    edit::GainReference,
    edit_v3::{ReadyEditLedgerV3, VoicePlanInput},
    gain_plan::{GainInputIssue, GainOutcome},
    measurement::MeasurementState,
    pause_bounds::{KeptPause, KeptPauseReason},
    snapshot::{ContentHash, InputSnapshot},
    timeline::TimelineIr,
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
pub(super) use timing::{prepare_track_timing, ObservedEditTiming};

pub(crate) use voice::lane_plan;
pub(super) use voice::validate_crossfade_geometry_cached;
use voice::{add_program_splits, apply_voice_fades, make_voice_plan_with_work, plan_track};

pub(super) const MAX_OFFSET_BOOST_DB: f64 = 6.0;

pub(super) struct TrackTimingActivity {
    raw_pause_quiet: Option<Arc<ObservedEditTiming>>,
    spacing: Option<SpacingActivity>,
}

pub struct WorkGainTrack<'a> {
    pub track: &'a PreparedTrack,
    pub analysis_root: &'a Path,
    pub analysis_id: ContentHash,
    pub edit: &'a ReadyEditLedgerV3,
    pub plan: VoicePlanInput,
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
    ir: TimelineIr,
    analysis: ContentHash,
    decisions: ContentHash,
    publish_decisions: bool,
    kept_pauses: Vec<KeptPauseReceipt>,
}

#[expect(
    clippy::too_many_arguments,
    reason = "Gain resolution binds separate authored policy, timeline and measured level evidence"
)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "Preserved for existing pause_bounds test caller alongside resolve_cached_with_reference"
    )
)]
pub(super) fn resolve_cached(
    track: &PreparedTrack,
    work: &Work,
    archived: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    options: &VoicePassOptions<'_>,
    publish_summary: bool,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> Result<(PlannedSe, GainReceipt), VoiceBuildError> {
    let (program, receipt, _) = resolve_cached_with_reference(
        track,
        work,
        archived,
        ready,
        options,
        publish_summary,
        GainReferencePolicy::FreezeIfMissing,
        cache,
        context,
    )?;
    Ok((program, receipt))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Gain resolution binds separate authored policy, timeline and measured level evidence"
)]
pub(super) fn resolve_cached_with_reference(
    track: &PreparedTrack,
    work: &Work,
    archived: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    options: &VoicePassOptions<'_>,
    publish_summary: bool,
    reference_policy: GainReferencePolicy,
    cache: &PassCache,
    context: Option<&PreparationContext>,
) -> Result<(PlannedSe, GainReceipt, Option<GainReference>), VoiceBuildError> {
    let snapshot = &track.snapshot;
    let not_run = VoiceBuildError::NotRun;
    let stop = |source| VoiceBuildError::Stopped {
        stage: BuildStage::Gain,
        source,
    };
    let selected = retained_plan(track, work, archived, ready, &options.plan, cache, context)
        .map_err(not_run)?;
    let selected_decisions = otohane_io::work::load_track_decisions(
        options.work_root,
        snapshot.source_binding().track_id().as_str(),
    )
    .map_err(not_run)?;
    let selected_ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
        ready.ledger().clone(),
        selected_decisions.as_ref(),
    )
    .map_err(not_run)?;
    let selected_identity = edit::identity(&selected_ledger).map_err(not_run)?;
    let mut plans = vec![RetainedPlan {
        snapshot,
        ir: selected.ir,
        analysis: archived.analysis_id,
        decisions: selected_identity,
        publish_decisions: false,
        kept_pauses: pause_receipts(selected.kept),
    }];
    let target_lufs = work.resolved_settings.editing.voice.target_lufs;
    if target_lufs.is_none() {
        for extra in options.work_gain_tracks {
            let snapshot = &extra.track.snapshot;
            let archive = load_analysis(extra.analysis_root, snapshot, extra.analysis_id)
                .map_err(|error| not_run(invalid(error)))?;
            let voice = retained_plan(
                extra.track,
                work,
                &archive,
                extra.edit,
                &extra.plan,
                cache,
                context,
            )
            .map_err(not_run)?;
            let extra_decisions = otohane_io::work::load_track_decisions(
                options.work_root,
                snapshot.source_binding().track_id().as_str(),
            )
            .map_err(not_run)?;
            let extra_ledger = otohane_io::edit_v3::merge_track_decisions_heard_lines(
                extra.edit.ledger().clone(),
                extra_decisions.as_ref(),
            )
            .map_err(not_run)?;
            let identity = edit::identity(&extra_ledger).map_err(not_run)?;
            plans.push(RetainedPlan {
                snapshot,
                ir: voice.ir,
                analysis: extra.analysis_id,
                decisions: identity,
                publish_decisions: true,
                kept_pauses: pause_receipts(voice.kept),
            });
        }
    }
    let tracks: Vec<_> = plans
        .iter()
        .map(|plan| RetainedTrack {
            snapshot: plan.snapshot,
            ir: &plan.ir,
        })
        .collect();
    let editorial_binding = plans
        .iter()
        .map(|plan| {
            let decisions = plan.decisions;
            let mut digest = Sha256::new();
            digest.update(b"otohane.retained-voice-edit-state.v1\0");
            digest.update(plan.analysis.as_bytes());
            digest.update(decisions.as_bytes());
            let hash =
                ContentHash::parse_hex(&format!("{:x}", digest.finalize())).map_err(invalid)?;
            Ok((
                plan.snapshot.source_binding().track_id().as_str().into(),
                hash,
            ))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()
        .map_err(not_run)?;
    let gain_cache_root = options
        .output
        .join(work.state_dir_name())
        .join("retained-gain");
    let (outcome, measurements, effective_reference, frozen_reference) = if let Some(target) =
        target_lufs
    {
        let reference_path = options
            .output
            .join(work.state_dir_name())
            .join("gain-reference.json");
        let existing_reference =
            otohane_io::work::load_gain_reference(&reference_path).map_err(not_run)?;
        match (reference_policy, existing_reference) {
            (GainReferencePolicy::RequireFrozen, None) => {
                return Err(stop(invalid(
                    "frozen gain-reference.json is missing during published verification",
                )));
            }
            (_, Some(existing)) if (existing.output_lufs - target).abs() > 1e-6 => {
                return Err(stop(invalid(format!(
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
            existing_reference.as_ref(),
            Some(RetainedGainCache {
                root: &gain_cache_root,
                editorial_binding: &editorial_binding,
                publish: publish_summary,
            }),
            &cache.retained_measurements,
            context.map(|context| context.verified_sources()),
        )
        .map_err(stop)?;
        let effective = existing_reference.or(evidence.reference);
        let pending_freeze = existing_reference
            .is_none()
            .then_some(evidence.reference)
            .flatten();
        (
            evidence.outcome,
            evidence.measurements,
            effective,
            pending_freeze,
        )
    } else {
        let reference_path = options
            .output
            .join(work.state_dir_name())
            .join("gain-reference.json");
        if otohane_io::work::load_gain_reference(&reference_path)
            .map_err(not_run)?
            .is_some()
        {
            return Err(stop(invalid(
                "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
            )));
        }
        let evidence = measure_work_gain_for_work_cached(
            work,
            &tracks,
            Some(RetainedGainCache {
                root: &gain_cache_root,
                editorial_binding: &editorial_binding,
                publish: publish_summary,
            }),
            &cache.retained_measurements,
            context.map(|context| context.verified_sources()),
        )
        .map_err(stop)?;
        (evidence.outcome, evidence.measurements, None, None)
    };
    let gain = match outcome {
        GainOutcome::Ready(gain) => gain,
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
            return Err(not_run(invalid(format!("CAL-03: {issues:?}"))))
        }
        failure => return Err(stop(invalid(format!("CAL-03 gain stopped: {failure:?}")))),
    };
    let mut applied = None;
    let mut receipt = BTreeMap::new();
    for (input, (voice, applied_track)) in
        plans.into_iter().zip(measurements.iter().zip(&gain.tracks))
    {
        let target = voice.context().target();
        let MeasurementState::Measured(value) = voice.state() else {
            return Err(stop(invalid("CAL-03 gain requires a measured voice")));
        };
        let track = input.snapshot.source_binding().track_id();
        if track != &applied_track.track_id {
            return Err(stop(invalid(
                "CAL-03 gain does not match the measured track",
            )));
        }
        if track == snapshot.source_binding().track_id() {
            applied = Some(applied_track.voice_gain);
        }
        let ir_hash = target
            .ir_hash()
            .ok_or_else(|| stop(invalid("missing retained voice IR hash")))?;
        let pcm_hash = target
            .pcm_hash()
            .ok_or_else(|| stop(invalid("missing retained voice PCM hash")))?;
        receipt.insert(
            track.as_str().into(),
            TrackGainReceipt {
                snapshot_sha256: target.snapshot_id().to_hex(),
                analysis_id: input.analysis.to_hex(),
                decisions_sha256: input.publish_decisions.then(|| input.decisions.to_hex()),
                retained_ir_sha256: ir_hash.to_hex(),
                retained_pcm_sha256: pcm_hash.to_hex(),
                integrated_lufs: value.integrated_lufs.value(),
                sample_peak_dbfs: value.sample_peak_dbfs.value(),
                offset_db: applied_track.offset_db,
                applied_gain_db: Some(applied_track.voice_gain.db()),
                kept_pauses: input.kept_pauses,
            },
        );
    }
    let gain_db =
        applied.ok_or_else(|| stop(invalid("CAL-03 did not return selected track gain")))?;
    let mut input = VoicePlanInput {
        gain: gain_db,
        ..options.plan.clone()
    };
    let (base, overlap) =
        plan_track(track, work, archived, ready, input.clone(), cache, context).map_err(stop)?;
    let base = base.ir;
    let ir = if add_program_splits(
        track, work, archived, ready, &mut input, &base, cache, context,
    )
    .map_err(not_run)?
    {
        make_voice_plan_with_work(snapshot, work, archived, ready, input).map_err(stop)?
    } else {
        base
    };
    let timing = prepare_track_timing(track, work, archived, ready, cache, context, false)
        .map_err(not_run)?;
    let mut program = se_program::plan(
        track,
        ready,
        ir,
        Some(&gain),
        &archived.analysis.dialogue_positions,
        timing.evidence(archived),
    )
    .map_err(not_run)?;
    program.ir = apply_voice_fades(
        program.ir,
        work,
        archived,
        ready,
        options.plan.seam_requests.is_empty(),
        &overlap,
    )
    .map_err(|error| {
        if ready.ledger().seam_crossfades().is_empty() {
            stop(error)
        } else {
            not_run(error)
        }
    })?;
    Ok((
        program,
        GainReceipt {
            median_lufs: gain.median_lufs,
            common_gain_db: gain.common_gain.db(),
            gain_reference: effective_reference,
            tracks: receipt,
        },
        frozen_reference,
    ))
}

fn pause_receipts(kept: Vec<KeptPause>) -> Vec<KeptPauseReceipt> {
    kept.into_iter()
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
