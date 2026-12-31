mod bindings;
mod continuous;
mod layers;
mod spacing;
mod speaker;
#[cfg(test)]
mod tests;
use crate::util::{ensure, invalid, InvalidResultExt};
pub(super) use bindings::bind_ledger_anchors;
use bindings::{bind_se_anchors, pan_voice_mismatch};
use layers::{cue_physical, select_layers, verify_material, GainAdjustments};
use otohane_plan::decisions::Severity;
use otohane_plan::{
    decisions::{PointEdge, SourcePoint},
    gain_plan::GainPlan,
    se::{GainDb, Pan, SePlacementId},
    se_plan::{self, Anchor, Cue, Duration, SpacingReview},
    timeline::TimelineIr,
};
use serde::{Deserialize, Serialize};
pub(super) use spacing::{interior_se_splits, needs_spacing_activity, se_split_points, SeInputs};
use spacing::{resolve_cues, silence_insertion_is_safe, CueGap, ResolvedCue};
pub(crate) use speaker::{speaker_effects, standalone_lengths, SeRawGain, SpeakerEffects};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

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

#[derive(Debug)]
pub(super) struct PlannedSe {
    pub ir: TimelineIr,
    pub stops: Vec<SeStopReceipt>,
    pub overlaps: Vec<se_plan::Overlap>,
    pub spacing_reviews: Vec<SpacingReview>,
    pub diagnostics: Vec<InputDiagnostic>,
}

pub(super) fn validate_for_check(inputs: SeInputs<'_>, ir: &TimelineIr) -> io::Result<()> {
    let bindings = bind_se_anchors(inputs)?;
    let mut adjustments = GainAdjustments::new(inputs.track);
    if bindings.bound.is_empty() {
        return adjustments.finish();
    }
    let cues = resolve_cues(inputs, &bindings, ir)?;
    let mut verified_assets = BTreeSet::new();
    let mut assets = BTreeMap::new();
    for cue in &cues {
        verify_material(
            cue.binding,
            cue.label,
            cue.continuous.is_some(),
            &mut verified_assets,
        )?;
        if adjustments.needs_layer_validation(cue.label) {
            select_layers(
                cue.line,
                cue.label,
                cue.binding,
                ir.clock().rate(),
                &mut assets,
                &mut adjustments,
            )?;
        }
        validate_cue_order(cue)?;
    }
    adjustments.finish()
}

fn validate_cue_order(cue: &ResolvedCue<'_>) -> io::Result<()> {
    if let CueGap::Review {
        reason,
        blocks_check: true,
    } = cue.gap
    {
        return Err(invalid(format!(
            "SE cue {} on line {}: {}",
            cue.line.id, cue.line.line_number, reason
        )));
    }
    Ok(())
}

pub(super) fn plan(
    inputs: SeInputs<'_>,
    ir: TimelineIr,
    gain: Option<&GainPlan>,
) -> io::Result<PlannedSe> {
    let track = inputs.track;
    let bindings = bind_se_anchors(inputs)?;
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
    let resolved = resolve_cues(inputs, &bindings, &ir)?;
    let mut assets = BTreeMap::new();
    let mut cues = Vec::new();
    let mut stops = BTreeMap::new();
    let mut timing = BTreeMap::new();
    let mut missing_spacing = Vec::new();
    let mut diagnostics = Vec::new();
    let mut verified_assets = BTreeSet::new();
    for cue in &resolved {
        let &ResolvedCue {
            line,
            label,
            binding,
            ref continuous,
            ref gap,
        } = cue;
        verify_material(binding, label, continuous.is_some(), &mut verified_assets)?;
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
                label: label.to_owned(),
                reason: "CAL-04 の語 gain が未指定のため 0 dB を使用".into(),
            });
        }
        let mut layers = select_layers(line, label, binding, rate, &mut assets, &mut adjustments)?;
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
                    label: label.to_owned(),
                    reason: "話者の定位と原音の左右エネルギー差が逆向きです".into(),
                });
            }
        }
        for layer in &mut layers {
            layer.pan = pan;
        }
        if gain.is_none() {
            validate_cue_order(cue)?;
        }
        let duration = match continuous {
            Some(span) => {
                let placements: Vec<_> = layers.iter().map(|layer| layer.id.clone()).collect();
                stops.insert(line.id.as_str(), (span, placements));
                Duration::Until {
                    stop: anchor(span.stop_point),
                    post_roll: span.post_roll,
                }
            }
            None => Duration::Once,
        };
        let spacing = match gap {
            CueGap::Planned(plan) => {
                if let Some(cue_timing) = plan.timing {
                    timing.insert(line.id.clone(), cue_timing);
                }
                plan.spacing
            }
            CueGap::Review { reason, .. } => {
                missing_spacing.push(SpacingReview {
                    cue_id: line.id.clone(),
                    reason,
                });
                None
            }
        };
        cues.push(Cue {
            physical: cue_physical(binding, event.and_then(|e| e.owner.as_ref())),
            id: line.id.clone(),
            anchor: anchor(&bindings.bound[line.id.as_str()]),
            duration,
            layers,
            word_gain: GainDb::new(word_db.unwrap_or(0.0)).or_invalid()?,
            spacing,
            allow_nonverbal_overlap: binding.allow_nonverbal_overlap,
            continuous_fades: continuous.as_ref().map_or([None; 2], |span| span.fades),
        });
    }
    adjustments.finish()?;

    let can_insert =
        |at| silence_insertion_is_safe(&ir, at, inputs.acoustics, inputs.spacing_audible);
    let common_gain = gain.map_or(GainDb::unity(), |gain| gain.common_gain);
    let placed = se_plan::plan(&ir, &cues, common_gain, &timing, can_insert).or_invalid()?;
    let by_id: BTreeMap<_, _> = placed
        .ir
        .se()
        .iter()
        .map(|p| (p.id().as_str(), p))
        .collect();
    let mut receipts = Vec::new();
    for (start, (span, layer_ids)) in stops {
        let frame = resolve_program_point(&placed.ir, span.stop_point)?
            .ok_or_else(|| invalid("continuous SE stop is outside the retained source"))?;
        let end = frame.saturating_add(span.post_roll).min(placed.ir.length());
        let incoming = span
            .switch_to
            .map(|line| {
                by_id
                    .get(SePlacementId::for_layer(&line.id, 0).as_str())
                    .ok_or_else(|| invalid("SE switch lost its incoming placement"))
            })
            .transpose()?;
        let mut placements = Vec::new();
        for id in layer_ids {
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
            cue_id: span.stop.id.clone(),
            linked_start: start.into(),
            source_frame: span.stop_point.sample().value(),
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
        let (reason, basis) = match &overlap.basis {
            OverlapBasis::StreamConflict { resources } => ("継続SEの物理的な割り当てが競合しています",json!({"kind":"stream_conflict","resources":resources})),
            OverlapBasis::SameAsset => ("単発SEと継続SEの素材が一致します", json!({"kind": "same_asset"})),
        };
        record(
            format!("{}.{}.{}", if matches!(&overlap.basis,OverlapBasis::StreamConflict{..}) {"se_stream_conflict"} else {"se_one_shot_over_continuous"},overlap.single_cue, overlap.continuous_cue),
            Severity::Review, reason.into(),
            json!({"single_cue": overlap.single_cue, "continuous_cue": overlap.continuous_cue, "basis": basis}),
        )
    });
    spacing.chain(overlaps).collect()
}

#[cfg(test)]
mod pan_tests;
