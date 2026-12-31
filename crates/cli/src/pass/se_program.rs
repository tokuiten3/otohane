mod bindings;
mod continuous;
mod layers;
mod spacing;
mod speaker;
#[cfg(test)]
mod tests;
use crate::util::{ensure, invalid, InvalidResultExt};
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
use spacing::{cue_spaces, silence_insertion_is_safe, CueSpace};
pub(super) use spacing::{
    interior_se_splits, needs_spacing_activity, se_split_points, SeTimingEvidence,
};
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

#[derive(Debug)]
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
        let mut layers = select_layers(line, label, binding, rate, &mut assets, &mut adjustments)?;
        let event = track.script.events.get(&line.id);
        let override_pan = track
            .se_pan_adjustments
            .get(line.id.as_str())
            .copied()
            .or_else(|| bindings.pans.get(line.id.as_str()).copied());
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
            anchor: anchor(&bindings.bound[line.id.as_str()]),
            duration,
            layers,
            word_gain: GainDb::new(word_db.unwrap_or(0.0)).or_invalid()?,
            spacing: space.spacing,
            allow_nonverbal_overlap: binding.allow_nonverbal_overlap,
            continuous_fades: space.continuous_fades,
        });
    }
    adjustments.finish()?;

    let can_insert =
        |at| silence_insertion_is_safe(&ir, at, evidence.acoustics, evidence.spacing_audible);
    let common_gain = gain.map_or(GainDb::unity(), |gain| gain.common_gain);
    let placed = se_plan::plan(&ir, &cues, common_gain, &timing, can_insert).or_invalid()?;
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
mod single_speaker_pan_override_tests {
    use super::*;
    use crate::pass::acoustics::LoadedAcoustics;
    use otohane_io::work::{save_track_decisions, PrepareOptions, Work};
    use otohane_plan::{
        decisions::Id,
        edit::{SeOverride, TrackDecisions},
        edit_v3::{
            BoundaryCatalog, BoundaryOrigin, BoundaryPoint, EditLedgerV3, ReadyEditLedgerV3,
            SeAnchorRole, SeAnchorV3, SegmentKindV3, SegmentV3,
        },
        interval::DisjointSpans,
        time::{Clock, Program, Source},
        timeline::{ClipRequest, ItemRequest},
    };
    use otohane_render::projection::session::SessionProjection;
    use std::path::Path;

    fn write_mono_sine(path: &Path, frames: usize, amplitude: f64) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("mkdir wav");
        }
        let samples: Vec<i32> = (0..frames)
            .map(|i| {
                ((2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48_000.0).sin()
                    * amplitude
                    * f64::from(i32::MAX)) as i32
            })
            .collect();
        otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).expect("write wav");
    }

    fn build_single_speaker_fixture(
        root: &Path,
        script_text: &str,
        labels_yaml: &str,
        decisions: &TrackDecisions,
    ) -> PreparedTrack {
        write_mono_sine(&root.join("Tr1.wav"), 96_000, 0.1);
        write_mono_sine(&root.join("se/a.wav"), 4_800, 0.2);
        write_mono_sine(&root.join("se/b.wav"), 4_800, 0.2);
        std::fs::write(root.join("Tr1.txt"), script_text).expect("write script");
        std::fs::write(root.join("se_labels.yaml"), labels_yaml).expect("write labels");
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "se: { labels: se_labels.yaml }\n",
                "tracks: [Tr1]\n",
            ),
        )
        .expect("write work");
        save_track_decisions(root, "Tr1", decisions).expect("save decisions");
        let work = Work::load(root).expect("load work");
        let profile = otohane_io::snapshot::ProfileInput::from_work(&work).expect("profile");
        work.prepare_track(
            "Tr1",
            PrepareOptions {
                clock_id: 1,
                profile,
                catalog_path: None,
                catalog: &[],
                sync_profile: None,
            },
        )
        .expect("prepare track")
    }

    fn ready_ledger_and_ir(
        prepared: &PreparedTrack,
        anchors: &[(&str, i64, Option<Pan>)],
    ) -> (
        ReadyEditLedgerV3,
        TimelineIr,
        LoadedAcoustics,
        DisjointSpans<Source>,
    ) {
        let binding = prepared.snapshot.source_binding().clone();
        let clock = binding.clock();
        let frames = binding.frame_count();
        let boundary = |frame: i64| {
            Id::parse(otohane_plan::edit_v3::minted_boundary_id(
                binding.sha256(),
                frame,
            ))
            .expect("boundary id")
        };
        let mut points_set = std::collections::BTreeSet::from([0_i64, frames]);
        for &(_, frame, _) in anchors {
            points_set.insert(frame);
        }
        let points = points_set
            .into_iter()
            .map(|frame| BoundaryPoint {
                id: boundary(frame),
                frame: clock.at(frame).expect("frame"),
                origin: BoundaryOrigin::Minted,
            })
            .collect();
        let catalog = BoundaryCatalog::new(&binding, points).expect("catalog");
        let dialogue_ids: Vec<Id> = prepared
            .script
            .dialogue()
            .map(|(line, _)| Id::parse(line.id.clone()).expect("dialogue id"))
            .collect();
        let segment = SegmentV3 {
            id: Id::parse("seg-0".into()).expect("seg id"),
            start: boundary(0),
            end: boundary(frames),
            kind: SegmentKindV3::Use {
                order: None,
                attenuation_db: None,
                lines: dialogue_ids,
                performance_lines: vec![],
                note: None,
            },
        };
        let se_anchors = anchors
            .iter()
            .map(|&(key, frame, pan)| SeAnchorV3 {
                source: None,
                pan,
                se_key: Id::parse(key.into()).expect("se key"),
                boundary_id: boundary(frame),
                role: SeAnchorRole::Point,
            })
            .collect();
        let ready: ReadyEditLedgerV3 =
            EditLedgerV3::new(binding, None, catalog, vec![segment], se_anchors)
                .expect("ledger")
                .try_into()
                .expect("ready");
        let empty = DisjointSpans::empty(clock);
        let material = std::sync::Arc::new(
            otohane_plan::bundle::SourceMaterial::new_with_borrowable_deletions(
                prepared.snapshot.bundle().clone(),
                empty.clone(),
                empty.clone(),
                empty.clone(),
            )
            .expect("material"),
        );
        let clip = ClipRequest::new(
            "voice-0",
            material,
            SourceRange::from_values(clock, 0, frames).expect("range"),
            GainDb::unity(),
        )
        .expect("clip");
        let program_clock = Clock::<Program>::new(2, clock.rate()).expect("program clock");
        let ir = TimelineIr::new(
            program_clock,
            vec![ItemRequest::Voice(clip)],
            vec![],
            vec![],
        )
        .expect("ir");
        let measured = DisjointSpans::new(
            clock,
            vec![SourceRange::from_values(clock, 0, frames).expect("measured")],
        )
        .expect("spans");
        let acoustics = LoadedAcoustics {
            quiet: empty.clone(),
            measured,
            protected: empty.clone(),
            confirmed_clean: empty.clone(),
            clean_evidence: None,
        };
        (ready, ir, acoustics, empty)
    }

    fn stereo_channel_rms(path: &Path) -> (f64, f64) {
        let sha = otohane_io::snapshot::hash_path(path).expect("hash wav");
        otohane_io::audio::with_verified_audio(path, sha, |reader| {
            assert_eq!(reader.info().channels, 2);
            let mut buf = vec![0.0; 16_384];
            let mut l_sq = 0.0_f64;
            let mut r_sq = 0.0_f64;
            let mut count = 0_u64;
            loop {
                let n = reader.read_frames(&mut buf)?;
                if n == 0 {
                    break;
                }
                for frame in buf[..n * 2].as_chunks::<2>().0 {
                    l_sq += frame[0] * frame[0];
                    r_sq += frame[1] * frame[1];
                    count += 1;
                }
            }
            Ok(((l_sq / count as f64).sqrt(), (r_sq / count as f64).sqrt()))
        })
        .expect("read stereo wav")
    }

    #[test]
    fn single_speaker_se_pan_precedence_and_multi_layer_application() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let script_text = concat!(
            "こんにちは。\n",
            "[SE: 単発]{id=cue-override}\n",
            "[SE: 単発]{id=label-override}\n",
            "[SE: 別音]{id=ledger-only}\n",
            "[SE: 複合]{id=combo-1}\n",
        );
        let labels_yaml = concat!(
            "schema: otohane.se-labels.v1\n",
            "labels:\n",
            "  単発:\n",
            "    path: se/a.wav\n",
            "    range_s: [0.0, 0.05]\n",
            "  別音:\n",
            "    path: se/b.wav\n",
            "    range_s: [0.0, 0.05]\n",
            "  複合:\n",
            "    patterns:\n",
            "      - layers:\n",
            "          - { path: se/a.wav, range_s: [0.0, 0.05], at_s: 0.0 }\n",
            "          - { path: se/b.wav, range_s: [0.0, 0.05], at_s: 0.02 }\n",
        );
        let mut decisions = TrackDecisions::default();
        decisions.se_overrides.insert(
            "label-single".into(),
            SeOverride {
                label: "単発".into(),
                anchor_id: None,
                context_fingerprint: "fp-label".into(),
                gain_db: None,
                pan: Some(-0.4),
            },
        );
        decisions.se_overrides.insert(
            "cue-override".into(),
            SeOverride {
                label: "単発".into(),
                anchor_id: Some("cue-override".into()),
                context_fingerprint: "fp-cue".into(),
                gain_db: None,
                pan: Some(0.5),
            },
        );
        decisions.se_overrides.insert(
            "combo-1".into(),
            SeOverride {
                label: "複合".into(),
                anchor_id: Some("combo-1".into()),
                context_fingerprint: "fp-combo".into(),
                gain_db: None,
                pan: Some(-0.8),
            },
        );
        let prepared = build_single_speaker_fixture(root, script_text, labels_yaml, &decisions);
        let se_ids: Vec<String> = prepared
            .script
            .lines
            .iter()
            .filter(|line| matches!(line.kind, otohane_io::script::LineKind::Se { .. }))
            .map(|line| line.id.clone())
            .collect();
        assert_eq!(se_ids.len(), 4);

        let (ready, ir, acoustics, empty) = ready_ledger_and_ir(
            &prepared,
            &[
                // Ledger anchor pan 0.2 overridden by cue override (0.5).
                (
                    se_ids[0].as_str(),
                    12_000,
                    Some(Pan::new(0.2).expect("pan")),
                ),
                // Ledger anchor pan 0.2 overridden by label override (-0.4).
                (
                    se_ids[1].as_str(),
                    24_000,
                    Some(Pan::new(0.2).expect("pan")),
                ),
                // No decision override -> keeps ledger anchor pan (0.3).
                (
                    se_ids[2].as_str(),
                    36_000,
                    Some(Pan::new(0.3).expect("pan")),
                ),
                // Multi-layer cue overridden to -0.8.
                (
                    se_ids[3].as_str(),
                    48_000,
                    Some(Pan::new(0.1).expect("pan")),
                ),
            ],
        );
        let evidence = SeTimingEvidence {
            acoustics: Some(&acoustics),
            spacing_audible: Some(&empty),
            cue_candidates: None,
        };
        let planned =
            plan(&prepared, &ready, ir, None, &BTreeMap::new(), evidence).expect("plan se");
        let by_id: BTreeMap<_, _> = planned
            .ir
            .se()
            .iter()
            .map(|p| (p.id().as_str(), p.pan().value()))
            .collect();
        assert_eq!(by_id[format!("se:{}:0", se_ids[0]).as_str()], 0.5);
        assert_eq!(by_id[format!("se:{}:0", se_ids[1]).as_str()], -0.4);
        assert_eq!(by_id[format!("se:{}:0", se_ids[2]).as_str()], 0.3);
        assert_eq!(by_id[format!("se:{}:0", se_ids[3]).as_str()], -0.8);
        assert_eq!(by_id[format!("se:{}:1", se_ids[3]).as_str()], -0.8);
    }

    #[test]
    fn single_speaker_se_pan_override_changes_baked_stereo_lr_balance() {
        let run = |pan_val: f64| -> (f64, f64) {
            let dir = tempfile::tempdir().expect("tempdir");
            let root = dir.path();
            let script_text = "こんにちは。\n[SE: 単発]{id=cue-pan}\n";
            let labels_yaml = concat!(
                "schema: otohane.se-labels.v1\n",
                "labels:\n",
                "  単発:\n",
                "    path: se/a.wav\n",
                "    range_s: [0.0, 0.05]\n",
            );
            let mut decisions = TrackDecisions::default();
            decisions.se_overrides.insert(
                "cue-pan".into(),
                SeOverride {
                    label: "単発".into(),
                    anchor_id: Some("cue-pan".into()),
                    context_fingerprint: "fp-pan".into(),
                    gain_db: None,
                    pan: Some(pan_val),
                },
            );
            let prepared = build_single_speaker_fixture(root, script_text, labels_yaml, &decisions);
            let se_id = prepared
                .script
                .lines
                .iter()
                .find(|line| matches!(line.kind, otohane_io::script::LineKind::Se { .. }))
                .expect("se line")
                .id
                .clone();
            let (ready, ir, acoustics, empty) =
                ready_ledger_and_ir(&prepared, &[(se_id.as_str(), 12_000, None)]);
            let evidence = SeTimingEvidence {
                acoustics: Some(&acoustics),
                spacing_audible: Some(&empty),
                cue_candidates: None,
            };
            let planned =
                plan(&prepared, &ready, ir, None, &BTreeMap::new(), evidence).expect("plan se");
            assert_eq!(planned.ir.se()[0].pan().value(), pan_val);

            let mut project = SessionProjection {
                sample_rate: 48_000,
                program_frame_count: planned.ir.length().into(),
                media: vec![],
                tracks: vec![],
                regions: vec![],
                se_media: vec![],
                se_tracks: vec![],
                se_regions: vec![],
                global_output_gain_db: 0.0,
            };
            let media_dir = root.join("media");
            std::fs::create_dir(&media_dir).expect("create media directory");
            otohane_render::program::project_speaker_effects(
                &prepared,
                &planned.ir,
                &mut project,
                &media_dir,
                prepared.snapshot.identity(),
                prepared.snapshot.identity(),
            )
            .expect("project effects");
            assert_eq!(project.se_media.len(), 1);
            stereo_channel_rms(Path::new(&project.se_media[0].path))
        };

        let (right_l, right_r) = run(0.5);
        assert!(
            right_r > right_l * 1.5,
            "pan 0.5 should favor right channel: L={right_l}, R={right_r}"
        );
        let (left_l, left_r) = run(-0.8);
        assert!(
            left_l > left_r * 2.0,
            "pan -0.8 should favor left channel: L={left_l}, R={left_r}"
        );
    }
}
