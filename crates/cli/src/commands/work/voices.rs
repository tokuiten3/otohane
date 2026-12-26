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
}

pub(super) struct VoiceWork {
    staging: tempfile::TempDir,
    levels: voices_gain::SessionLevels,
    projections: BTreeMap<String, VoiceProjection>,
    inputs: BTreeMap<String, pass::speaker_qa::GainTrack>,
    common: f64,
    pending_gain_reference: Option<otohane_plan::edit::GainReference>,
}

struct VoiceProjection {
    timeline: Timeline,
    project: SessionProjection,
    speakers: BTreeMap<String, String>,
    snapshot: String,
    hash: String,
    reasons: Vec<OutcomeReason>,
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
            .map(|all| pass::digest(&otohane_io::edit_v4::encode(all)?))
            .transpose()?;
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
            let lane_edit = if let Some(facts) = &heard {
                let bytes = otohane_io::edit_v3::encode_edit_v3(voice.edit())?;
                pass::facts::apply_to_ledger(bytes.as_bytes(), facts, &lane.audio.edit)?
            } else {
                (voice.edit().clone(), BTreeMap::new(), BTreeMap::new())
            };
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
        let timeline = if !inputs.is_empty() && report.status == Status::Complete {
            let script = Script::load_with_cast(&track.script, cast)?;
            let prepared = self.prepared(&track.lanes()[0])?;
            let rate = program_clock(&prepared)?.rate();
            let spacing = pass::standalone_lengths(&script, &prepared, rate)?;
            let timeline = Timeline::plan_with_spacing(&script, &inputs, rate.hz(), &spacing)?;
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
        path.as_deref()
            .map(pass::facts::refuse_legacy)
            .transpose()?;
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
        let levels = voices_gain::session_levels_with_cast(&tracks, cast)?;
        fs::create_dir_all(&self.work.output)?;
        let staging = tempfile::tempdir_in(&self.work.output)?;
        let mut projections = BTreeMap::new();
        let mut peak = 0_f64;
        for (def, mut timeline) in tracks {
            let dir = staging.path().join(&def.project_id);
            fs::create_dir(&dir)?;
            let mut diagnostics = TrackResult::new(def, Status::Complete, vec![], vec![], None);
            let (mut project, speakers, snapshot, hash) =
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
                },
            );
        }
        let (common, pending_gain_reference) = if let Some(target_lufs) =
            self.work.resolved_settings.editing.voice.target_lufs
        {
            if !peak.is_finite() || peak <= 0.0 || peak >= 1.0 - 1.0 / 8_388_608.0 {
                return Err(invalid("silent or clipped mix peak measurement").into());
            }
            let measured_peak_dbfs = 20.0 * peak.log10() + 24.0;
            let existing = self.work.load_gain_reference()?;
            if let Some(frozen) = existing {
                if (frozen.output_lufs - target_lufs).abs() > 1e-6 {
                    return Err(invalid(format!(
                        "editing.voice.target_lufs ({target_lufs}) differs from frozen gain-reference.json ({})",
                        frozen.output_lufs
                    ))
                    .into());
                }
            }
            let reference = match existing {
                Some(frozen) => frozen,
                None => otohane_plan::gain_plan::freeze_gain_reference(
                    levels.median,
                    measured_peak_dbfs,
                    target_lufs,
                    otohane_plan::edit::DEFAULT_PEAK_CEILING_DBFS,
                )
                .map_err(invalid)?,
            };
            let common = reference
                .track_gain_db(levels.median, measured_peak_dbfs)
                .map_err(invalid)?;
            (common, existing.is_none().then_some(reference))
        } else {
            (
                otohane_plan::gain_plan::common_from_mix_peak(peak, -24.).map_err(invalid)?,
                None,
            )
        };
        Ok(VoiceWork {
            staging,
            levels,
            projections,
            inputs,
            common,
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
        for region in &mut project.regions {
            region.gain_db = ((region.gain_db + common) * 10.).round() / 10.;
        }
        for track in &mut project.se_tracks {
            let regions = project
                .se_regions
                .iter_mut()
                .filter(|r| r.track_id == track.track_id)
                .collect::<Vec<_>>();
            let net = regions
                .iter()
                .map(|r| GainDb::new(r.instruction_gain_db + common))
                .collect::<otohane_plan::Result<Vec<_>>>()
                .map_err(invalid)?;
            let split = otohane_plan::gain_plan::split_net_gains(&net).map_err(invalid)?;
            track.gain_db = split.fader.db();
            for (r, g) in regions.into_iter().zip(split.placements) {
                r.gain_db = g.region.db();
                r.instruction_gain_db = g.net.db();
            }
        }
        let mut gains = BTreeMap::new();
        for (speaker, audio) in &track.voices {
            let reference = levels.levels[&(speaker.clone(), audio.recording_session.clone())];
            let offset = (10. * (levels.median - reference)).round() / 10.;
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
        use crate::commands::voice_draft;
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
                let options = self.options(prepared, transcripts.as_ref(), &[], None)?;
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
                let accepted_reason = evidence[&finding.speaker]
                    .ledger
                    .ledger()
                    .accepted_findings()
                    .iter()
                    .find(|a| a.finding_id.as_str() == id && a.fingerprint == fingerprint)
                    .map(|a| a.reason.as_str())
                    .or_else(|| {
                        track_decisions.as_ref().and_then(|decisions| {
                            decisions
                                .accepted_findings
                                .iter()
                                .find(|a| a.finding_id == id && a.fingerprint == fingerprint)
                                .map(|a| a.reason.as_str())
                        })
                    });
                let detail = serde_json::json!({"finding":finding,"id":id,"fingerprint":fingerprint,"acceptance":accepted_reason});
                if accepted_reason.is_none() {
                    report.status = Status::Incomplete;
                }
                report.reasons.push(OutcomeReason::EditFinding {
                    track: track.name.clone(),
                    blocking: accepted_reason.is_none(),
                    finding: detail.clone(),
                });
                ears.push(detail);
            }
            let stage = self
                .staging
                .as_ref()
                .expect("production staging")
                .path()
                .join(&track.project_id);
            let build = pass::speaker_qa::publish(pass::speaker_qa::Publication {
                out: &stage,
                track,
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
                status: report.status,
                reasons: &report.reasons,
                assets: assets.clone(),
                work_gain: &work.inputs,
            })?;
            let staged = stage.join(build.to_hex());
            report.artifacts.push(staged.clone());
            let existing = self
                .work
                .output
                .join(&track.project_id)
                .join(build.to_hex());
            let staged_artifact = if existing.exists() {
                pass::speaker_qa::verify(&existing, track)?;
                report.artifacts[0] = existing;
                None
            } else {
                Some(staged)
            };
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
            if let Some(reference) = work.pending_gain_reference {
                if !self.work.gain_reference_path().exists() {
                    self.work.save_gain_reference(&reference)?;
                }
            }
            return Ok(ComputedTrack {
                result: report,
                pending_analysis: vec![],
                pending_build: Some(pending_build),
            });
        }
        let receipt = voice_draft::Receipt {
            artifact_contract: Some("otohane.build-artifacts.v2".into()),
            project: track.project_id.clone(),
            script_sha256: Script::load_with_cast(&track.script, cast)?.sha256,
            timeline_sha256: hash.clone(),
            snapshot_sha256: snapshot.clone(),
            analysis_id: pass::digest(
                &serde_json::to_vec(
                    &timeline
                        .lanes
                        .iter()
                        .map(|(k, l)| (k, &l.analysis_id))
                        .collect::<BTreeMap<_, _>>(),
                )
                .map_err(invalid)?,
            )?
            .to_hex(),
            decisions_sha256: hash_path(&edit)?.to_hex(),
            mix_sha256: bounce.wavs["mix"].wav_sha256.clone(),
            common_gain_db: common,
            gains,
        };
        let receipt_bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
        let drafts = self.state_root().join("drafts").join(&track.project_id);
        fs::create_dir_all(&drafts)?;
        let id = BuildId::parse_hex(&pass::digest(&receipt_bytes)?.to_hex())?;
        let bundle = drafts.join(id.to_hex());
        let publish = |stage: &Path| -> io::Result<()> {
            fs::write(
                stage.join("timeline.json"),
                serde_json::to_vec(timeline).map_err(invalid)?,
            )?;
            fs::write(stage.join(voice_draft::REPORT), &receipt_bytes)?;
            let media = assets.join("se-render.json");
            if media.is_file() {
                otohane_io::filesystem::clone_or_copy(
                    &media,
                    &stage.join("se-render.json"),
                    otohane_io::filesystem::CopyStrategy::Auto,
                )?;
            }
            otohane_io::filesystem::clone_or_copy(
                &rendered.join("mix.wav"),
                &stage.join("mix.wav"),
                otohane_io::filesystem::CopyStrategy::Auto,
            )?;
            Ok(())
        };
        otohane_io::build_artifacts::publish_build(
            &drafts,
            id,
            otohane_io::build_artifacts::BuildCheckout::UncommittedOrUnknown,
            publish,
        )?;
        voice_draft::verify_bundle(&bundle, &track.project_id, &receipt_bytes)?;
        let mix = pass::replace_draft_mix(
            &self.work.output,
            self.work,
            track,
            &rendered.join("mix.wav"),
        )?;
        report
            .artifacts
            .extend([mix, bundle.join(voice_draft::REPORT)]);
        report.draft_mix_sha256 = Some(bounce.wavs["mix"].wav_sha256.clone());
        Ok(ComputedTrack::from_result(report))
    }

    fn speaker_projection(
        &self,
        track: &Track,
        timeline: &mut Timeline,
        levels: &voices_gain::SessionLevels,
        temp: &Path,
        report: &mut TrackResult,
    ) -> Result<(SessionProjection, BTreeMap<String, String>, String, String), VoicePassError> {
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

        if script.se_cues().next().is_some() {
            let prepared = self.prepared(&track.lanes()[0])?;
            let (effects, findings) = pass::speaker_effects(
                &prepared,
                track,
                &script,
                timeline,
                program_clock(&prepared)?,
                levels.median,
            )?;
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
        Ok((project, speakers, snapshot, hash))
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
        let session_gain_db = (10. * (levels.median - reference)).round() / 10.;
        region.gain_db += session_gain_db;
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
    use super::{apply_session_levels, region_gain_db, voices_gain};
    use otohane_io::work::AudioPaths;
    use otohane_render::projection::session::{
        SessionProjection, VoiceRegion, VoiceRegionProjection, VoiceTrackProjection,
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
}
