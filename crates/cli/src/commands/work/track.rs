use super::*;

impl Runner<'_> {
    pub(super) fn track(
        &self,
        track: &Track,
        attempt: Option<&Attempt>,
    ) -> Result<ComputedTrack, VoicePassError> {
        let state = self.state_path(track);
        Ok(match self.command {
            TrackCommand::Analyze => {
                let mut artifacts = Vec::new();
                let mut pending_analysis = Vec::new();
                let lanes = track.lanes();
                // Each lane observes; one turn around them keeps a later track
                // from observing between this track's lanes.
                let _turn = (lanes.len() > 1 && self.settings.acquisition.is_some())
                    .then(otohane_foundation::execution::observation_turn);
                for lane in lanes {
                    let prepared = self.prepared(&lane)?;
                    let root = self.analysis_root(&lane);
                    let id = self.analyze(&lane, &prepared, &root)?;
                    let analysis = root.join(id.to_hex());
                    artifacts.push(analysis.join(otohane_io::analysis::FILE));
                    for file in [
                        pass::dialogue::FILE,
                        pass::DIALOGUE_GAP_FILE,
                        pass::LINE_COVERAGE_FILE,
                        pass::ACOUSTIC_FILE,
                    ] {
                        let path = analysis.join(file);
                        if path.is_file() {
                            artifacts.push(path);
                        }
                    }
                    let pickups = pass::dialogue::tail_pickup_path(&root, id);
                    if pickups.is_file() {
                        artifacts.push(pickups);
                    }
                    pending_analysis.push(PendingAnalysis {
                        root,
                        project: lane.project_id,
                        id,
                        intake: self.work.is_intake(),
                    });
                }
                ComputedTrack {
                    result: TrackResult::new(track, Status::Complete, vec![], artifacts, None),
                    pending_analysis,
                    pending_build: None,
                }
            }
            TrackCommand::Excerpt => {
                let outcome = self.excerpt(track, &state)?;
                ComputedTrack::from_result(TrackResult::new(
                    track,
                    outcome.status,
                    outcome.reasons,
                    outcome.artifacts,
                    None,
                ))
            }
            TrackCommand::Transcript => ComputedTrack::from_result(self.transcript(track)?),
            TrackCommand::Status => {
                ComputedTrack::from_result(self.publication_result(track, &state, false, attempt)?)
            }
            TrackCommand::Check if !self.args.check_build_reports.is_empty() => {
                ComputedTrack::from_result(self.publication_result(track, &state, true, attempt)?)
            }
            TrackCommand::Check => ComputedTrack::from_result(self.check(track)?),
            TrackCommand::Build if !track.voices.is_empty() => self.build_voices(track)?,
            TrackCommand::Build => {
                let prepared = self.prepared(track)?;
                self.build(track, &state, &prepared)?
            }
        })
    }

    pub(super) fn check(&self, track: &Track) -> Result<TrackResult, VoicePassError> {
        if track.speaker.is_none() && !track.voices.is_empty() {
            return self
                .checked_voices(track)
                .map(|checked| checked.report.clone());
        }
        let prepared = self.prepared(track)?;
        let mut report = if let Some((ledger, reference)) = self.edit_reference(track, true)? {
            let (archive, checked) =
                self.requested_edit(&prepared, track, reference.paths(&ledger))?;
            if let Some(ready) = &checked.ready {
                pass::validate_edit_plan_cached(
                    &prepared,
                    self.work,
                    &archive.root,
                    archive.id,
                    ready,
                    default_plan(&prepared)?,
                    &self.preparation,
                    &self.pass_cache,
                )?;
            }
            let status = if checked.ready.is_some() {
                Status::Complete
            } else {
                Status::Incomplete
            };
            let mut report = TrackResult::new(track, status, checked.reasons.clone(), vec![], None);
            report.questions = checked.questions.clone();
            report.performance_attributions = Some(checked.performance_attributions.clone());
            report
        } else {
            let mut report = TrackResult::new(track, Status::Complete, vec![], vec![], None);
            report.processed_sync = prepared.processed_sync.clone();
            report
        };
        if let (Some(cache), Some(labels)) = (self.audition_cache, &prepared.labels) {
            let pending = audition_se::pending_labels(labels, cache);
            if !pending.is_empty() {
                let blocking = self.args.require_se_audition;
                if blocking {
                    report.status = Status::Incomplete;
                }
                report.reasons.push(OutcomeReason::EditFinding {
                    track: track.name.clone(),
                    blocking,
                    finding: serde_json::json!({"kind": "se_audition_pending", "labels": pending}),
                });
            }
        }
        Ok(report)
    }

    fn build(
        &self,
        track: &Track,
        state: &Path,
        prepared: &PreparedTrack,
    ) -> Result<ComputedTrack, VoicePassError> {
        let (ledger, mut reference) = self
            .edit_reference(track, true)?
            .ok_or_else(|| invalid("--edit is required"))?;
        let paths = reference.paths(&ledger);
        let (state::Archive { root, id }, checked) = self.requested_edit(prepared, track, paths)?;
        let Some(ready) = &checked.ready else {
            let mut report = TrackResult::new(
                track,
                Status::Incomplete,
                checked.reasons.clone(),
                vec![],
                None,
            );
            report.questions = checked.questions.clone();
            return Ok(ComputedTrack::from_result(report));
        };
        let references = self.companion_references(track)?;
        let companions = self.prepare_companions(&references)?;
        if let Some(outcome) = unresolved_companions(&companions) {
            return Ok(ComputedTrack::from_result(TrackResult::from_voice(
                track, outcome, None,
            )));
        }
        let intake = self.load_intake(track, prepared)?;
        let transcripts = self.transcripts(track)?;
        let gain_tracks = gain_tracks(&references, &companions);
        let options = self.options(
            prepared,
            transcripts.as_ref(),
            &gain_tracks,
            intake.as_ref(),
        )?;
        let outcome = pass::finish_edit_with_drop_energy_cached(
            pass::PublicationInputs {
                track: prepared,
                root: &root,
                id,
                options,
                context: &self.preparation,
                cache: &self.pass_cache,
            },
            ready,
            checked.reasons.clone(),
            checked.drop_energy.as_ref(),
            if self.args.draft {
                pass::BuildDestination::Draft
            } else {
                pass::BuildDestination::Published {
                    staging: self.staging.as_ref().map(PublicationStaging::path),
                }
            },
        )?;
        let pending_build =
            if let Some((build, _)) = outcome.build_id.zip(outcome.artifact.as_ref()) {
                reference.store(self.work_root)?;
                let staged_artifact = self
                    .staging
                    .as_ref()
                    .map(|staging| staging.path().join(&track.project_id).join(build.to_hex()))
                    .filter(|staged| outcome.artifact.as_ref() == Some(staged));
                Some(PendingBuild {
                    state: state.to_path_buf(),
                    staged_artifact,
                    published: Published {
                        analysis_root: store_path(self.work_root, &root)?,
                        analysis_id: id.to_hex(),
                        edit_ledger: store_path(self.work_root, &ledger)?,
                        edit: Some(reference),
                        build_id: build.to_hex(),
                        companions: references
                            .into_iter()
                            .map(|mut reference| {
                                reference.root = store_path(self.work_root, &reference.root)?;
                                reference.edit_ledger =
                                    store_path(self.work_root, &reference.edit_ledger)?;
                                if let Some(edit) = &mut reference.edit {
                                    edit.store(self.work_root)?;
                                }
                                Ok(reference)
                            })
                            .collect::<io::Result<_>>()?,
                    },
                })
            } else {
                None
            };
        let mut result = TrackResult::new(
            track,
            outcome.status,
            outcome.reasons,
            outcome.artifact.into_iter().collect(),
            None,
        );
        result.draft_mix_sha256 = outcome.draft_mix_sha256;
        Ok(ComputedTrack {
            result,
            pending_analysis: vec![],
            pending_build,
        })
    }

    fn analyze(
        &self,
        track: &Track,
        prepared: &PreparedTrack,
        root: &Path,
    ) -> io::Result<ContentHash> {
        if let Some(sources) = self.observation_sources {
            let source = prepared.snapshot.audio(AudioRole::Edit);
            if source.is_none_or(|audio| sources.get(&track.audio.edit) != Some(&audio.sha256())) {
                return Err(invalid("観測順の決定後に原音の SHA が変わりました"));
            }
        }
        let external = inputs::track_file(
            self.args.asr_transcript.as_deref(),
            track,
            "transcript.json",
            true,
        )?
        .map(|path| {
            crate::commands::observation::Acquisition::External(pass::pack::asr::Response::new(
                path, self.work, track,
            ))
        });
        self.settings.input(track)?.run_analysis(
            prepared,
            self.work,
            root,
            self.settings.g2p_dictionary_sha256.as_deref(),
            external.as_ref().or(self.settings.acquisition.as_ref()),
            &track.audio.edit,
        )
    }
}
