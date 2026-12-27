use super::bindings::pan_voice_mismatch;
use super::continuous::continuous_fade_limit;
use super::layers::{frames, override_frames, select_layers, validated_binding, GainAdjustments};
use crate::pass::invalid;
use otohane_io::{
    script::{CueMode, Line, LineKind},
    work::{ContinuousSeOnset, PreparedTrack},
};
use otohane_plan::{
    se::{continuous_fade_frames, resampled_length, GainDb, Pan},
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
        let event = script
            .events
            .get(&line.id)
            .ok_or_else(|| invalid(format!("missing SE event {}", line.id)))?;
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
        let layers = select_layers(line, label, binding, rate, &mut assets, &mut adjustments)?;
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

pub(crate) type SpeakerEffectsResult = (
    TimelineIr,
    Vec<serde_json::Value>,
    BTreeMap<String, (f64, f64)>,
);

pub(crate) fn speaker_effects(
    track: &PreparedTrack,
    definition: &otohane_io::work::Track,
    script: &otohane_io::script::Script,
    timeline: &otohane_io::timeline_v3::Timeline,
    clock: Clock<otohane_plan::time::Program>,
    median_lufs: f64,
) -> io::Result<SpeakerEffectsResult> {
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
    let mut raw_gains = BTreeMap::new();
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
        let event = script
            .events
            .get(&line.id)
            .ok_or_else(|| invalid(format!("missing SE event {}", line.id)))?;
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
            &mut adjustments,
        )?;
        let word = binding.word_gain_db(median_lufs)?;
        if word.is_none() {
            diagnostics.push(serde_json::json!({"kind":"se_word_gain_default","cue_id":line.id,"line":line.line_number,"label":label,"gain_db":0.0}));
        }
        let word = word.unwrap_or(0.);
        for layer in &mut layers {
            layer.pan = pan;
            raw_gains.insert(layer.id.as_str().to_owned(), (word, layer.gain.db()));
            gains.insert(
                layer.id.clone(),
                otohane_plan::gain_plan::se_mix_gain(0., word, layer.gain.db()).map_err(invalid)?,
            );
        }
        let duration = if *mode == CueMode::Start {
            let stop = script
                .lines
                .iter()
                .find(|l| matches!(&l.kind, LineKind::Se { linked_start: Some(start), .. } if start == &line.id))
                .ok_or_else(|| invalid("missing stream stop"))?;
            let start_frame = *timeline
                .se_anchors
                .get(&line.id)
                .ok_or_else(|| invalid(format!("missing SE point {}", line.id)))?;
            let stop_frame = *timeline
                .se_anchors
                .get(&stop.id)
                .ok_or_else(|| invalid(format!("missing SE point {}", stop.id)))?;
            let post_roll = timeline.stream_post_roll(
                stop_frame,
                frames(binding.end_post_roll_s.as_ref(), clock.rate())?,
            )?;
            if track.continuous_se_onset == ContinuousSeOnset::RequireVoiceOverlap {
                let end_frame = stop_frame.saturating_add(post_roll);
                if end_frame <= start_frame {
                    return Err(invalid(format!(
                        "継続SE「{label}」の停止（行 {}）が開始（行 {}）以前です",
                        stop.line_number, line.line_number
                    )));
                }
                let fade = continuous_fade_frames(
                    clock.rate(),
                    continuous_fade_limit(binding, clock.rate(), start_frame, end_frame)?,
                )
                .max(1);
                require_speaker_voice_overlap(
                    line,
                    timeline,
                    start_frame,
                    start_frame.saturating_add(fade).min(end_frame),
                )?;
                require_speaker_voice_overlap(
                    stop,
                    timeline,
                    (end_frame - fade).max(start_frame),
                    end_frame,
                )?;
            }
            Duration::Until {
                stop: anchor(&stop.id)?,
                post_roll,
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
            allow_nonverbal_overlap: binding.allow_nonverbal_overlap,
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
        raw_gains,
    ))
}

fn require_speaker_voice_overlap(
    line: &Line,
    timeline: &otohane_io::timeline_v3::Timeline,
    start: i64,
    end: i64,
) -> io::Result<()> {
    if start < end {
        for lane in timeline.lanes.values() {
            for clip in &lane.clips {
                if clip.program[1] <= start || clip.program[0] >= end {
                    continue;
                }
                for &[src_start, src_end] in clip.placement_ranges() {
                    let active_start = src_start.max(clip.source[0]);
                    let active_end = src_end.min(clip.source[1]);
                    if active_start >= active_end {
                        continue;
                    }
                    let prog_start = clip.program[0] + (active_start - clip.source[0]);
                    let prog_end = clip.program[0] + (active_end - clip.source[0]);
                    if prog_start < end && start < prog_end {
                        return Ok(());
                    }
                }
            }
        }
    }
    Err(invalid(format!(
        "継続 SE の行 {} に台詞または演技の重なりが確認できません（continuous_se_onset）",
        line.line_number
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::test_support::{dialogue_track, hash, snapshot};
    use otohane_io::{
        script::{EventPlacement, Script},
        se::Labels,
        timeline_v3::{Clip, Lane, Timeline, SCHEMA},
        work::Work,
    };
    use otohane_plan::time::{Program, Source};

    #[test]
    fn speaker_effects_enforces_continuous_se_require_voice_overlap() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let se_wav = root.join("rain.wav");
        let voice_wav = root.join("edit.wav");
        otohane_audio::media::wave::write_pcm24(&se_wav, &vec![0i32; 48_000], 48_000, 1)
            .expect("write se wav");
        otohane_audio::media::wave::write_pcm24(&voice_wav, &vec![0i32; 48_000], 48_000, 1)
            .expect("write voice wav");
        let labels_path = root.join("se_labels.yaml");
        std::fs::write(&labels_path, "雨:\n  path: rain.wav\n  gain_db: -6.0\n")
            .expect("write labels");
        let script_path = root.join("Tr1.txt");
        std::fs::write(
            &script_path,
            "[SE: 雨、以降]\nこんにちは。\n[SE: 雨、停止]\n",
        )
        .expect("write script");
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: Tr1.txt\n",
                "se:\n",
                "  labels: se_labels.yaml\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: edit.wav\n",
            ),
        )
        .expect("write work");
        let work = Work::load(root).expect("load work");
        let definition = &work.tracks[0];
        let labels = Labels::load_in_work(&labels_path, root, &[]).expect("load labels");

        let script = Script {
            compiled: None,
            readings: Default::default(),
            sha256: "0".repeat(64),
            lines: vec![
                Line {
                    id: "se1".into(),
                    line_number: 1,
                    kind: LineKind::Se {
                        label: "雨".into(),
                        mode: CueMode::Start,
                        linked_start: None,
                    },
                },
                Line {
                    id: "se2".into(),
                    line_number: 2,
                    kind: LineKind::Se {
                        label: "雨".into(),
                        mode: CueMode::Stop,
                        linked_start: Some("se1".into()),
                    },
                },
            ],
            events: BTreeMap::from([
                (
                    "se1".into(),
                    EventPlacement {
                        offset: None,
                        standalone: false,
                        gap_override_s: None,
                        utterance: None,
                        at: "start".into(),
                        owner: None,
                        angle: None,
                        pan: None,
                    },
                ),
                (
                    "se2".into(),
                    EventPlacement {
                        offset: None,
                        standalone: false,
                        gap_override_s: None,
                        utterance: None,
                        at: "end".into(),
                        owner: None,
                        angle: None,
                        pan: None,
                    },
                ),
            ]),
        };

        let rate = SampleRate::new(48_000).expect("rate");
        let src_clock = Clock::<Source>::new(1, rate).expect("src clock");
        let prog_clock = Clock::<Program>::new(2, rate).expect("prog clock");
        let snap = snapshot(src_clock, 96_000, hash('1'), None, None);

        let run_case = |onset: ContinuousSeOnset, start_frame: i64, stop_frame: i64| {
            let mut prepared = dialogue_track(snap.clone(), &[]);
            prepared.labels = Some(labels.clone());
            prepared.continuous_se_onset = onset;
            let timeline = Timeline {
                schema: SCHEMA.into(),
                program_clock: 48_000,
                projected_lines: BTreeMap::new(),
                program_frames: 96_000,
                lanes: BTreeMap::from([(
                    "a".into(),
                    Lane {
                        source: "a.wav".into(),
                        sha256: "1".repeat(64),
                        snapshot_sha256: "2".repeat(64),
                        analysis_id: "3".repeat(64),
                        frames: 96_000,
                        sample_rate: 48_000,
                        clock_id: 1,
                        quiet: vec![],
                        clips: vec![Clip {
                            segment: "seg1".into(),
                            utterance_id: "L1".into(),
                            block_id: "b1".into(),
                            role: "dialogue".into(),
                            fade_in: 0,
                            speech: vec![[10_000, 50_000]],
                            acoustic: Some(vec![[10_000, 50_000]]),
                            fade_out: 0,
                            source: [0, 60_000],
                            program: [0, 60_000],
                        }],
                        crossfades: BTreeMap::new(),
                    },
                )]),
                blocks: BTreeMap::new(),
                se_anchors: BTreeMap::from([
                    ("se1".into(), start_frame),
                    ("se2".into(), stop_frame),
                ]),
                pans: BTreeMap::new(),
                se: vec![],
                spacing_blocks: vec![],
            };
            speaker_effects(&prepared, definition, &script, &timeline, prog_clock, -23.0)
                .map(|_| ())
        };

        // Active voice is [10_000, 50_000]. Unmasked start at 0..40_000 passes under AllowUnmasked.
        run_case(ContinuousSeOnset::AllowUnmasked, 0, 40_000)
            .expect("allow_unmasked permits unmasked start");

        // Unmasked start at 0..40_000 fails under RequireVoiceOverlap.
        let err_start = run_case(ContinuousSeOnset::RequireVoiceOverlap, 0, 40_000)
            .expect_err("unmasked start must fail");
        assert!(
            err_start.to_string().contains("continuous_se_onset"),
            "{err_start}"
        );

        // Unmasked stop at 15_000..70_000 fails under RequireVoiceOverlap.
        let err_stop = run_case(ContinuousSeOnset::RequireVoiceOverlap, 15_000, 70_000)
            .expect_err("unmasked stop must fail");
        assert!(
            err_stop.to_string().contains("continuous_se_onset"),
            "{err_stop}"
        );

        // Both start and stop overlapping active voice [10_000, 50_000] succeeds.
        run_case(ContinuousSeOnset::RequireVoiceOverlap, 15_000, 45_000)
            .expect("overlapped start and stop must succeed");
    }

    #[test]
    fn speaker_effects_preserves_unquantized_word_and_layer_gains() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let se_wav = root.join("tap.wav");
        let voice_wav = root.join("edit.wav");
        otohane_audio::media::wave::write_pcm24(&se_wav, &vec![0i32; 4_800], 48_000, 1)
            .expect("write se wav");
        otohane_audio::media::wave::write_pcm24(&voice_wav, &vec![0i32; 48_000], 48_000, 1)
            .expect("write voice wav");
        let labels_path = root.join("se_labels.yaml");
        std::fs::write(&labels_path, "タップ:\n  path: tap.wav\n  gain_db: -0.05\n")
            .expect("write labels");
        let script_path = root.join("Tr1.txt");
        std::fs::write(&script_path, "こんにちは。\n[SE: タップ]\n").expect("write script");
        std::fs::write(
            root.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "script: Tr1.txt\n",
                "se:\n",
                "  labels: se_labels.yaml\n",
                "tracks:\n",
                "  - id: Tr1\n",
                "    audio:\n",
                "      edit: edit.wav\n",
            ),
        )
        .expect("write work");
        let work = Work::load(root).expect("load work");
        let definition = &work.tracks[0];
        let labels = Labels::load_in_work(&labels_path, root, &[]).expect("load labels");
        let script = Script {
            compiled: None,
            readings: Default::default(),
            sha256: "0".repeat(64),
            lines: vec![Line {
                id: "se1".into(),
                line_number: 2,
                kind: LineKind::Se {
                    label: "タップ".into(),
                    mode: CueMode::OneShot,
                    linked_start: None,
                },
            }],
            events: BTreeMap::from([(
                "se1".into(),
                EventPlacement {
                    offset: None,
                    standalone: false,
                    gap_override_s: None,
                    utterance: None,
                    at: "start".into(),
                    owner: None,
                    angle: None,
                    pan: None,
                },
            )]),
        };
        let rate = SampleRate::new(48_000).expect("rate");
        let src_clock = Clock::<Source>::new(1, rate).expect("src clock");
        let prog_clock = Clock::<Program>::new(2, rate).expect("prog clock");
        let snap = snapshot(src_clock, 48_000, hash('1'), None, None);
        let mut prepared = dialogue_track(snap, &[]);
        prepared.labels = Some(labels);
        let timeline = Timeline {
            schema: SCHEMA.into(),
            program_clock: 48_000,
            projected_lines: BTreeMap::new(),
            program_frames: 48_000,
            lanes: BTreeMap::new(),
            blocks: BTreeMap::new(),
            se_anchors: BTreeMap::from([("se1".into(), 10_000)]),
            pans: BTreeMap::new(),
            se: vec![],
            spacing_blocks: vec![],
        };
        let (_, _, raw_gains) =
            speaker_effects(&prepared, definition, &script, &timeline, prog_clock, -23.0)
                .expect("speaker effects");
        let &(word_db, layer_db) = raw_gains.get("se:se1:0").expect("raw gain entry");
        assert_eq!(word_db, -0.05);
        assert_eq!(layer_db, 0.0);
        let final_gain =
            otohane_plan::gain_plan::se_mix_gain(1.0, word_db, layer_db).expect("se_mix_gain");
        assert_eq!(final_gain.db(), 1.0);
    }
}
