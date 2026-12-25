use super::bindings::pan_voice_mismatch;
use super::layers::{frames, override_frames, select_layers, validated_binding, GainAdjustments};
use crate::pass::invalid;
use otohane_io::{
    script::{CueMode, LineKind},
    work::PreparedTrack,
};
use otohane_plan::{
    se::{resampled_length, GainDb, Pan},
    se_plan::{self, Anchor, Cue, Duration},
    time::{Clock, SampleRate},
    timeline::TimelineIr,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

pub(crate) fn standalone_lengths(
    script: &otohane_io::script::Script,
    track: &PreparedTrack,
    rate: SampleRate,
) -> io::Result<BTreeMap<String, [i64; 2]>> {
    let mut result = BTreeMap::new();
    let mut assets = BTreeMap::new();
    let mut adjustments = GainAdjustments::new(track);
    for (line, mode, _) in script.se_cues() {
        let event = &script.events[&line.id];
        if !event.standalone {
            continue;
        }
        let LineKind::Se { label, .. } = &line.kind else {
            unreachable!()
        };
        let binding = track
            .labels
            .as_ref()
            .and_then(|l| l.bindings.get(label))
            .ok_or_else(|| invalid("standalone SE requires a bound label"))?;
        let layers = select_layers(
            line,
            label,
            binding,
            rate,
            &mut assets,
            &track.vocabulary,
            &mut adjustments,
        )?;
        let lead = frames(binding.after_voice_gap_s.as_ref(), rate)?;
        let tail = match event.gap_override_s {
            Some(s) => override_frames(s, rate)?,
            None => frames(binding.after_se_gap_s.as_ref(), rate)?,
        };
        let mut length = 0;
        if *mode != CueMode::Stop {
            for layer in layers {
                length = length.max(
                    layer
                        .layer_offset
                        .checked_add(
                            resampled_length(layer.source.len(), layer.source.clock().rate(), rate)
                                .map_err(invalid)?,
                        )
                        .ok_or_else(|| invalid("SE duration overflow"))?,
                );
            }
        }
        let total = lead
            .checked_add(length)
            .and_then(|n| n.checked_add(tail))
            .ok_or_else(|| invalid("SE gap overflow"))?;
        result.insert(line.id.clone(), [lead, total]);
    }
    Ok(result)
}

pub(crate) fn speaker_effects(
    track: &PreparedTrack,
    definition: &otohane_io::work::Track,
    script: &otohane_io::script::Script,
    timeline: &otohane_io::timeline_v3::Timeline,
    clock: Clock<otohane_plan::time::Program>,
    median_lufs: f64,
) -> io::Result<(TimelineIr, Vec<serde_json::Value>)> {
    use otohane_plan::timeline::{GapPurpose, ItemRequest, SilentGap};
    let gap = SilentGap::new(
        timeline.program_frames,
        GapPurpose::DeclaredPause,
        "program",
    )
    .map_err(invalid)?;
    let ir =
        TimelineIr::new(clock, vec![ItemRequest::Silence(gap)], vec![], vec![]).map_err(invalid)?;
    let labels = track
        .labels
        .as_ref()
        .ok_or_else(|| invalid("missing multi-speaker SE labels"))?;
    let mut verified = BTreeSet::new();
    let mut assets = BTreeMap::new();
    let mut adjustments = GainAdjustments::new(track);
    let mut cues = Vec::new();
    let mut diagnostics = Vec::new();
    let mut gains = BTreeMap::new();
    let id = track.snapshot.source_binding().track_id();
    let anchor = |id: &str| {
        timeline
            .se_anchors
            .get(id)
            .ok_or_else(|| invalid(format!("missing SE point {id}")))
            .and_then(|&p| clock.at(p).map(Anchor::Program).map_err(invalid))
    };
    for (line, mode, _) in script.se_cues() {
        let LineKind::Se { label, .. } = &line.kind else {
            unreachable!()
        };
        if *mode == CueMode::Stop {
            continue;
        }
        let binding = validated_binding(labels, label, mode, &mut verified)?;
        let event = &script.events[&line.id];
        let explicit = timeline.pans.get(&line.id).copied().or(event.pan);
        let pan = Pan::new(explicit.unwrap_or_else(|| binding.spatial_role.pan(event.angle)))
            .map_err(invalid)?;
        if explicit.is_none()
            && matches!(
                binding.spatial_role,
                otohane_io::se::SpatialRole::Named(otohane_io::se::SpatialName::FollowActor)
            )
        {
            if let Some(speaker) = event.owner.as_ref() {
                let at = timeline.se_anchors[&line.id];
                if let Some(clip) = timeline.lanes[speaker]
                    .clips
                    .iter()
                    .find(|c| c.program[0] <= at && at < c.program[1])
                    .or_else(|| {
                        timeline.lanes[speaker]
                            .clips
                            .iter()
                            .find(|c| c.program[1] == at)
                    })
                {
                    if pan_voice_mismatch(
                        &definition.voices[speaker].edit,
                        clip.source,
                        clip.source[0] + (at - clip.program[0]),
                        pan,
                    )? {
                        diagnostics.push(serde_json::json!({"kind":"se_pan_voice_mismatch","speaker":speaker,"cue_id":line.id,"program_frame":at}));
                    }
                }
            }
        }
        let mut layers = select_layers(
            line,
            label,
            binding,
            clock.rate(),
            &mut assets,
            &track.vocabulary,
            &mut adjustments,
        )?;
        let word = binding.word_gain_db(median_lufs)?;
        if word.is_none() {
            diagnostics.push(serde_json::json!({"kind":"se_word_gain_default","cue_id":line.id,"line":line.line_number,"label":label,"gain_db":0.0}));
        }
        let word = word.unwrap_or(0.);
        for layer in &mut layers {
            layer.pan = pan;
            gains.insert(
                layer.id.clone(),
                otohane_plan::gain_plan::se_mix_gain(0., word, layer.gain.db()).map_err(invalid)?,
            );
        }
        let duration = if *mode == CueMode::Start {
            let stop=script.lines.iter().find(|l| matches!(&l.kind,LineKind::Se{linked_start:Some(start),..} if start==&line.id)).ok_or_else(||invalid("missing stream stop"))?;
            Duration::Until {
                stop: anchor(&stop.id)?,
                post_roll: timeline.stream_post_roll(
                    timeline.se_anchors[&stop.id],
                    frames(binding.end_post_roll_s.as_ref(), clock.rate())?,
                )?,
            }
        } else {
            Duration::Once
        };
        let mut physical = binding.physical.clone();
        if let Some(owner) = &event.owner {
            physical.insert("actor".into(), owner.clone());
        }
        cues.push(Cue {
            physical,
            id: line.id.clone(),
            track_id: id.clone(),
            anchor: anchor(&line.id)?,
            duration,
            layers,
            word_gain: GainDb::unity(),
            spacing: None,
            spans_performed_sound: binding.spans_performed_sound,
            continuous_fades: [None, None],
        });
    }
    adjustments.finish()?;
    let placed = se_plan::plan_timing_only(&ir, id, &cues, &BTreeMap::new(), |_| Ok(false))
        .map_err(invalid)?;
    for overlap in placed.overlaps {
        diagnostics.push(serde_json::json!({"kind":"se_overlap","left":overlap.single_cue,"right":overlap.continuous_cue,"basis":format!("{:?}",overlap.basis)}));
    }
    Ok((
        placed.ir.with_se_gains(&gains).map_err(invalid)?,
        diagnostics,
    ))
}
