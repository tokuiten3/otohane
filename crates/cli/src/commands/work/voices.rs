use super::*;
use otohane_io::timeline_v3::Timeline;
use otohane_render::projection::session::{
    SessionProjection, VoiceMediaReference, VoiceRegionProjection, VoiceTrackProjection,
};
use otohane_render::soundcraft::native::render::{render_speaker_projection, ProjectionBinding};

pub(super) struct CheckedVoiceTrack {
    pub(super) report: TrackResult,
    timeline: Option<Timeline>,
    drops: BTreeMap<String, edit::DropEnergyCheck>,
    evidence: BTreeMap<String, pass::speaker_qa::LaneEvidence>,
    ledgers: Option<BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>>,
}

pub(super) struct VoiceWork {
    staging: tempfile::TempDir,
    levels: voices_gain::SessionLevels,
    projections: BTreeMap<String, VoiceProjection>,
    inputs: BTreeMap<String, pass::speaker_qa::GainTrack>,
    common: f64,
    gain_reference: Option<otohane_plan::edit::GainReference>,
    pending_gain_reference: Option<otohane_plan::edit::GainReference>,
}

fn gain_stop(source: io::Error) -> VoicePassError {
    VoicePassError::Workflow(crate::workflow::WorkflowError::BuildStopped(
        otohane_render::voice_build::VoiceBuildError::Stopped {
            stage: otohane_render::voice_build::BuildStage::Gain,
            source,
        },
    ))
}

const SOUNDCRAFT_TRACK_MIN_DB: f64 = -144.0;
const SOUNDCRAFT_TRACK_MAX_DB: f64 = 12.0;
const SOUNDCRAFT_REGION_MIN_DB: f64 = -144.0;
const SOUNDCRAFT_REGION_MAX_DB: f64 = 48.0;

struct VoiceProjection {
    timeline: Timeline,
    project: SessionProjection,
    speakers: BTreeMap<String, String>,
    snapshot: String,
    hash: String,
    reasons: Vec<OutcomeReason>,
    se_raw_gains: BTreeMap<String, (f64, f64)>,
}

fn premix_peak(
    project: &SessionProjection,
    speakers: &BTreeMap<String, String>,
    binding: ProjectionBinding<'_>,
    soundcraft: &Path,
    output: &Path,
) -> Result<f64, VoicePassError> {
    let render = render_speaker_projection(project, speakers, binding, soundcraft, output)
        .map_err(invalid)?;
    let mix = output.join("mix.wav");
    let sha = ContentHash::parse_hex(&render.wavs["mix"].wav_sha256).or_invalid()?;
    Ok(otohane_io::audio::with_verified_audio(
        &mix,
        sha,
        |reader| {
            let mut samples = vec![0.; 16384];
            let mut peak = 0_f64;
            loop {
                let n = reader.read_frames(&mut samples)?;
                if n == 0 {
                    break;
                }
                for s in &samples[..2 * n] {
                    peak = peak.max(s.abs());
                }
            }
            Ok(peak)
        },
    )?)
}

impl Runner<'_> {
    pub(super) fn checked_voices(
        &self,
        track: &Track,
    ) -> Result<Arc<CheckedVoiceTrack>, VoicePassError> {
        self.checked_voice_tracks
            .get_or_try_init(track.project_id.clone(), || self.check_voice_track(track))
    }

    fn check_voice_track(&self, track: &Track) -> Result<CheckedVoiceTrack, VoicePassError> {
        let mut report = TrackResult::new(track, Status::Complete, vec![], vec![], None);
        let ledger = self.edit_path(track, true, &self.args.edit, "edit.json")?;
        let cast = (!self.work.cast.is_empty()).then_some(&self.work.cast);
        let ledgers = ledger
            .as_ref()
            .map(|path| {
                let slots = Script::load_with_cast(&track.script, cast)?.voice_slots()?;
                let bytes = fs::read(path)?;
                otohane_persistence::strict_json_loads(&bytes)?;
                otohane_io::edit_v4::decode(&bytes, &slots)
            })
            .transpose()?;
        let decisions = ledgers
            .as_ref()
            .map(|all| pass::digest(&otohane_io::edit_v4::encode_without_accepts(all)?))
            .transpose()?;
        let track_decisions = self.work.load_track_decisions(&track.name)?;
        let mut matched_heard_indices = BTreeSet::new();
        let mut inputs = BTreeMap::new();
        let mut drops = BTreeMap::new();
        let mut evidence = BTreeMap::new();
        for lane in track.lanes() {
            let Some(ledgers) = &ledgers else {
                let result = self.check(&lane)?;
                if result.status != Status::Complete {
                    report.status = result.status;
                }
                report.questions.extend(result.questions);
                report.reasons.extend(result.reasons);
                continue;
            };
            let prepared = self.prepared(&lane)?;
            let speaker = lane
                .speaker
                .as_deref()
                .ok_or_else(|| invalid("missing voice lane speaker"))?;
            let voice = &ledgers[speaker];
            let catalog = self
                .edit_path(&lane, true, &self.args.map, "map.json")?
                .ok_or_else(|| invalid("missing voice map"))?;
            let map_hash = hash_path(&catalog)?;
            let id = crate::commands::map::analysis_id(&catalog)?;
            let root = if self.args.analysis.is_none() {
                state::lookup_analysis_id(&self.state_root(), self.work_root, &lane.project_id, id)?
                    .root
            } else {
                self.analysis_root(&lane)
            };
            let heard = self.voice_drop_heard(&lane, true, None)?;
            let manifest = heard
                .as_deref()
                .map(pass::facts::verified_bytes)
                .transpose()?;
            let heard_hash = manifest
                .as_deref()
                .map(pass::digest)
                .transpose()?
                .map(ContentHash::to_hex);
            let mut lane_edit = if let Some(facts) = &heard {
                let bytes = otohane_io::edit_v3::encode_edit_v3(voice.edit())?;
                pass::facts::apply_to_ledger(bytes.as_bytes(), facts, &lane.audio.edit)?
            } else {
                (voice.edit().clone(), BTreeMap::new(), BTreeMap::new())
            };
            if let Some(td) = &track_decisions {
                if !td.heard_lines.is_empty() {
                    let mut speaker_decisions = otohane_plan::edit::TrackDecisions::default();
                    for (idx, entry) in td.heard_lines.iter().enumerate() {
                        let matches_lane = lane_edit.0.segments().iter().any(|segment| {
                            segment.id.as_str() == entry.segment_id
                                && matches!(
                                    &segment.kind,
                                    otohane_plan::edit_v3::SegmentKindV3::Use { lines, .. }
                                        if lines.iter().any(|line| line.as_str() == entry.line_id)
                                )
                        });
                        if matches_lane {
                            matched_heard_indices.insert(idx);
                            speaker_decisions.heard_lines.push(entry.clone());
                        }
                    }
                    if !speaker_decisions.heard_lines.is_empty() {
                        lane_edit.0 = otohane_io::edit_v3::merge_track_decisions_heard_lines(
                            lane_edit.0,
                            Some(&speaker_decisions),
                        )?;
                    }
                }
            }
            let edit::CheckedVoiceEdit {
                edit: checked,
                positions,
                cue_candidates,
            } = edit::check_voice(
                &prepared,
                &lane,
                &root,
                id,
                lane_edit,
                &catalog,
                self.args.draft,
            )?;
            let (ir, quiet, edges) = checked
                .ready
                .as_ref()
                .map(|ready| {
                    pass::lane_plan(
                        &prepared,
                        self.work,
                        &root,
                        id,
                        ready,
                        default_plan(&prepared)?,
                        &self.pass_cache,
                    )
                })
                .transpose()?
                .map_or((None, vec![], None), |(ir, quiet, edges)| {
                    (Some(ir), quiet, edges)
                });
            let mut by_utterance = BTreeMap::<&str, Vec<_>>::new();
            for allocation in voice.allocations() {
                by_utterance
                    .entry(allocation.utterance_id.as_str())
                    .or_default()
                    .push(allocation);
            }
            for (utterance_id, allocations) in by_utterance {
                let retained = positions.retained_takes(utterance_id, &allocations, ir.as_ref());
                if retained.len() > 1 {
                    let blocking = !self.args.draft;
                    if blocking {
                        report.status = Status::Incomplete;
                    }
                    let sources: Vec<_> = allocations.iter().map(|a| a.source).collect();
                    report.reasons.push(OutcomeReason::EditFinding {
                        track: track.name.clone(),
                        blocking,
                        finding: serde_json::json!({"kind":"multiple_retained_takes", "speaker":speaker,
                            "utterance_id":utterance_id, "allocations":sources, "takes":retained}),
                    });
                }
            }
            if let (Some(ledger), Some(ir)) = (&checked.ready, &ir) {
                evidence.insert(
                    speaker.to_owned(),
                    pass::speaker_qa::LaneEvidence {
                        ledger: ledger.clone(),
                        ir: ir.clone(),
                        archive_root: root.clone(),
                        map: catalog.clone(),
                        map_hash,
                        script_hash: prepared.script.sha256.clone(),
                        decisions: decisions.expect("decoded ledger"),
                        heard: heard.filter(|_| heard_hash.is_some()),
                        heard_hash,
                    },
                );
            }
            inputs.insert(
                speaker.to_owned(),
                otohane_io::timeline_v3::LaneInput {
                    ir,
                    edges,
                    quiet,
                    analysis_id: id,
                    ledger: voice,
                    snapshot: prepared.snapshot.identity(),
                    speech: positions.speech,
                    cue_candidates,
                },
            );
            if checked.ready.is_none() {
                report.status = Status::Incomplete;
            }
            if let Some(energy) = checked.drop_energy {
                drops.insert(speaker.to_owned(), energy);
            }
            report.questions.extend(checked.questions);
            for mut reason in checked.reasons {
                if let OutcomeReason::EditFinding { finding, .. } = &mut reason {
                    finding["speaker"] = speaker.into();
                }
                report.reasons.push(reason);
            }
        }
        if ledgers.is_some() {
            if let Some(td) = &track_decisions {
                for (idx, entry) in td.heard_lines.iter().enumerate() {
                    if !matched_heard_indices.contains(&idx) {
                        return Err(invalid(format!(
                            "track {}: heard_lines entry ({}, {}) does not reference a dialogue line in any speaker use segment",
                            track.name, entry.line_id, entry.segment_id
                        ))
                        .into());
                    }
                }
            }
        }
        let timeline = if !inputs.is_empty() && report.status == Status::Complete {
            let script = Script::load_with_cast(&track.script, cast)?;
            let prepared = self.prepared(&track.lanes()[0])?;
            let rate = program_clock(&prepared)?.rate();
            let spacing = pass::standalone_lengths(&script, &prepared, rate)?;
            let fade = &self.work.resolved_settings.editing.fade;
            let fade_cfg = otohane_plan::timeline::Cal10FadeConfig {
                cut_in_ms: fade.cut_in_ms,
                cut_out_ms: fade.cut_out_ms,
                quiet_crossfade_ms: fade.quiet_crossfade_ms,
                nondialogue_crossfade_ms: fade.nondialogue_crossfade_ms,
                sounding_crossfade_ms: fade.sounding_crossfade_ms,
            };
            let timeline = Timeline::plan_with_spacing_and_fade(
                &script,
                &inputs,
                rate.hz(),
                &spacing,
                &fade_cfg,
            )?;
            for (speaker, lane) in &timeline.lanes {
                for clips in lane.utterances() {
                    let first = &clips[0];
                    if first.block_id == first.utterance_id
                        || clips.iter().any(|c| !c.speech.is_empty())
                    {
                        continue;
                    }
                    if let Some((clip, range)) = clips
                        .iter()
                        .find_map(|c| c.placement_ranges().first().map(|r| (c, r)))
                    {
                        report.reasons.push(OutcomeReason::EditFinding {
                            track: track.name.clone(),
                            blocking: false,
                            finding: serde_json::json!({"kind":"acoustic_sync_onset","speaker":speaker,
                                "block_id":clip.block_id,"utterance_id":clip.utterance_id,
                                "source_frame":range[0],"program_frame":clip.program[0]+(range[0]-clip.source[0])}),
                        });
                    }
                }
            }
            Some(timeline)
        } else {
            None
        };
        Ok(CheckedVoiceTrack {
            report,
            timeline,
            drops,
            evidence,
            ledgers,
        })
    }

    pub(super) fn voice_drop_heard(
        &self,
        lane: &Track,
        selected: bool,
        previous: Option<PathBuf>,
    ) -> io::Result<Option<PathBuf>> {
        let supplied = self.edit_path(lane, selected, &self.args.drop_heard, "drop-facts.json")?;
        let optional = supplied.is_some()
            && self
                .args
                .drop_heard
                .as_ref()
                .is_some_and(|path| path.is_dir());
        let path = supplied.or(previous);
        if optional {
            if let Some(path) = &path {
                match fs::symlink_metadata(path) {
                    Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(error) => return Err(error),
                    Ok(_) => {}
                }
            }
        }
        Ok(path)
    }

    fn prepare_voice_work(
        &self,
        single_track: Option<&Track>,
    ) -> Result<VoiceWork, VoicePassError> {
        let mut tracks = Vec::new();
        let mut inputs = BTreeMap::new();
        let target_tracks: Vec<&Track> = match single_track {
            Some(track) => vec![track],
            None => self
                .work
                .tracks
                .iter()
                .filter(|track| !track.voices.is_empty())
                .collect(),
        };
        for track in target_tracks {
            let checked = self.checked_voices(track)?;
            let timeline = checked.timeline.as_ref().ok_or_else(|| {
                invalid(format!("missing voice edit for work gain: {}", track.name))
            })?;
            let ledger = self
                .edit_path(track, true, &self.args.edit, "edit.json")?
                .ok_or_else(|| invalid("missing voice gain edit"))?;
            let decisions = checked
                .evidence
                .values()
                .next()
                .ok_or_else(|| invalid("missing voice gain evidence"))?
                .decisions;
            let mut lanes = BTreeMap::new();
            for lane in track.lanes() {
                let prepared = self.prepared(&lane)?;
                let speaker = lane
                    .speaker
                    .as_ref()
                    .ok_or_else(|| invalid("missing voice lane speaker"))?;
                let evidence = &checked.evidence[speaker];
                let bound = &timeline.lanes[speaker];
                let audio = &track.voices[speaker];
                lanes.insert(
                    speaker.clone(),
                    pass::speaker_qa::GainLane {
                        archive_root: store_path(self.work_root, &evidence.archive_root)?,
                        analysis_id: ContentHash::parse_hex(&bound.analysis_id).or_invalid()?,
                        settings: prepared.build_settings_sha256,
                        snapshot: prepared.snapshot.identity(),
                        map: store_path(self.work_root, &evidence.map)?,
                        map_sha256: evidence.map_hash,
                        heard: evidence
                            .heard
                            .as_deref()
                            .map(|path| store_path(self.work_root, path))
                            .transpose()?,
                        heard_sha256: evidence.heard_hash.clone(),
                        session: audio.recording_session.clone(),
                        reference_lufs: audio.reference_lufs,
                    },
                );
            }
            inputs.insert(
                track.project_id.clone(),
                pass::speaker_qa::GainTrack {
                    ledger: store_path(self.work_root, &ledger)?,
                    decisions,
                    lanes,
                },
            );
            tracks.push((track, timeline.clone()));
        }
        let cast = (!self.work.cast.is_empty()).then_some(&self.work.cast);
        let measured_levels = voices_gain::session_levels_with_cast(&tracks, cast)?;
        let target_lufs = self.work.resolved_settings.editing.voice.target_lufs;
        let existing_reference = self.work.load_gain_reference()?;
        if target_lufs.is_none() && existing_reference.is_some() {
            return Err(gain_stop(invalid(
                "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
            )));
        }
        if let (Some(target), Some(frozen)) = (target_lufs, existing_reference) {
            if (frozen.output_lufs - target).abs() > 1e-6 {
                return Err(gain_stop(invalid(format!(
                    "editing.voice.target_lufs ({target}) differs from frozen gain-reference.json ({})",
                    frozen.output_lufs
                ))));
            }
        }
        let work_median = match (target_lufs, existing_reference) {
            (Some(_), Some(frozen)) => frozen.voice_median_lufs,
            _ => measured_levels.median,
        };
        let levels = voices_gain::SessionLevels {
            median: work_median,
            levels: measured_levels.levels,
        };
        fs::create_dir_all(&self.work.output)?;
        let staging = tempfile::tempdir_in(&self.work.output)?;
        let mut projections = BTreeMap::new();
        let mut peak = 0_f64;
        for (def, mut timeline) in tracks {
            let dir = staging.path().join(&def.project_id);
            fs::create_dir(&dir)?;
            let mut diagnostics = TrackResult::new(def, Status::Complete, vec![], vec![], None);
            let (mut project, speakers, snapshot, hash, se_raw_gains) =
                self.speaker_projection(def, &mut timeline, &levels, &dir, &mut diagnostics)?;
            project.global_output_gain_db = -24.;
            peak = peak.max(premix_peak(
                &project,
                &speakers,
                ProjectionBinding {
                    snapshot_sha256: &snapshot,
                    ir_sha256: &hash,
                },
                &self.settings.soundcraft,
                &dir.join("premix"),
            )?);
            projections.insert(
                def.project_id.clone(),
                VoiceProjection {
                    timeline,
                    project,
                    speakers,
                    snapshot,
                    hash,
                    reasons: diagnostics.reasons,
                    se_raw_gains,
                },
            );
        }
        let (common, gain_reference, pending_gain_reference) =
            if let Some(target_lufs) = target_lufs {
                if !peak.is_finite() || peak <= 0.0 || peak >= 1.0 - 1.0 / 8_388_608.0 {
                    return Err(gain_stop(invalid("silent or clipped mix peak measurement")));
                }
                let measured_peak_dbfs = 20.0 * peak.log10() + 24.0;
                let reference = match existing_reference {
                    Some(frozen) => frozen,
                    None => otohane_plan::gain_plan::freeze_gain_reference(
                        work_median,
                        measured_peak_dbfs,
                        target_lufs,
                        otohane_plan::edit::DEFAULT_PEAK_CEILING_DBFS,
                    )
                    .map_err(|error| gain_stop(invalid(error)))?,
                };
                let common = reference
                    .track_gain_db(reference.voice_median_lufs, measured_peak_dbfs)
                    .map_err(|error| gain_stop(invalid(error)))?;
                (
                    common,
                    Some(reference),
                    existing_reference.is_none().then_some(reference),
                )
            } else {
                (
                    otohane_plan::gain_plan::common_from_mix_peak(peak, -24.)
                        .map_err(|error| gain_stop(invalid(error)))?,
                    None,
                    None,
                )
            };
        Ok(VoiceWork {
            staging,
            levels,
            projections,
            inputs,
            common,
            gain_reference,
            pending_gain_reference,
        })
    }

    pub(super) fn build_voices(&self, track: &Track) -> Result<ComputedTrack, VoicePassError> {
        let checked = self.checked_voices(track)?;
        let mut report = checked.report.clone();
        if checked.timeline.is_none() {
            return Ok(ComputedTrack::from_result(report));
        }
        let independent_work;
        let shared_work;
        let work = if self
            .work
            .resolved_settings
            .editing
            .voice
            .target_lufs
            .is_some()
        {
            independent_work = self.prepare_voice_work(Some(track))?;
            &independent_work
        } else {
            shared_work = self
                .voice_work
                .get_or_try_init((), || self.prepare_voice_work(None))?;
            shared_work.as_ref()
        };
        let VoiceProjection {
            timeline,
            project,
            speakers,
            snapshot,
            hash,
            reasons,
            se_raw_gains,
        } = &work.projections[&track.project_id];
        let mut project = project.clone();
        report.reasons.extend(reasons.iter().cloned());
        let levels = &work.levels;
        let common = work.common;
        let drops = &checked.drops;
        let evidence = &checked.evidence;
        let temp = tempfile::tempdir_in(&self.work.output)?;
        let assets = work.staging.path().join(&track.project_id);
        project.global_output_gain_db = 0.;
        distribute_voice_track_gains(&mut project, common).map_err(gain_stop)?;
        apply_se_common_gain(&mut project, se_raw_gains, common)?;
        let mut gains = BTreeMap::new();
        for (speaker, audio) in &track.voices {
            let reference = levels.levels[&(speaker.clone(), audio.recording_session.clone())];
            let offset =
                otohane_plan::gain_plan::quantize(levels.median - reference).map_err(invalid)?;
            gains.insert(speaker.clone(),serde_json::json!({"recording_session":audio.recording_session,"normal_lufs":reference,"offset_db":offset}));
            if let Some(energy) = drops.get(speaker) {
                let mut findings = edit::drop_findings(energy, &track.name, offset + common)?;
                for reason in &mut findings {
                    if let OutcomeReason::EditFinding { finding, .. } = reason {
                        finding["speaker"] = speaker.as_str().into();
                    }
                }
                if !findings.is_empty() {
                    report.status = Status::Incomplete;
                    report.reasons.extend(findings);
                }
            }
            if offset >= 6. {
                report.reasons.push(OutcomeReason::EditFinding{track:track.name.clone(),blocking:false,finding:serde_json::json!({"kind":"excessive_offset_boost","speaker":speaker,"offset_db":offset})});
            }
        }
        if report.status == Status::Incomplete && !self.args.draft {
            return Ok(ComputedTrack::from_result(report));
        }
        let rendered = temp.path().join("soundcraft");
        let bounce = render_speaker_projection(
            &project,
            speakers,
            ProjectionBinding {
                snapshot_sha256: snapshot,
                ir_sha256: hash,
            },
            &self.settings.soundcraft,
            &rendered,
        )
        .map_err(invalid)?;
        let edit = self
            .edit_path(track, true, &self.args.edit, "edit.json")?
            .ok_or_else(|| invalid("missing voice edit"))?;
        let cast = (!self.work.cast.is_empty()).then_some(&self.work.cast);
        if !self.args.draft {
            let script = Script::load_with_cast(&track.script, cast)?;
            let (projection, projection_sha256) = pass::speaker_qa::projection(&script, timeline)?;
            let mut measurements = BTreeMap::new();
            let mut settings = BTreeMap::new();
            let mut lanes = Vec::new();
            for lane in track.lanes() {
                let speaker = lane
                    .speaker
                    .clone()
                    .ok_or_else(|| invalid("missing voice lane speaker"))?;
                let prepared = self.prepared(&lane)?;
                if script.sha256 != evidence[&speaker].script_hash
                    || hash_path(&evidence[&speaker].map)? != evidence[&speaker].map_hash
                {
                    return Err(invalid("speaker inputs changed during render").into());
                }
                let transcripts = self.transcripts(&lane)?;
                let gain = GainDb::new(
                    ((gains[&speaker]["offset_db"]
                        .as_f64()
                        .ok_or_else(|| invalid("missing speaker gain offset"))?
                        + common)
                        * 10.)
                        .round()
                        / 10.,
                )
                .map_err(invalid)?;
                lanes.push((speaker, prepared, transcripts, gain));
            }
            let mut inputs = Vec::new();
            for (speaker, prepared, transcripts, gain) in &lanes {
                let options = self.options(prepared, transcripts.as_ref(), &[])?;
                inputs.push((speaker, prepared, options, *gain));
            }
            let measured: Vec<_> = std::thread::scope(|scope| {
                let handles: Vec<_> = inputs
                    .into_iter()
                    .map(|(speaker, prepared, options, gain)| {
                        let (bounce, rendered, evidence) = (&bounce, &rendered, &evidence);
                        scope.spawn(move || {
                            pass::speaker_qa::measure(
                                pass::speaker_qa::LaneQa {
                                    track: prepared,
                                    work: self.work,
                                    speaker,
                                    timeline,
                                    evidence: &evidence[speaker],
                                    gain,
                                    render: bounce,
                                    root: rendered,
                                    options: &options,
                                },
                                &self.work.project,
                            )
                        })
                    })
                    .collect();
                handles
                    .into_iter()
                    .map(|handle| {
                        handle
                            .join()
                            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                    })
                    .collect()
            });
            for ((speaker, prepared, _, _), measured) in lanes.iter().zip(measured) {
                let (qa, issues) = measured?;
                for issue in issues {
                    report.status = Status::Incomplete;
                    report.reasons.push(issue);
                }
                settings.insert(speaker.clone(), prepared.build_settings_sha256.to_hex());
                measurements.insert(speaker.clone(), qa);
            }
            let track_decisions = self.work.load_track_decisions(&track.name)?;
            let mut ears = Vec::new();
            for finding in &bounce.ear_findings {
                let bytes = serde_json::to_vec(finding).map_err(invalid)?;
                let fingerprint = pass::digest(&bytes)?.to_hex();
                let id = format!(
                    "{}.{}.{}.{}.{}-{}",
                    finding.check,
                    finding.speaker,
                    finding.block_id,
                    finding.ear,
                    finding.range[0],
                    finding.range[1]
                );
                let detail = serde_json::json!({"finding":finding,"id":id,"fingerprint":fingerprint,"acceptance":serde_json::Value::Null});
                report.reasons.push(OutcomeReason::Review(id));
                ears.push(detail);
            }
            let staging_root = self.staging.as_ref().expect("production staging").path();
            let stage = staging_root.join(&track.project_id);
            let output_dir = self.work.output.join(&track.project_id);
            let ledgers = checked
                .ledgers
                .as_ref()
                .ok_or_else(|| invalid("missing decoded speaker ledgers"))?;
            let published = pass::speaker_qa::publish(pass::speaker_qa::Publication {
                out: &output_dir,
                staging: Some(&stage),
                track,
                cast,
                edit: &edit,
                decisions: evidence
                    .first_key_value()
                    .ok_or_else(|| invalid("missing checked lanes"))?
                    .1
                    .decisions,
                script: &script,
                timeline,
                rendered: &rendered,
                render: &bounce,
                projection: &projection,
                speakers: pass::speaker_qa::SpeakerBuild {
                    project: track.project_id.clone(),
                    projection_sha256,
                    settings,
                    measurements,
                    ears,
                    gains,
                },
                median_lufs: levels.median,
                common_gain_db: common,
                local_voice_diff_lu: self.work.resolved_settings.qc.local_voice_diff_lu,
                gain_reference: work.gain_reference,
                track_decisions: track_decisions.as_ref(),
                ledgers,
                reasons: &report.reasons,
                assets: assets.clone(),
                work_gain: &work.inputs,
            })?;
            report.status = published.status;
            report.reasons = published.reasons;
            report.artifacts.push(published.artifact.clone());
            let staged_artifact = (!published.reused).then_some(published.artifact);
            let build = published.build_id;
            if let Some(reference) = work.pending_gain_reference {
                let staged_ref =
                    staging_root.join(format!("gain-reference-{}.json", track.project_id));
                match otohane_io::work::save_gain_reference(&staged_ref, &reference) {
                    Ok(()) => {}
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => return Err(VoicePassError::Publication(error)),
                }
            }
            let pending_build = PendingBuild {
                state: self.state_path(track),
                staged_artifact,
                published: Published {
                    analysis_root: store_path(
                        self.work_root,
                        &evidence
                            .first_key_value()
                            .expect("checked lanes")
                            .1
                            .archive_root,
                    )?,
                    analysis_id: timeline
                        .lanes
                        .first_key_value()
                        .expect("checked lanes")
                        .1
                        .analysis_id
                        .clone(),
                    edit_ledger: store_path(self.work_root, &edit)?,
                    edit: None,
                    build_id: build.to_hex(),
                    companions: evidence
                        .iter()
                        .map(|(speaker, lane)| {
                            let mut paths = EditReference {
                                catalog: Some(lane.map.clone()),
                                drop_heard: lane.heard.clone(),
                            };
                            paths.store(self.work_root)?;
                            Ok(AnalysisReference {
                                track: speaker.clone(),
                                root: store_path(self.work_root, &lane.archive_root)?,
                                id: timeline.lanes[speaker].analysis_id.clone(),
                                edit_ledger: store_path(self.work_root, &edit)?,
                                edit: Some(paths),
                            })
                        })
                        .collect::<io::Result<Vec<_>>>()?,
                },
            };
            return Ok(ComputedTrack {
                result: report,
                pending_analysis: vec![],
                pending_build: Some(pending_build),
            });
        }
        let mix = pass::replace_draft_mix(
            &self.work.output,
            self.work,
            track,
            &rendered.join("mix.wav"),
        )?;
        report.artifacts.push(mix);
        report.draft_mix_sha256 = Some(bounce.wavs["mix"].wav_sha256.clone());
        Ok(ComputedTrack::from_result(report))
    }

    #[expect(
        clippy::type_complexity,
        reason = "Projection output bundles session, speaker map, hashes, and raw SE gains"
    )]
    fn speaker_projection(
        &self,
        track: &Track,
        timeline: &mut Timeline,
        levels: &voices_gain::SessionLevels,
        temp: &Path,
        report: &mut TrackResult,
    ) -> Result<
        (
            SessionProjection,
            BTreeMap<String, String>,
            String,
            String,
            BTreeMap<String, (f64, f64)>,
        ),
        VoicePassError,
    > {
        let cast = (!self.work.cast.is_empty()).then_some(&self.work.cast);
        let script = Script::load_with_cast(&track.script, cast)?;
        let mut project = self.voice_projection(track, timeline)?;
        apply_session_levels(&mut project, &track.voices, levels)?;
        let speakers = timeline
            .lanes
            .iter()
            .map(|(s, l)| (s.clone(), l.source.clone()))
            .collect();
        let identities: BTreeMap<_, _> = timeline
            .lanes
            .iter()
            .map(|(s, l)| (s, &l.snapshot_sha256))
            .collect();
        let snapshot = pass::digest(&serde_json::to_vec(&identities).map_err(invalid)?)?.to_hex();
        let mut se_raw_gains = BTreeMap::new();

        if script.se_cues().next().is_some() {
            let prepared = self.prepared(&track.lanes()[0])?;
            for (cue_id, pan) in self.work.se_pan_adjustments(track, &script)? {
                timeline.pans.insert(cue_id, pan.value());
            }
            let (effects, findings, raw_gains) = pass::speaker_effects(
                &prepared,
                track,
                &script,
                timeline,
                program_clock(&prepared)?,
                levels.median,
            )?;
            se_raw_gains = raw_gains;
            timeline.se = effects
                .se()
                .iter()
                .map(|e| otohane_io::timeline_v3::Effect {
                    id: e.id().as_str().into(),
                    asset: e.asset().media().id().as_str().into(),
                    playback: Some(
                        match e.playback() {
                            otohane_plan::se::Playback::Once => "once",
                            otohane_plan::se::Playback::Repeat => "repeat",
                        }
                        .into(),
                    ),
                    fade_in_frames: e.fade_in_frames(),
                    fade_out_frames: e.fade_out_frames(),
                    source: [e.source().start().value(), e.source().end().value()],
                    program: [e.program().start().value(), e.program().end().value()],
                    gain_db: e.gain().db(),
                    pan: e.pan().value(),
                })
                .collect();
            timeline.program_frames = effects.length();
            project.program_frame_count = effects.length().into();
            let hash = pass::digest(&serde_json::to_vec(timeline).map_err(invalid)?)?.to_hex();
            let media = otohane_render::program::project_speaker_effects(
                &prepared,
                &effects,
                &mut project,
                temp,
                snapshot.clone(),
                hash,
            )?;
            fs::write(
                temp.join("se-render.json"),
                serde_json::to_vec_pretty(&media).map_err(invalid)?,
            )?;
            for finding in findings {
                report.reasons.push(OutcomeReason::EditFinding {
                    track: track.name.clone(),
                    blocking: false,
                    finding,
                });
            }
        }
        let hash = pass::digest(&serde_json::to_vec(timeline).map_err(invalid)?)?.to_hex();
        Ok((project, speakers, snapshot, hash, se_raw_gains))
    }

    fn voice_projection(
        &self,
        track: &Track,
        timeline: &Timeline,
    ) -> io::Result<SessionProjection> {
        let mut project = SessionProjection {
            sample_rate: timeline.program_clock.into(),
            program_frame_count: timeline.program_frames.into(),
            media: vec![],
            tracks: vec![],
            regions: vec![],
            se_media: vec![],
            se_tracks: vec![],
            se_regions: vec![],
            global_output_gain_db: 0.,
        };
        for lane_track in track.lanes() {
            let speaker = lane_track.speaker.as_ref().expect("bound voice");
            let lane = &timeline.lanes[speaker];
            let prepared = self.prepared(&lane_track)?;
            for input in
                otohane_render::voice_lanes::voice_lanes_for_work(&prepared.snapshot, self.work)
                    .map_err(invalid)?
            {
                let source = input.audio.media().id().as_str();
                let track_id = format!("{speaker}:{}", input.role());
                project.media.push(VoiceMediaReference {
                    media_id: source.into(),
                    source_id: source.into(),
                    path: input
                        .path
                        .to_str()
                        .ok_or_else(|| invalid("invalid audio path"))?
                        .into(),
                    content_sha256: input.audio.sha256().to_hex(),
                    frame_count: input.audio.media().frames().into(),
                });
                project.tracks.push(VoiceTrackProjection {
                    track_id: track_id.clone(),
                    speaker: Some(speaker.clone()),
                    source_id: source.into(),
                    roles: vec![input.role().into()],
                    display_name: Some(track_id.clone()),
                    muted: input.muted,
                    gain_db: 0.,
                });
                for (index, clip) in lane.clips.iter().enumerate() {
                    let incoming = index.checked_sub(1).and_then(|i| lane.crossfades.get(&i));
                    let outgoing = lane.crossfades.get(&index);
                    let start = incoming.map_or(clip.program[0], |f| f.program[1]);
                    let end = outgoing.map_or(clip.program[1], |f| f.program[1]);
                    project.regions.push(VoiceRegionProjection {
                        utterance: Some(otohane_render::projection::session::VoiceRegion {
                            block_id: clip.block_id.clone(),
                            utterance_id: clip.utterance_id.clone(),
                            role: clip.role.clone(),
                        }),
                        region_id: format!("{track_id}-{}", index + 1),
                        track_id: track_id.clone(),
                        media_id: source.into(),
                        program_start_frame: start.into(),
                        source_start_frame: incoming
                            .map_or(clip.source[0], |f| f.right_read[1])
                            .into(),
                        frame_count: (end - start).into(),
                        display_name: Some(clip.utterance_id.clone()),
                        gain_db: region_gain_db(&clip.role, track.overlay_gain_db),
                        muted: false,
                        fade_in_frames: clip.fade_in.into(),
                        fade_out_frames: outgoing
                            .map_or(clip.fade_out, |f| f.program[1] - f.program[0])
                            .into(),
                        fade_out_type: if outgoing.is_some() { 5 } else { 0 },
                    });
                }
            }
        }
        Ok(project)
    }
}

fn apply_session_levels(
    project: &mut SessionProjection,
    voices: &BTreeMap<String, otohane_io::work::AudioPaths>,
    levels: &voices_gain::SessionLevels,
) -> io::Result<()> {
    for region in &mut project.regions {
        let speaker = project
            .tracks
            .iter()
            .find(|t| t.track_id == region.track_id)
            .and_then(|t| t.speaker.as_ref())
            .ok_or_else(|| invalid("unbound voice region"))?;
        let audio = &voices[speaker];
        let reference = levels.levels[&(speaker.clone(), audio.recording_session.clone())];
        let session_gain_db =
            otohane_plan::gain_plan::quantize(levels.median - reference).map_err(invalid)?;
        region.gain_db += session_gain_db;
    }
    distribute_voice_track_gains(project, 0.0)
}

fn distribute_voice_track_gains(project: &mut SessionProjection, delta_db: f64) -> io::Result<()> {
    if !delta_db.is_finite() {
        return Err(invalid("non-finite voice gain delta"));
    }
    for track in &mut project.tracks {
        let mut indices = Vec::new();
        let mut targets = Vec::new();
        for (idx, region) in project.regions.iter().enumerate() {
            if region.track_id == track.track_id {
                let composite =
                    otohane_plan::gain_plan::quantize(track.gain_db + region.gain_db + delta_db)
                        .map_err(invalid)?;
                indices.push(idx);
                targets.push(composite);
            }
        }
        if targets.is_empty() {
            continue;
        }
        let min_g = targets.iter().copied().fold(f64::INFINITY, f64::min);
        let max_g = targets.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let lower = (max_g - SOUNDCRAFT_REGION_MAX_DB).max(SOUNDCRAFT_TRACK_MIN_DB);
        let upper = (min_g - SOUNDCRAFT_REGION_MIN_DB).min(SOUNDCRAFT_TRACK_MAX_DB);
        let label = track.speaker.as_deref().unwrap_or(track.track_id.as_str());
        if lower > upper + 1e-9 {
            return Err(invalid(format!(
                "speaker {label}: composite gain [{min_g:.1} dB, {max_g:.1} dB] cannot be represented within SoundCraft track [{SOUNDCRAFT_TRACK_MIN_DB}, {SOUNDCRAFT_TRACK_MAX_DB}] and region [{SOUNDCRAFT_REGION_MIN_DB}, {SOUNDCRAFT_REGION_MAX_DB}] limits"
            )));
        }
        let fader =
            otohane_plan::gain_plan::quantize(0.0_f64.clamp(lower, upper)).map_err(invalid)?;
        if !(SOUNDCRAFT_TRACK_MIN_DB..=SOUNDCRAFT_TRACK_MAX_DB).contains(&fader) {
            return Err(invalid(format!(
                "speaker {label}: track fader {fader:.1} dB for composite [{min_g:.1} dB, {max_g:.1} dB] is outside SoundCraft limits"
            )));
        }
        track.gain_db = fader;
        for (idx, target) in indices.into_iter().zip(targets) {
            let region_gain = otohane_plan::gain_plan::quantize(target - fader).map_err(invalid)?;
            if !(SOUNDCRAFT_REGION_MIN_DB..=SOUNDCRAFT_REGION_MAX_DB).contains(&region_gain) {
                return Err(invalid(format!(
                    "speaker {label}: region gain {region_gain:.1} dB (composite {target:.1} dB) is outside SoundCraft limits"
                )));
            }
            project.regions[idx].gain_db = region_gain;
        }
    }
    Ok(())
}

fn apply_se_common_gain(
    project: &mut SessionProjection,
    se_raw_gains: &BTreeMap<String, (f64, f64)>,
    common: f64,
) -> io::Result<()> {
    for track in &mut project.se_tracks {
        let regions = project
            .se_regions
            .iter_mut()
            .filter(|r| r.track_id == track.track_id)
            .collect::<Vec<_>>();
        let net = regions
            .iter()
            .map(|r| {
                let (word_db, layer_db) = se_raw_gains
                    .get(&r.placement_id)
                    .copied()
                    .unwrap_or((r.instruction_gain_db, 0.0));
                otohane_plan::gain_plan::se_mix_gain(common, word_db, layer_db)
            })
            .collect::<otohane_plan::Result<Vec<_>>>()
            .map_err(invalid)?;
        let split = otohane_plan::gain_plan::split_net_gains(&net).map_err(invalid)?;
        track.gain_db = split.fader.db();
        for (r, g) in regions.into_iter().zip(split.placements) {
            r.gain_db = g.region.db();
            r.instruction_gain_db = g.net.db();
        }
    }
    Ok(())
}

fn region_gain_db(role: &str, overlay_gain_db: f64) -> f64 {
    if role == "overlay" {
        overlay_gain_db
    } else {
        0.0
    }
}

#[cfg(test)]
mod overlay_gain_tests {
    use super::{
        apply_se_common_gain, apply_session_levels, distribute_voice_track_gains, region_gain_db,
        voices_gain,
    };
    use otohane_io::work::AudioPaths;
    use otohane_render::projection::session::{
        SeRegionProjection, SeTrackProjection, SessionProjection, VoiceRegion,
        VoiceRegionProjection, VoiceTrackProjection,
    };
    use std::collections::BTreeMap;
    use std::path::PathBuf;

    #[test]
    fn region_gain_applies_only_to_overlay_role() {
        assert_eq!(region_gain_db("overlay", -8.0), -8.0);
        assert_eq!(region_gain_db("lead", -8.0), 0.0);
        assert_eq!(region_gain_db("peer", -8.0), 0.0);
        assert_eq!(region_gain_db("overlay", 0.0), 0.0);
    }

    #[test]
    fn session_levels_preserve_overlay_attenuation() {
        let audio = AudioPaths {
            recording_session: "s1".into(),
            reference_lufs: None,
            edit: PathBuf::from("a.wav"),
            delivery: None,
            processed: None,
            marker: None,
        };
        let mut voices = BTreeMap::new();
        voices.insert("A".into(), audio.clone());
        voices.insert("B".into(), audio);
        let overlay_gain_db = -8.0;
        let make_region = |id: &str, track_id: &str, role: &str| VoiceRegionProjection {
            utterance: Some(VoiceRegion {
                block_id: "b1".into(),
                utterance_id: id.into(),
                role: role.into(),
            }),
            region_id: id.into(),
            track_id: track_id.into(),
            media_id: "m1".into(),
            program_start_frame: 0,
            source_start_frame: 0,
            frame_count: 48000,
            display_name: None,
            gain_db: region_gain_db(role, overlay_gain_db),
            muted: false,
            fade_in_frames: 0,
            fade_out_frames: 0,
            fade_out_type: 0,
        };
        let mut project = SessionProjection {
            sample_rate: 48000,
            program_frame_count: 48000,
            media: vec![],
            tracks: vec![
                VoiceTrackProjection {
                    track_id: "A:edit".into(),
                    speaker: Some("A".into()),
                    source_id: "m1".into(),
                    roles: vec!["edit".into()],
                    display_name: None,
                    muted: false,
                    gain_db: 0.0,
                },
                VoiceTrackProjection {
                    track_id: "B:edit".into(),
                    speaker: Some("B".into()),
                    source_id: "m1".into(),
                    roles: vec!["edit".into()],
                    display_name: None,
                    muted: false,
                    gain_db: 0.0,
                },
            ],
            regions: vec![
                make_region("r1", "A:edit", "lead"),
                make_region("r2", "B:edit", "overlay"),
                make_region("r3", "B:edit", "peer"),
            ],
            se_media: vec![],
            se_tracks: vec![],
            se_regions: vec![],
            global_output_gain_db: 0.0,
        };
        let mut levels_map = BTreeMap::new();
        levels_map.insert(("A".into(), "s1".into()), -26.0);
        levels_map.insert(("B".into(), "s1".into()), -22.5);
        let levels = voices_gain::SessionLevels {
            median: -24.0,
            levels: levels_map,
        };
        apply_session_levels(&mut project, &voices, &levels).unwrap();
        assert_eq!(project.regions[0].gain_db, 2.0);
        assert_eq!(project.regions[1].gain_db, -9.5);
        assert_eq!(project.regions[2].gain_db, -1.5);
    }

    fn make_projection(overlay_gain_db: f64) -> (SessionProjection, BTreeMap<String, AudioPaths>) {
        let audio = AudioPaths {
            recording_session: "s1".into(),
            reference_lufs: None,
            edit: PathBuf::from("a.wav"),
            delivery: None,
            processed: None,
            marker: None,
        };
        let mut voices = BTreeMap::new();
        voices.insert("A".into(), audio.clone());
        voices.insert("B".into(), audio);
        let make_region = |id: &str, track_id: &str, role: &str| VoiceRegionProjection {
            utterance: Some(VoiceRegion {
                block_id: "b1".into(),
                utterance_id: id.into(),
                role: role.into(),
            }),
            region_id: id.into(),
            track_id: track_id.into(),
            media_id: "m1".into(),
            program_start_frame: 0,
            source_start_frame: 0,
            frame_count: 48000,
            display_name: None,
            gain_db: region_gain_db(role, overlay_gain_db),
            muted: false,
            fade_in_frames: 0,
            fade_out_frames: 0,
            fade_out_type: 0,
        };
        let project = SessionProjection {
            sample_rate: 48000,
            program_frame_count: 48000,
            media: vec![],
            tracks: vec![
                VoiceTrackProjection {
                    track_id: "A:edit".into(),
                    speaker: Some("A".into()),
                    source_id: "m1".into(),
                    roles: vec!["edit".into()],
                    display_name: None,
                    muted: false,
                    gain_db: 0.0,
                },
                VoiceTrackProjection {
                    track_id: "B:edit".into(),
                    speaker: Some("B".into()),
                    source_id: "m1".into(),
                    roles: vec!["edit".into()],
                    display_name: None,
                    muted: false,
                    gain_db: 0.0,
                },
            ],
            regions: vec![
                make_region("r1", "A:edit", "lead"),
                make_region("r2", "B:edit", "overlay"),
                make_region("r3", "B:edit", "peer"),
            ],
            se_media: vec![],
            se_tracks: vec![],
            se_regions: vec![],
            global_output_gain_db: 0.0,
        };
        (project, voices)
    }

    #[test]
    fn overlay_gain_is_quantized_before_measurement_so_final_matches_delta() {
        let (mut project, voices) = make_projection(-6.04);
        let levels = voices_gain::SessionLevels {
            median: -24.0,
            levels: BTreeMap::from([
                (("A".into(), "s1".into()), -24.0),
                (("B".into(), "s1".into()), -24.0),
            ]),
        };
        apply_session_levels(&mut project, &voices, &levels).unwrap();
        let measured_overlay = project.tracks[1].gain_db + project.regions[1].gain_db;
        assert_eq!(measured_overlay, -6.0);

        let common = 2.0;
        distribute_voice_track_gains(&mut project, common).unwrap();
        let final_overlay = project.tracks[1].gain_db + project.regions[1].gain_db;
        assert_eq!(final_overlay, -4.0);
        assert_eq!(final_overlay - measured_overlay, common);
    }

    #[test]
    fn overlay_and_negative_session_offset_distribute_across_track_and_region_within_soundcraft_bounds(
    ) {
        let (mut project, voices) = make_projection(-144.0);
        let levels = voices_gain::SessionLevels {
            median: -24.0,
            levels: BTreeMap::from([
                (("A".into(), "s1".into()), -24.0),
                (("B".into(), "s1".into()), -23.0), // session offset = -1.0 dB -> overlay composite -145.0 dB
            ]),
        };
        apply_session_levels(&mut project, &voices, &levels).unwrap();
        assert_eq!(project.tracks[1].gain_db, -1.0);
        assert_eq!(project.regions[1].gain_db, -144.0);
        assert_eq!(project.regions[2].gain_db, 0.0);
        assert_eq!(
            project.tracks[1].gain_db + project.regions[1].gain_db,
            -145.0
        );
        assert_eq!(project.tracks[1].gain_db + project.regions[2].gain_db, -1.0);

        // Adding negative common gain continues to stay within SoundCraft bounds.
        distribute_voice_track_gains(&mut project, -5.0).unwrap();
        assert_eq!(project.tracks[1].gain_db, -6.0);
        assert_eq!(project.regions[1].gain_db, -144.0);
        assert_eq!(project.regions[2].gain_db, 0.0);
        assert_eq!(
            project.tracks[1].gain_db + project.regions[1].gain_db,
            -150.0
        );
    }

    #[test]
    fn unrepresentable_composite_gain_fails_early_with_speaker_and_db() {
        let (mut project, voices) = make_projection(-144.0);
        let levels = voices_gain::SessionLevels {
            median: -180.0,
            levels: BTreeMap::from([
                (("A".into(), "s1".into()), -180.0),
                (("B".into(), "s1".into()), -30.0), // session offset = -150.0 dB -> overlay composite -294.0 dB < -288.0 dB
            ]),
        };
        let err = apply_session_levels(&mut project, &voices, &levels).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("B"), "{msg}");
        assert!(msg.contains("-294.0"), "{msg}");
    }

    #[test]
    fn multi_speaker_se_common_gain_matches_single_round_se_mix_gain() {
        let mut project = SessionProjection {
            sample_rate: 48000,
            program_frame_count: 48000,
            media: vec![],
            tracks: vec![],
            regions: vec![],
            se_media: vec![],
            se_tracks: vec![SeTrackProjection {
                track_id: "se:sfx:1:1".into(),
                display_name: "01 SE".into(),
                muted: false,
                gain_db: 0.0,
                pan: 0.0,
            }],
            se_regions: vec![SeRegionProjection {
                region_id: "se-region:se:se1:0:0".into(),
                placement_id: "se:se1:0".into(),
                track_id: "se:sfx:1:1".into(),
                media_id: "se:tap".into(),
                program_start_frame: 0,
                source_start_frame: 0,
                frame_count: 4800,
                gain_db: -0.1,
                pan: 0.0,
                fade_in_frames: 0,
                fade_out_frames: 0,
                instruction_gain_db: -0.1,
                muted: false,
            }],
            global_output_gain_db: 0.0,
        };
        let raw_gains = BTreeMap::from([("se:se1:0".into(), (-0.05, 0.0))]);
        apply_se_common_gain(&mut project, &raw_gains, 1.0).unwrap();
        assert_eq!(project.se_regions[0].instruction_gain_db, 1.0);
        assert_eq!(
            project.se_tracks[0].gain_db + project.se_regions[0].gain_db,
            1.0
        );
    }
}
