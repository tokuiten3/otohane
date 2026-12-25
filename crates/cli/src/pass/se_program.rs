mod bindings;
mod continuous;
mod layers;
mod spacing;
mod speaker;
#[cfg(test)]
mod tests;
use crate::commands::util::{ensure, InvalidResultExt};
use crate::pass::invalid;
pub(super) use bindings::bind_ledger_anchors;
use bindings::{active_cues, bind_se_anchors, pan_voice_mismatch};
use layers::{select_layers, validated_binding, GainAdjustments};
use otohane_io::{
    script::{CueMode, Line},
    work::PreparedTrack,
};
use otohane_plan::decisions::Severity;
use otohane_plan::{
    decisions::{PointEdge, SourcePoint},
    edit_v3::ReadyEditLedgerV3,
    gain_plan::GainPlan,
    interval::SourceRange,
    se::{GainDb, Pan, SePlacementId},
    se_plan::{self, Anchor, Cue, Duration, SpacingReview},
    timeline::TimelineIr,
};
use serde::{Deserialize, Serialize};
pub(super) use spacing::{
    apply_se_splits, needs_spacing_activity, se_split_points, SeTimingEvidence,
};
use spacing::{cue_spaces, silence_insertion_is_safe, CueSpace};
pub(crate) use speaker::{speaker_effects, standalone_lengths};
use std::{collections::BTreeMap, io};

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SeStopReceipt {
    pub cue_id: String,
    pub linked_start: String,
    pub source_frame: i64,
    pub program_stop_frame: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_stop_anchor_frame: Option<i64>,
    pub placements: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InputDiagnostic {
    pub code: String,
    pub cue_id: String,
    pub line: usize,
    pub label: String,
    pub reason: String,
}

pub(super) struct PlannedSe {
    pub ir: TimelineIr,
    pub stops: Vec<SeStopReceipt>,
    pub overlaps: Vec<se_plan::Overlap>,
    pub spacing_reviews: Vec<SpacingReview>,
    pub diagnostics: Vec<InputDiagnostic>,
}

struct LinkedStop<'a> {
    id: &'a str,
    point: &'a SourcePoint,
    placements: Vec<SePlacementId>,
    post_roll: i64,
    switch_to: Option<&'a Line>,
}

pub(super) fn validate_for_check(
    track: &PreparedTrack,
    ready: &ReadyEditLedgerV3,
    ir: &TimelineIr,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
    evidence: SeTimingEvidence<'_>,
) -> io::Result<()> {
    let bindings = bind_se_anchors(track, ready, evidence, dialogue_positions)?;
    let mut adjustments = GainAdjustments::new(track);
    if bindings.bound.is_empty() {
        return adjustments.finish();
    }
    let labels = track
        .labels
        .as_ref()
        .ok_or_else(|| invalid("script SE has no bound labels"))?;
    let spaces = cue_spaces(track, &bindings, ready, ir, dialogue_positions, evidence)?;
    let mut verified_assets = std::collections::BTreeSet::new();
    let mut assets = BTreeMap::new();
    for (index, line, label, mode) in active_cues(&track.script.lines) {
        let binding = validated_binding(labels, label, mode, &mut verified_assets)?;
        if adjustments.needs_layer_validation(label) {
            select_layers(
                line,
                label,
                binding,
                ir.clock().rate(),
                &mut assets,
                &track.vocabulary,
                &mut adjustments,
            )?;
        }
        validate_cue_order(line, spaces.get(&index))?;
    }
    adjustments.finish()
}

fn validate_cue_order(line: &Line, space: Option<&CueSpace<'_>>) -> io::Result<()> {
    if let Some((reason, true)) = space.and_then(|space| space.review) {
        return Err(invalid(format!(
            "SE cue {} on line {}: {}",
            line.id, line.line_number, reason
        )));
    }
    Ok(())
}

pub(super) fn plan(
    track: &PreparedTrack,
    ready: &ReadyEditLedgerV3,
    ir: TimelineIr,
    gain: Option<&GainPlan>,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
    evidence: SeTimingEvidence<'_>,
) -> io::Result<PlannedSe> {
    let bindings = bind_se_anchors(track, ready, evidence, dialogue_positions)?;
    let mut adjustments = GainAdjustments::new(track);
    if bindings.bound.is_empty() {
        adjustments.finish()?;

        return Ok(PlannedSe {
            ir,
            stops: vec![],
            overlaps: vec![],
            spacing_reviews: vec![],
            diagnostics: vec![],
        });
    }
    let rate = ir.clock().rate();
    let id = track.snapshot.source_binding().track_id();
    let labels = track
        .labels
        .as_ref()
        .ok_or_else(|| invalid("script SE has no bound labels"))?;
    let spaces = cue_spaces(track, &bindings, ready, &ir, dialogue_positions, evidence)?;
    let mut assets = BTreeMap::new();
    let mut cues = Vec::new();
    let mut stops = BTreeMap::new();
    let mut timing = BTreeMap::new();
    let mut missing_spacing = Vec::new();
    let mut diagnostics = Vec::new();
    let mut verified_assets = std::collections::BTreeSet::new();
    for (index, line, label, mode) in active_cues(&track.script.lines) {
        let binding = validated_binding(labels, label, mode, &mut verified_assets)?;
        let word_db = match gain {
            Some(gain) => binding
                .word_gain_db(gain.median_lufs)
                .map_err(|error| invalid(format!("SE {label:?}: {error}")))?,
            None => Some(0.0),
        };
        if word_db.is_none() {
            diagnostics.push(InputDiagnostic {
                code: "se_word_gain_default".into(),
                cue_id: line.id.clone(),
                line: line.line_number,
                label: label.clone(),
                reason: "CAL-04 の語 gain が未指定のため 0 dB を使用".into(),
            });
        }
        let mut layers = select_layers(
            line,
            label,
            binding,
            rate,
            &mut assets,
            &track.vocabulary,
            &mut adjustments,
        )?;
        let event = track.script.events.get(&line.id);
        let override_pan = bindings.pans.get(line.id.as_str()).copied();
        let pan = override_pan.unwrap_or(
            Pan::new(
                event
                    .and_then(|e| e.pan)
                    .unwrap_or_else(|| binding.spatial_role.pan(event.and_then(|e| e.angle))),
            )
            .map_err(invalid)?,
        );
        if override_pan.is_none()
            && event.is_some_and(|e| e.pan.is_none() && e.angle.is_some())
            && matches!(
                &binding.spatial_role,
                otohane_io::se::SpatialRole::Named(otohane_io::se::SpatialName::FollowActor)
            )
            && pan.value() != 0.0
        {
            let point = &bindings.bound[line.id.as_str()];
            if pan_voice_mismatch(
                &track.edit_audio,
                [point.range().start().value(), point.range().end().value()],
                point.sample().value(),
                pan,
            )? {
                diagnostics.push(InputDiagnostic {
                    code: "se_pan_voice_mismatch".into(),
                    cue_id: line.id.clone(),
                    line: line.line_number,
                    label: label.clone(),
                    reason: "話者の定位と原音の左右エネルギー差が逆向きです".into(),
                });
            }
        }
        for layer in &mut layers {
            layer.pan = pan;
        }
        let space = spaces
            .get(&index)
            .ok_or_else(|| invalid("SE cue is missing resolved spacing"))?;
        if gain.is_none() {
            validate_cue_order(line, Some(space))?;
        }
        let duration = if *mode == CueMode::Start {
            let (_, stop, point) = space
                .stop
                .ok_or_else(|| invalid("continuous SE start lost its linked stop"))?;
            stops.insert(
                line.id.as_str(),
                LinkedStop {
                    id: &stop.id,
                    point,
                    placements: layers.iter().map(|layer| layer.id.clone()).collect(),
                    post_roll: space.post_roll,
                    switch_to: space.switch_to,
                },
            );
            Duration::Until {
                stop: anchor(point),
                post_roll: space.post_roll,
            }
        } else {
            Duration::Once
        };
        if let Some((reason, _)) = space.review {
            missing_spacing.push(SpacingReview {
                cue_id: line.id.clone(),
                reason,
            });
        }
        if let Some(cue_timing) = space.timing {
            timing.insert(line.id.clone(), cue_timing);
        }
        cues.push(Cue {
            physical: {
                let mut physical = binding.physical.clone();
                if let Some(owner) = event.and_then(|e| e.owner.as_ref()) {
                    physical.insert("actor".into(), owner.clone());
                }
                physical
            },
            id: line.id.clone(),
            track_id: id.clone(),
            anchor: anchor(&bindings.bound[line.id.as_str()]),
            duration,
            layers,
            word_gain: GainDb::new(word_db.unwrap_or(0.0)).or_invalid()?,
            spacing: space.spacing,
            spans_performed_sound: binding.spans_performed_sound,
            continuous_fades: space.continuous_fades,
        });
    }
    adjustments.finish()?;

    let can_insert =
        |at| silence_insertion_is_safe(&ir, at, evidence.acoustics, evidence.spacing_audible);
    let placed = match gain {
        Some(gain) => se_plan::plan_with_checked_spacing(
            &ir,
            id,
            &cues,
            &BTreeMap::new(),
            gain,
            &timing,
            can_insert,
        ),
        None => se_plan::plan_timing_only(&ir, id, &cues, &timing, can_insert),
    }
    .or_invalid()?;
    let by_id: BTreeMap<_, _> = placed
        .ir
        .se()
        .iter()
        .map(|p| (p.id().as_str(), p))
        .collect();
    let mut receipts = Vec::new();
    for (start, stop) in stops {
        let frame = resolve_program_point(&placed.ir, stop.point)?
            .ok_or_else(|| invalid("continuous SE stop is outside the retained source"))?;
        let end = frame.saturating_add(stop.post_roll).min(placed.ir.length());
        let incoming = stop
            .switch_to
            .map(|line| {
                by_id
                    .get(format!("se:{}:0", line.id).as_str())
                    .ok_or_else(|| invalid("SE switch lost its incoming placement"))
            })
            .transpose()?;
        let mut placements = Vec::new();
        for id in stop.placements {
            let placement = by_id
                .get(id.as_str())
                .ok_or_else(|| invalid("continuous SE stop lost a linked placement"))?;
            ensure!(
                placement.program().end().value() == end,
                "continuous SE placement differs from its linked stop"
            );
            if let Some(incoming) = incoming {
                let overlap = end - incoming.program().start().value();
                if overlap <= 0
                    || overlap != placement.fade_out_frames()
                    || overlap != incoming.fade_in_frames()
                {
                    return Err(invalid("SE switch fades differ from the planned overlap"));
                }
            }
            placements.push(id.as_str().into());
        }
        receipts.push(SeStopReceipt {
            cue_id: stop.id.into(),
            linked_start: start.into(),
            source_frame: stop.point.sample().value(),
            program_stop_frame: end,
            program_stop_anchor_frame: (end != frame).then_some(frame),
            placements,
        });
    }
    missing_spacing.extend(placed.reviews);
    Ok(PlannedSe {
        ir: placed.ir,
        stops: receipts,
        overlaps: placed.overlaps,
        spacing_reviews: missing_spacing,
        diagnostics,
    })
}

pub(super) fn resolve_program_point(
    ir: &TimelineIr,
    point: &SourcePoint,
) -> io::Result<Option<i64>> {
    match point.edge() {
        PointEdge::End => ir.map_source_end(point.sample()),
        PointEdge::Inside | PointEdge::Start => ir.map_source_point(point.sample()),
    }
    .map(|mapped| mapped.map(|frame| frame.value()))
    .or_invalid()
}

fn anchor(point: &SourcePoint) -> Anchor {
    match point.edge() {
        PointEdge::End => Anchor::End(point.sample()),
        PointEdge::Inside | PointEdge::Start => Anchor::Point(point.sample()),
    }
}

pub(super) fn check_plan(
    plan: &PlannedSe,
    physical: &[otohane_render::physical_qc::PhysicalResult],
) -> io::Result<Vec<otohane_plan::measurement::MeasurementResult<serde_json::Value>>> {
    use otohane_plan::se_plan::OverlapBasis;
    use serde_json::json;

    if plan.overlaps.is_empty() && plan.spacing_reviews.is_empty() {
        return Ok(vec![]);
    }
    let record = super::checks::mix_review(
        physical,
        "SE planning review",
        "se-plan-check",
        BTreeMap::new(),
        "SPEC §4.3 / §5.1",
    )?;
    let spacing = plan.spacing_reviews.iter().map(|review| {
        record(
            format!("se.plan.spacing.{}", review.cue_id),
            Severity::Review,
            review.reason.into(),
            json!({"cue_id": review.cue_id}),
        )
    });
    let overlaps = plan.overlaps.iter().map(|overlap| {
        let (severity, reason, basis) = match &overlap.basis {
            OverlapBasis::StreamConflict { resources } => (Severity::Review,"継続SEの物理的な割り当てが競合しています",json!({"kind":"stream_conflict","resources":resources})),
            OverlapBasis::SameAsset => (Severity::Review, "単発SEと継続SEの素材が一致します", json!({"kind": "same_asset"})),
            OverlapBasis::Undetermined { reason } => (Severity::Report, *reason, json!({"kind":"undetermined"})),
            OverlapBasis::SameThing { thing, single_actions, continuous_actions } => (
                Severity::Review,
                "単発SEと継続SEの語彙が同じ thing を示します",
                json!({"kind": "same_thing", "thing": thing, "single_actions": single_actions, "continuous_actions": continuous_actions}),
            ),
        };
        record(
            format!("{}.{}.{}", if matches!(&overlap.basis,OverlapBasis::StreamConflict{..}) {"se_stream_conflict"} else {"se_one_shot_over_continuous"},overlap.single_cue, overlap.continuous_cue),
            severity, reason.into(),
            json!({"single_cue": overlap.single_cue, "continuous_cue": overlap.continuous_cue, "basis": basis}),
        )
    });
    spacing.chain(overlaps).collect()
}
