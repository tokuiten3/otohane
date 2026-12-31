use super::{
    gain_tracks, maybe_read, pass, state, unresolved_companions, Attempt, BuildId, Command,
    ContentHash, EditReference, OutcomeReason, PendingAnalysis, Published, Runner, Track,
    TrackResult, VoicePassError, VoicePassOutcome,
};
use super::{hash_path, latest_analysis};
use crate::util::{invalid, write_json, InvalidResultExt};
use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};
pub(super) struct PendingBuild {
    pub(super) state: PathBuf,
    pub(super) staged_artifact: Option<PathBuf>,
    pub(super) published: Published,
}

pub(super) struct PublicationStaging {
    run: Option<tempfile::TempDir>,
    parent: PathBuf,
}

fn check_non_symlink_dir(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if otohane_foundation::platform::link(&metadata) {
                return Err(invalid(format!(
                    "publication staging path must not be a symlink: {}",
                    path.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(invalid(format!(
                    "publication staging path must be a directory: {}",
                    path.display()
                )));
            }
            Ok(Some(metadata))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

impl PublicationStaging {
    #[cfg(test)]
    pub(super) fn create(output: &Path) -> io::Result<Self> {
        Self::create_in(output, otohane_foundation::config::STATE_DIR)
    }

    pub(super) fn create_in(output: &Path, state_dir_name: &str) -> io::Result<Self> {
        let state_dir = output.join(state_dir_name);
        check_non_symlink_dir(&state_dir)?;
        let parent = state_dir.join("staging");
        if check_non_symlink_dir(&parent)?.is_some() {
            fs::remove_dir_all(&parent)?;
        }
        fs::create_dir_all(&parent)?;
        let run = tempfile::Builder::new()
            .prefix("run-")
            .tempdir_in(&parent)?;
        Ok(Self {
            run: Some(run),
            parent,
        })
    }

    pub(super) fn path(&self) -> &Path {
        self.run.as_ref().expect("staging is open").path()
    }
}

impl Drop for PublicationStaging {
    fn drop(&mut self) {
        if let Some(run) = self.run.take() {
            let _ = run.close();
        }
        let _ = fs::remove_dir(&self.parent);
    }
}

impl Runner<'_> {
    pub(super) fn commit_track(
        &self,
        track: &Track,
        computed: super::ComputedTrack,
    ) -> Result<TrackResult, VoicePassError> {
        let super::ComputedTrack {
            mut result,
            pending_analysis,
            pending_build,
        } = computed;
        for pending in pending_analysis {
            self.commit_analysis(pending)?;
        }
        if let Some(pending) = pending_build {
            if let Some((staged, published)) = self.commit_build(track, pending)? {
                for artifact in &mut result.artifacts {
                    if *artifact == staged {
                        artifact.clone_from(&published);
                    } else if let Ok(relative) = artifact.strip_prefix(&staged) {
                        *artifact = published.join(relative);
                    }
                }
            }
        }
        if self.args.command == Command::Build && !self.args.draft {
            write_json(
                &self.attempt_path(track),
                &Attempt {
                    status: result.status,
                    reasons: result.reasons.clone(),
                    error: result.error.clone(),
                },
            )?;
        }
        Ok(result)
    }

    fn commit_analysis(&self, pending: PendingAnalysis) -> Result<(), VoicePassError> {
        let PendingAnalysis { root, project, id } = pending;
        let mut lock_targets = vec![
            state::normalize_output_path(self.args.out.as_deref().expect("analyze output"))?,
            state::normalize_output_path(&self.work.output)?,
        ];
        lock_targets.sort();
        lock_targets.dedup();
        let state_dir_name = self.work.state_dir_name();
        let _locks = lock_targets
            .into_iter()
            .map(|target| state::lock_work_run_in(&target, state_dir_name))
            .collect::<io::Result<Vec<_>>>()?;
        state::register(&self.state_root(), self.work_root, &project, &root, id)?;
        write_json(&root.join("latest.json"), &id.to_hex())?;
        Ok(())
    }

    pub(super) fn validate_build_report_routes(
        &self,
        selected: &[&Track],
    ) -> io::Result<BTreeMap<String, BuildId>> {
        let mut routed = BTreeMap::new();
        if self.args.check_build_reports.is_empty() {
            return Ok(routed);
        }
        let output = fs::canonicalize(&self.work.output)?;
        for path in &self.args.check_build_reports {
            let (report, build) = report_path(path)?;
            let mut matches = selected.iter().filter(|track| {
                report
                    == output
                        .join(&track.project_id)
                        .join(build.to_hex())
                        .join("build-report.json")
            });
            let track = matches
                .next()
                .filter(|_| matches.next().is_none())
                .ok_or_else(|| {
                    invalid("--build-report が対象トラックの公開済みbuildと一致しません")
                })?;
            if routed.insert(track.name.clone(), build).is_some() {
                return Err(invalid(
                    "同じトラックに複数の --build-report が指定されています",
                ));
            }
        }
        Ok(routed)
    }

    pub(super) fn published_se_levels(
        &self,
        track: &Track,
        result: &TrackResult,
    ) -> Result<Vec<pass::PublishedSeLevel>, VoicePassError> {
        let directory = if let Some(path) = result.artifacts.first() {
            Some(path.clone())
        } else if self.args.command == Command::Check && result.error.is_none() {
            self.published(track, &self.state_path(track), false)
                .ok()
                .and_then(|outcome| outcome.artifact)
        } else {
            None
        };
        let Some(directory) = directory else {
            return Ok(vec![]);
        };
        let script = super::Script::load_with_cast(&track.script, self.work.cast())?;
        pass::published_se_levels(&directory, &track.name, &script)
            .map_err(VoicePassError::InvalidReport)
    }

    pub(super) fn state_path(&self, track: &Track) -> PathBuf {
        self.state_root().join(format!("{}.json", track.project_id))
    }

    pub(super) fn publication_result(
        &self,
        track: &Track,
        state: &Path,
        check_report: bool,
        attempt: Option<&Attempt>,
    ) -> Result<TrackResult, VoicePassError> {
        let outcome = self.published(track, state, check_report)?;
        let ambiguous = outcome
            .reasons
            .contains(&OutcomeReason::AmbiguousPublishedBuild);
        let mut report = TrackResult::from_voice(track, outcome, attempt.cloned());
        if ambiguous {
            report.error = Some(
                "公開済み build が複数あります。対象を check --build-report で指定するか、build を再実行してください。"
                    .into(),
            );
        }
        Ok(report)
    }

    fn commit_build(
        &self,
        track: &Track,
        pending: PendingBuild,
    ) -> Result<Option<(PathBuf, PathBuf)>, VoicePassError> {
        let build = BuildId::parse_hex(&pending.published.build_id)?;
        let build_reference_dir = self.build_references(track);
        let build_reference_path = self.build_reference(track, build);
        let staged_gain_reference = self.staging.as_ref().map(|staging| {
            staging
                .path()
                .join(format!("gain-reference-{}.json", track.project_id))
        });
        let gain_reference_path = self.work.gain_reference_path();
        let targets = CommitTargets {
            output: &self.work.output,
            state_dir_name: self.work.state_dir_name(),
            gain_reference_path: &gain_reference_path,
            target_lufs: self.work.resolved_settings.editing.voice.target_lufs,
            staged_gain_reference,
            project_id: &track.project_id,
            build_reference_dir: &build_reference_dir,
            build_reference_path: &build_reference_path,
        };
        commit_build_with_writer(targets, pending, write_json)
    }

    pub(super) fn published(
        &self,
        track: &Track,
        state: &Path,
        check_report: bool,
    ) -> Result<VoicePassOutcome, VoicePassError> {
        let requested = &self.requested_builds;
        if let Some(build) = requested.get(&track.name) {
            let build = *build;
            let published = self
                .published_reference(track, state, build)?
                .ok_or_else(|| invalid("指定した公開済みbuildの解析参照がありません"))?;
            if BuildId::parse_hex(&published.build_id)? != build {
                return Err(invalid("指定した公開済みbuildと解析参照のIDが一致しません").into());
            }
            return self.verify_publication(track, published, check_report);
        }
        if let Some(published) = maybe_read(state)? {
            return self.verify_publication(track, published, false);
        }

        let mut matches = Vec::new();
        let mut fallback = VoicePassOutcome::incomplete([OutcomeReason::MissingReport]);
        for published in state::build_references(&self.build_references(track))? {
            match self.verify_publication(track, published, false) {
                Ok(verified) if verified.artifact.is_some() => matches.push(verified),
                Ok(outcome)
                    if outcome.reasons.iter().any(|reason| {
                        matches!(reason, OutcomeReason::EditFinding { blocking: true, .. })
                    }) =>
                {
                    fallback = outcome
                }
                Ok(outcome) if outcome.reasons.contains(&OutcomeReason::StaleInputs) => {
                    if fallback.reasons == [OutcomeReason::MissingReport] {
                        fallback = outcome;
                    }
                }
                Ok(_) => {}
                Err(error @ VoicePassError::InvalidReport(_)) => return Err(error),
                Err(VoicePassError::Io(error)) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) if fallback.reasons == [OutcomeReason::MissingReport] => {
                    fallback = VoicePassOutcome::incomplete([error.outcome_reason()]);
                }
                Err(_) => {}
            }
        }
        match matches.len() {
            0 => Ok(fallback),
            1 => Ok(matches.pop().expect("one verified build")),
            _ => Ok(VoicePassOutcome::incomplete([
                OutcomeReason::AmbiguousPublishedBuild,
            ])),
        }
    }

    pub(super) fn published_reference(
        &self,
        track: &Track,
        state: &Path,
        build: BuildId,
    ) -> io::Result<Option<Published>> {
        match maybe_read(&self.build_reference(track, build))? {
            Some(published) => Ok(Some(published)),
            None => {
                Ok(maybe_read::<Published>(state)?
                    .filter(|latest| latest.build_id == build.to_hex()))
            }
        }
    }

    pub(super) fn verify_publication(
        &self,
        track: &Track,
        mut published: Published,
        check_report: bool,
    ) -> Result<VoicePassOutcome, VoicePassError> {
        if !track.voices.is_empty() {
            let build = BuildId::parse_hex(&published.build_id)?;
            let root = self
                .work
                .output
                .join(&track.project_id)
                .join(build.to_hex());
            let cast = self.work.cast();
            let verified = pass::speaker_qa::verify(&root, track, cast)?;
            let config = &verified.config;
            published.locate(self.work_root)?;
            let edit = self
                .edit_path(track, true, &self.args.edit, "edit.json")?
                .unwrap_or_else(|| self.work_root.join(&published.edit_ledger));
            let active = super::Script::load_with_cast(&track.script, cast)?;
            if config["script_sha256"] != active.sha256 {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
            if pass::speaker_qa::decision_hash(&edit, &active)?.to_hex()
                != config["decisions_sha256"]
            {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
            for lane in track.lanes() {
                let speaker = lane
                    .speaker
                    .as_ref()
                    .ok_or_else(|| invalid("missing voice lane speaker"))?;
                let prepared = self.prepared(&lane)?;
                let bound = verified
                    .timeline
                    .lanes
                    .get(speaker)
                    .ok_or_else(|| invalid("missing speaker in published timeline"))?;
                let reference = published
                    .companions
                    .iter()
                    .find(|r| &r.track == speaker && r.id == bound.analysis_id)
                    .ok_or_else(|| invalid("missing published speaker reference"))?;
                let paths = reference
                    .edit
                    .as_ref()
                    .ok_or_else(|| invalid("missing speaker map reference"))?;
                let map = self
                    .edit_path(&lane, true, &self.args.map, "map.json")?
                    .or_else(|| paths.catalog.clone())
                    .ok_or_else(|| invalid("missing speaker map"))?;
                let heard = self.voice_drop_heard(&lane, true, paths.drop_heard.clone())?;
                let heard = heard
                    .as_deref()
                    .map(pass::facts::verified_bytes)
                    .transpose()?
                    .map(|b| pass::digest(&b))
                    .transpose()?
                    .map(ContentHash::to_hex);
                let recorded = self.transcripts(&lane)?;
                let transcript = match self.script_match(recorded.as_ref())? {
                    Some(source) => Some(source.input_sha256()?),
                    None => match verified.sealed_final_asr_provider(speaker) {
                        Some(provider) => Some(
                            pass::digest(&serde_json::to_vec(&provider).or_invalid()?)?.to_hex(),
                        ),
                        None => None,
                    },
                };
                let inputs = &config["inputs"][speaker];
                if inputs["map"] != hash_path(&map)?.to_hex()
                    || inputs["heard"] != serde_json::json!(heard)
                    || inputs["script_match"] != serde_json::json!(transcript)
                {
                    return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
                }
                if prepared.snapshot.identity().to_hex() != bound.snapshot_sha256
                    || config["settings"][speaker] != prepared.build_settings_sha256.to_hex()
                {
                    return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
                }
                let id = ContentHash::parse_hex(&bound.analysis_id).or_invalid()?;
                if !self.voice_analysis_matches(
                    &lane,
                    &reference.root,
                    id,
                    prepared.snapshot.identity(),
                    check_report,
                )? {
                    return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
                }
            }
            if !recorded_local_voice_diff_lu_matches(
                config,
                self.work.resolved_settings.qc.local_voice_diff_lu,
            ) {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
            let current_gain_ref = self.work.load_gain_reference()?;
            let expected_gain_ref = match self.work.resolved_settings.editing.voice.target_lufs {
                Some(target_lufs) => match current_gain_ref {
                    Some(frozen) if (frozen.output_lufs - target_lufs).abs() <= 1e-6 => {
                        Some(frozen)
                    }
                    _ => return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs])),
                },
                None => {
                    if current_gain_ref.is_some() {
                        return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
                    }
                    None
                }
            };
            let recorded_gain_ref: Option<otohane_plan::edit::GainReference> =
                match config.get("gain_reference") {
                    Some(value) if !value.is_null() => {
                        Some(serde_json::from_value(value.clone()).or_invalid()?)
                    }
                    _ => None,
                };
            if recorded_gain_ref != expected_gain_ref {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
            if let Some(inputs) = config.get("work_gain") {
                let gain: BTreeMap<String, pass::speaker_qa::GainTrackIdentity> =
                    serde_json::from_value(inputs.clone()).or_invalid()?;
                if !self.voice_gain_matches(
                    track,
                    &gain,
                    &verified.work_gain_locators,
                    check_report,
                )? {
                    return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
                }
            } else if self
                .work
                .tracks
                .iter()
                .filter(|track| !track.voices.is_empty())
                .count()
                > 1
            {
                return Ok(VoicePassOutcome::incomplete([
                    OutcomeReason::RequiredUnmeasured("multi_speaker_work_gain_inputs".into()),
                ]));
            }
            let edit_bytes = pass::read(&edit)?;
            let ledgers = otohane_io::edit_v4::decode(&edit_bytes, &active.voice_slots()?)?;
            let track_decisions = self.work.load_track_decisions(&track.name)?;
            let update_acceptance = check_report && self.args.command == Command::Check;
            return verified.verify_and_update_acceptance(
                &root,
                &ledgers,
                track_decisions.as_ref(),
                update_acceptance,
            );
        }
        if published.edit.is_none() {
            return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
        }
        let build = BuildId::parse_hex(&published.build_id)?;
        published.locate(self.work_root)?;
        self.override_publication_paths(
            track,
            true,
            &mut published.analysis_root,
            &mut published.edit_ledger,
            &mut published.edit,
        )?;
        for reference in &mut published.companions {
            let companion = self.companion_track(reference)?;
            self.override_publication_paths(
                companion,
                false,
                &mut reference.root,
                &mut reference.edit_ledger,
                &mut reference.edit,
            )?;
        }
        let id = ContentHash::parse_hex(&published.analysis_id).or_invalid()?;
        let root = &published.analysis_root;
        if !check_report {
            let current = |root: &Path, id: &str| -> io::Result<bool> {
                Ok(maybe_read::<String>(&root.join("latest.json"))?.as_deref() == Some(id))
            };
            let mut matches = current(root, &published.analysis_id)?;
            for companion in &published.companions {
                matches &= current(&companion.root, &companion.id)?;
            }
            if !matches {
                return Ok(VoicePassOutcome::incomplete([OutcomeReason::StaleInputs]));
            }
        }
        let prepared = self.prepared(track)?;
        let companions = self.prepare_companions(&published.companions)?;
        if let Some(outcome) = unresolved_companions(&companions) {
            return Ok(outcome);
        }
        let transcripts = self.transcripts(track)?;
        let gain_tracks = gain_tracks(&published.companions, &companions);
        let mut options = self.options(&prepared, transcripts.as_ref(), &gain_tracks)?;
        if !self.args.final_asr
            && transcripts.is_none()
            && sealed_report_uses_final_asr(
                &self
                    .work
                    .output
                    .join(&track.project_id)
                    .join(build.to_hex())
                    .join("build-report.json"),
            )
        {
            if let Ok(live) = self.live_script_match(true) {
                options.script_match = live;
            }
        }
        let reference = published.edit.as_ref().expect("checked published edit");
        let paths = reference.paths(&published.edit_ledger);
        let checked = self.checked_edit(&prepared, track, root, id, paths)?;
        let update_acceptance = check_report && self.args.command == Command::Check;
        pass::check_published_edit_cached(
            pass::PublicationInputs {
                track: &prepared,
                root,
                id,
                options,
                context: &self.preparation,
                cache: &self.pass_cache,
            },
            checked,
            build,
            update_acceptance,
        )
    }

    fn voice_analysis_matches(
        &self,
        lane: &Track,
        saved_root: &Path,
        id: ContentHash,
        snapshot: ContentHash,
        historical: bool,
    ) -> Result<bool, VoicePassError> {
        let root = self.args.analysis.as_ref().map_or_else(
            || self.work_root.join(saved_root),
            |_| self.analysis_root(lane),
        );
        if !historical && latest_analysis(&root)? != id {
            return Ok(false);
        }
        let analysis = pass::SealedRevision::read(&root.join(id.to_hex()), Some(id))?;
        Ok(analysis.snapshot == snapshot)
    }

    fn voice_gain_matches(
        &self,
        selected: &Track,
        inputs: &BTreeMap<String, pass::speaker_qa::GainTrackIdentity>,
        locators: &BTreeMap<String, pass::speaker_qa::GainTrack>,
        historical: bool,
    ) -> Result<bool, VoicePassError> {
        let tracks: Vec<_> = if self
            .work
            .resolved_settings
            .editing
            .voice
            .target_lufs
            .is_some()
        {
            vec![selected]
        } else {
            self.work
                .tracks
                .iter()
                .filter(|track| !track.voices.is_empty())
                .collect()
        };
        if tracks.len() != inputs.len() {
            return Ok(false);
        }
        let cast = self.work.cast();
        for track in tracks {
            let Some(input) = inputs.get(&track.project_id) else {
                return Ok(false);
            };
            let track_locator = locators.get(&track.project_id);
            let is_selected = track.project_id == selected.project_id;
            let ledger = match self.edit_path(track, is_selected, &self.args.edit, "edit.json")? {
                Some(path) => path,
                None => match track_locator {
                    Some(locator) => self.work_root.join(&locator.ledger),
                    None => return Ok(false),
                },
            };
            let script = super::Script::load_with_cast(&track.script, cast)?;
            if pass::speaker_qa::decision_hash(&ledger, &script)? != input.decisions
                || input.lanes.keys().ne(track.voices.keys())
            {
                return Ok(false);
            }
            for lane in track.lanes() {
                let speaker = lane
                    .speaker
                    .as_ref()
                    .ok_or_else(|| invalid("missing voice lane speaker"))?;
                let saved = &input.lanes[speaker];
                let lane_locator = track_locator.and_then(|locator| locator.lanes.get(speaker));
                let audio = &track.voices[speaker];
                let prepared = self.prepared(&lane)?;
                let map = match self.edit_path(&lane, is_selected, &self.args.map, "map.json")? {
                    Some(path) => path,
                    None => match lane_locator {
                        Some(locator) => self.work_root.join(&locator.map),
                        None => return Ok(false),
                    },
                };
                let heard = self.voice_drop_heard(
                    &lane,
                    is_selected,
                    lane_locator
                        .and_then(|locator| locator.heard.as_ref())
                        .map(|p| self.work_root.join(p)),
                )?;
                let heard = heard
                    .as_deref()
                    .map(pass::facts::verified_bytes)
                    .transpose()?
                    .as_deref()
                    .map(pass::digest)
                    .transpose()?
                    .map(ContentHash::to_hex);
                let archive_root = lane_locator
                    .map(|locator| locator.archive_root.as_path())
                    .unwrap_or_else(|| Path::new(""));
                if saved.settings != prepared.build_settings_sha256
                    || saved.snapshot != prepared.snapshot.identity()
                    || saved.map_sha256 != hash_path(&map)?
                    || saved.heard_sha256 != heard
                    || saved.session != audio.recording_session
                    || saved.reference_lufs != audio.reference_lufs
                    || !self.voice_analysis_matches(
                        &lane,
                        archive_root,
                        saved.analysis_id,
                        saved.snapshot,
                        historical,
                    )?
                {
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    fn override_publication_paths(
        &self,
        track: &Track,
        selected: bool,
        root: &mut PathBuf,
        ledger: &mut PathBuf,
        edit: &mut Option<EditReference>,
    ) -> io::Result<()> {
        if let Some(base) = &self.args.analysis {
            *root = base.join(&track.project_id);
        }
        if let Some(edit) = edit {
            let supplied = |path, filename| {
                Ok::<_, io::Error>(
                    self.edit_path(track, selected, path, filename)?
                        .filter(|path| selected || path.is_file()),
                )
            };
            if let Some(path) = supplied(&self.args.edit, "edit.json")? {
                *ledger = path;
                edit.drop_heard = supplied(&self.args.drop_heard, "drop-facts.json")?;
            }
            if let Some(path) = supplied(&self.args.map, "map.json")? {
                edit.catalog = Some(path);
            }
        }
        Ok(())
    }

    fn build_references(&self, track: &Track) -> PathBuf {
        self.state_root().join("builds").join(&track.project_id)
    }

    fn build_reference(&self, track: &Track, build: BuildId) -> PathBuf {
        self.build_references(track)
            .join(format!("{}.json", build.to_hex()))
    }

    pub(super) fn report_build(&self, track: &Track, report: &Path) -> io::Result<BuildId> {
        let (report, build) = report_path(report)?;
        let expected = self
            .work
            .output
            .join(&track.project_id)
            .join(build.to_hex());
        if report != fs::canonicalize(expected)?.join("build-report.json") {
            return Err(invalid(
                "--build-report が対象トラックの公開済みbuildと一致しません",
            ));
        }
        Ok(build)
    }
}

struct CommitTargets<'a> {
    output: &'a Path,
    state_dir_name: &'a str,
    gain_reference_path: &'a Path,
    target_lufs: Option<f64>,
    staged_gain_reference: Option<PathBuf>,
    project_id: &'a str,
    build_reference_dir: &'a Path,
    build_reference_path: &'a Path,
}

fn lock_publication(
    output: &Path,
    state_dir: &str,
) -> io::Result<otohane_persistence::AcquiredLock> {
    let normalized = state::normalize_output_path(output)?;
    let state_root = normalized.join(state_dir);
    check_non_symlink_dir(&state_root)?;
    otohane_persistence::durable_mkdirs(&state_root, 0o755).map_err(io::Error::from)?;
    otohane_persistence::lock_exclusive(state_root.join("publication.lock"))
        .map_err(|error| io::Error::other(format!("publication lock failed: {error}")))
}

fn gain_stop(source: io::Error) -> VoicePassError {
    VoicePassError::Workflow(crate::workflow::WorkflowError::BuildStopped(
        otohane_render::voice_build::VoiceBuildError::Stopped {
            stage: otohane_render::voice_build::BuildStage::Gain,
            source,
        },
    ))
}

fn staged_recorded_gain_reference(
    staged_dir: &Path,
) -> io::Result<Option<otohane_plan::edit::GainReference>> {
    let analysis_config = staged_dir.join("analysis-config.json");
    if analysis_config.is_file() {
        let value: serde_json::Value = serde_json::from_slice(&pass::read(&analysis_config)?)
            .map_err(|error| invalid(format!("invalid staged analysis-config.json: {error}")))?;
        return match value.get("gain_reference") {
            Some(entry) if !entry.is_null() => {
                Ok(Some(serde_json::from_value(entry.clone()).or_invalid()?))
            }
            _ => Ok(None),
        };
    }
    let build_report = staged_dir.join("build-report.json");
    if build_report.is_file() {
        let value: serde_json::Value = serde_json::from_slice(&pass::read(&build_report)?)
            .map_err(|error| invalid(format!("invalid staged build-report.json: {error}")))?;
        return match value
            .get("gain")
            .and_then(|gain| gain.get("gain_reference"))
        {
            Some(entry) if !entry.is_null() => {
                Ok(Some(serde_json::from_value(entry.clone()).or_invalid()?))
            }
            _ => Ok(None),
        };
    }
    Ok(None)
}

fn commit_build_with_writer<F>(
    targets: CommitTargets<'_>,
    pending: PendingBuild,
    mut write_meta: F,
) -> Result<Option<(PathBuf, PathBuf)>, VoicePassError>
where
    F: FnMut(&Path, &Published) -> io::Result<()>,
{
    let _publication_lock = lock_publication(targets.output, targets.state_dir_name)?;
    let PendingBuild {
        state,
        staged_artifact,
        published,
    } = pending;
    let build = BuildId::parse_hex(&published.build_id)?;
    if let Some(previous) = maybe_read::<Published>(&state)? {
        let previous_id = BuildId::parse_hex(&previous.build_id)?;
        let reference = targets
            .build_reference_dir
            .join(format!("{}.json", previous_id.to_hex()));
        if previous_id != build && !reference.exists() {
            write_meta(&reference, &previous).map_err(VoicePassError::Publication)?;
        }
    }
    let staged_ref = match &targets.staged_gain_reference {
        Some(path) => otohane_io::work::load_gain_reference(path)?,
        None => None,
    };
    let mut created_gain_ref = false;
    if let Some(reference) = staged_ref {
        if let Some(target_lufs) = targets.target_lufs {
            if (reference.output_lufs - target_lufs).abs() > 1e-6 {
                return Err(gain_stop(invalid(format!(
                    "editing.voice.target_lufs ({target_lufs}) differs from staged gain-reference.json ({})",
                    reference.output_lufs
                ))));
            }
        }
        let existed_before = targets.gain_reference_path.exists();
        pass::speaker_qa::persist_gain_reference(targets.gain_reference_path, &reference)?;
        created_gain_ref = !existed_before;
    } else {
        let current = otohane_io::work::load_gain_reference(targets.gain_reference_path)?;
        match targets.target_lufs {
            Some(target_lufs) => {
                let Some(frozen) = current else {
                    return Err(gain_stop(invalid(
                        "frozen gain-reference.json disappeared before commit",
                    )));
                };
                if (frozen.output_lufs - target_lufs).abs() > 1e-6 {
                    return Err(gain_stop(invalid(format!(
                        "editing.voice.target_lufs ({target_lufs}) differs from frozen gain-reference.json ({})",
                        frozen.output_lufs
                    ))));
                }
                if let Some(staged) = &staged_artifact {
                    if let Some(recorded) = staged_recorded_gain_reference(staged)? {
                        if recorded != frozen {
                            return Err(gain_stop(invalid(
                                "frozen gain-reference.json drifted before commit",
                            )));
                        }
                    }
                }
            }
            None => {
                if current.is_some() {
                    return Err(gain_stop(invalid(
                        "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
                    )));
                }
            }
        }
    }
    let published_artifact = if let Some(staged) = staged_artifact {
        let final_path = targets.output.join(targets.project_id).join(build.to_hex());
        let parent = final_path
            .parent()
            .ok_or_else(|| invalid("published build path has no parent directory"))?;
        if let Err(error) = otohane_persistence::durable_mkdirs(parent, 0o755)
            .map_err(io::Error::from)
            .and_then(|_| {
                otohane_persistence::move_path(&staged, &final_path).map_err(|error| {
                    let io_error = io::Error::from(error);
                    if io_error.kind() == io::ErrorKind::AlreadyExists {
                        invalid("published build appeared before ordered commitment")
                    } else {
                        io_error
                    }
                })
            })
        {
            if created_gain_ref {
                let _ = fs::remove_file(targets.gain_reference_path);
            }
            return Err(error.into());
        }
        Some((staged, final_path))
    } else {
        None
    };
    let build_ref_existed = targets.build_reference_path.exists();
    let rollback = |remove_build_ref: bool| {
        if remove_build_ref && !build_ref_existed {
            let _ = fs::remove_file(targets.build_reference_path);
        }
        if let Some((staged, final_path)) = &published_artifact {
            let _ = otohane_persistence::move_path(final_path, staged);
        }
        if created_gain_ref {
            let _ = fs::remove_file(targets.gain_reference_path);
        }
    };
    if let Err(error) = write_meta(targets.build_reference_path, &published) {
        rollback(false);
        return Err(VoicePassError::Publication(error));
    }
    if let Err(error) = write_meta(&state, &published) {
        rollback(true);
        return Err(VoicePassError::Publication(error));
    }
    if let Some(staged_ref_path) = &targets.staged_gain_reference {
        let _ = fs::remove_file(staged_ref_path);
    }
    Ok(published_artifact)
}

fn recorded_local_voice_diff_lu_matches(config: &serde_json::Value, current: f64) -> bool {
    let expected = if current == 0.0 { 0.0 } else { current };
    config
        .get("local_voice_diff_lu")
        .and_then(serde_json::Value::as_f64)
        .map(|value| if value == 0.0 { 0.0 } else { value }.to_bits())
        == Some(expected.to_bits())
}

fn sealed_report_uses_final_asr(report_path: &Path) -> bool {
    let Ok(bytes) = pass::read(report_path) else {
        return false;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return false;
    };
    value["checks"]["voice.cutcheck.script-match"]["conditions"]["contract"].as_str()
        == Some("final-asr.v1")
}

fn report_path(report: &Path) -> io::Result<(PathBuf, BuildId)> {
    let report = fs::canonicalize(report)?;
    let build = report
        .parent()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .ok_or_else(|| invalid("--build-report の親フォルダにbuild IDがありません"))
        .and_then(BuildId::parse_hex)?;
    Ok((report, build))
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_foundation::config::STATE_DIR;

    #[test]
    fn publication_staging_replaces_stale_runs_and_is_removed_on_panic() {
        let temp = tempfile::tempdir().unwrap();
        let stale = temp
            .path()
            .join(STATE_DIR)
            .join("staging/run-crashed/project");
        fs::create_dir_all(&stale).unwrap();
        let result = std::panic::catch_unwind(|| {
            let staging = PublicationStaging::create(temp.path()).unwrap();
            assert!(!stale.exists());
            fs::create_dir_all(staging.path().join("project/build")).unwrap();
            panic!("expected worker panic");
        });
        assert!(result.is_err());
        assert!(!temp.path().join(STATE_DIR).join("staging").exists());
        assert!(temp.path().join(STATE_DIR).is_dir());
    }

    #[cfg(unix)]
    #[test]
    #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
    fn publication_staging_rejects_symlinked_state_directories() {
        let temp = tempfile::tempdir().unwrap();
        let victim = temp.path().join("victim");
        let sentinel = victim.join("keep.txt");
        fs::create_dir_all(&victim).unwrap();
        fs::write(&sentinel, b"untouched").unwrap();

        let symlink_state = temp.path().join("state-link");
        fs::create_dir_all(&symlink_state).unwrap();
        std::os::unix::fs::symlink(&victim, symlink_state.join(STATE_DIR)).unwrap();
        assert!(PublicationStaging::create(&symlink_state).is_err());
        assert!(sentinel.is_file());

        let symlink_staging = temp.path().join("staging-link");
        fs::create_dir_all(symlink_staging.join(STATE_DIR)).unwrap();
        std::os::unix::fs::symlink(&victim, symlink_staging.join(STATE_DIR).join("staging"))
            .unwrap();
        assert!(PublicationStaging::create(&symlink_staging).is_err());
        assert!(sentinel.is_file());
    }

    fn sample_pending(
        state: PathBuf,
        staged_artifact: Option<PathBuf>,
        build_hex: &str,
    ) -> PendingBuild {
        PendingBuild {
            state,
            staged_artifact,
            published: Published {
                analysis_root: PathBuf::from("analysis"),
                analysis_id: "1".repeat(64),
                edit_ledger: PathBuf::from("edit.json"),
                edit: None,
                build_id: build_hex.into(),
                companions: vec![],
            },
        }
    }

    #[test]
    fn commit_build_rejects_gain_reference_conflict_before_moving_artifact() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("build");
        let state_root = output.join(STATE_DIR);
        let gain_ref_path = state_root.join("gain-reference.json");
        let first = otohane_plan::edit::GainReference::new(-26.0, -23.0, -1.0).unwrap();
        let drifted = otohane_plan::edit::GainReference::new(-24.5, -23.0, -1.0).unwrap();
        otohane_io::work::save_gain_reference(&gain_ref_path, &first).unwrap();

        let staging = PublicationStaging::create(&output).unwrap();
        let build_hex = "a".repeat(64);
        let staged_dir = staging.path().join("Tr2").join(&build_hex);
        fs::create_dir_all(&staged_dir).unwrap();
        fs::write(staged_dir.join("marker.txt"), b"staged-artifact").unwrap();
        let staged_ref = staging.path().join("gain-reference-Tr2.json");
        otohane_io::work::save_gain_reference(&staged_ref, &drifted).unwrap();

        let state_path = state_root.join("Tr2.json");
        let build_ref_dir = state_root.join("builds/Tr2");
        let build_ref_path = build_ref_dir.join(format!("{build_hex}.json"));
        let targets = CommitTargets {
            output: &output,
            state_dir_name: STATE_DIR,
            gain_reference_path: &gain_ref_path,
            target_lufs: Some(-23.0),
            staged_gain_reference: Some(staged_ref),
            project_id: "Tr2",
            build_reference_dir: &build_ref_dir,
            build_reference_path: &build_ref_path,
        };
        let err = commit_build_with_writer(
            targets,
            sample_pending(state_path.clone(), Some(staged_dir.clone()), &build_hex),
            write_json,
        )
        .unwrap_err();
        assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
        assert!(!output.join("Tr2").join(&build_hex).exists());
        assert!(staged_dir.join("marker.txt").is_file());
        assert!(!build_ref_path.exists());
        assert!(!state_path.exists());
        assert_eq!(
            otohane_io::work::load_gain_reference(&gain_ref_path).unwrap(),
            Some(first)
        );
    }

    #[test]
    fn commit_build_rejects_missing_or_drifted_existing_gain_reference_before_move() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("build");
        let state_root = output.join(STATE_DIR);
        let gain_ref_path = state_root.join("gain-reference.json");

        let staging = PublicationStaging::create(&output).unwrap();
        let build_hex = "b".repeat(64);
        let staged_dir = staging.path().join("Tr2").join(&build_hex);
        fs::create_dir_all(&staged_dir).unwrap();
        let expected_ref = otohane_plan::edit::GainReference::new(-26.0, -23.0, -1.0).unwrap();
        fs::write(
            staged_dir.join("build-report.json"),
            serde_json::to_vec(&serde_json::json!({
                "gain": { "gain_reference": expected_ref }
            }))
            .unwrap(),
        )
        .unwrap();

        let state_path = state_root.join("Tr2.json");
        let build_ref_dir = state_root.join("builds/Tr2");
        let build_ref_path = build_ref_dir.join(format!("{build_hex}.json"));
        let targets = CommitTargets {
            output: &output,
            state_dir_name: STATE_DIR,
            gain_reference_path: &gain_ref_path,
            target_lufs: Some(-23.0),
            staged_gain_reference: None,
            project_id: "Tr2",
            build_reference_dir: &build_ref_dir,
            build_reference_path: &build_ref_path,
        };
        let err = commit_build_with_writer(
            targets,
            sample_pending(state_path.clone(), Some(staged_dir.clone()), &build_hex),
            write_json,
        )
        .unwrap_err();
        assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
        assert!(!output.join("Tr2").join(&build_hex).exists());
        assert!(staged_dir.is_dir());

        let drifted = otohane_plan::edit::GainReference::new(-25.0, -23.0, -1.0).unwrap();
        otohane_io::work::save_gain_reference(&gain_ref_path, &drifted).unwrap();
        let targets = CommitTargets {
            output: &output,
            state_dir_name: STATE_DIR,
            gain_reference_path: &gain_ref_path,
            target_lufs: Some(-23.0),
            staged_gain_reference: None,
            project_id: "Tr2",
            build_reference_dir: &build_ref_dir,
            build_reference_path: &build_ref_path,
        };
        let err = commit_build_with_writer(
            targets,
            sample_pending(state_path, Some(staged_dir.clone()), &build_hex),
            write_json,
        )
        .unwrap_err();
        assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
        assert!(!output.join("Tr2").join(&build_hex).exists());
        assert!(staged_dir.is_dir());
    }

    #[test]
    fn commit_build_names_each_gain_reference_conflict() {
        let reference =
            |output| otohane_plan::edit::GainReference::new(-26.0, output, -1.0).unwrap();
        for (target_lufs, frozen, staged, message) in [
            (
                Some(-23.0),
                Some(reference(-20.0)),
                None,
                "editing.voice.target_lufs (-23) differs from frozen gain-reference.json (-20)",
            ),
            (
                None,
                Some(reference(-23.0)),
                None,
                "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
            ),
            (
                Some(-23.0),
                None,
                None,
                "frozen gain-reference.json disappeared before commit",
            ),
            (
                Some(-23.0),
                None,
                Some(reference(-20.0)),
                "editing.voice.target_lufs (-23) differs from staged gain-reference.json (-20)",
            ),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let output = temp.path().join("build");
            let state_root = output.join(STATE_DIR);
            let gain_ref_path = state_root.join("gain-reference.json");
            if let Some(frozen) = &frozen {
                otohane_io::work::save_gain_reference(&gain_ref_path, frozen).unwrap();
            }
            let staged_ref = temp.path().join("gain-reference-Tr1.json");
            if let Some(staged) = &staged {
                otohane_io::work::save_gain_reference(&staged_ref, staged).unwrap();
            }
            let build_hex = "e".repeat(64);
            let build_ref_dir = state_root.join("builds/Tr1");
            let state_path = state_root.join("Tr1.json");
            let err = commit_build_with_writer(
                CommitTargets {
                    output: &output,
                    state_dir_name: STATE_DIR,
                    gain_reference_path: &gain_ref_path,
                    target_lufs,
                    staged_gain_reference: Some(staged_ref),
                    project_id: "Tr1",
                    build_reference_dir: &build_ref_dir,
                    build_reference_path: &build_ref_dir.join(format!("{build_hex}.json")),
                },
                sample_pending(state_path.clone(), None, &build_hex),
                write_json,
            )
            .unwrap_err();
            assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
            assert_eq!(
                err.to_string(),
                format!("BuildStopped(Stopped {{ stage: Gain, source: Custom {{ kind: InvalidData, error: {message:?} }} }})")
            );
            assert!(!state_path.exists());
            assert_eq!(
                otohane_io::work::load_gain_reference(&gain_ref_path).unwrap(),
                frozen
            );
        }
    }

    #[test]
    fn commit_build_rolls_back_moved_artifact_and_new_gain_reference_on_metadata_failure() {
        for fail_on_state in [false, true] {
            let temp = tempfile::tempdir().unwrap();
            let output = temp.path().join("build");
            let state_root = output.join(STATE_DIR);
            let gain_ref_path = state_root.join("gain-reference.json");
            let first = otohane_plan::edit::GainReference::new(-26.0, -23.0, -1.0).unwrap();

            let staging = PublicationStaging::create(&output).unwrap();
            let build_hex = "c".repeat(64);
            let staged_dir = staging.path().join("Tr1").join(&build_hex);
            fs::create_dir_all(&staged_dir).unwrap();
            fs::write(staged_dir.join("marker.txt"), b"payload").unwrap();
            let staged_ref = staging.path().join("gain-reference-Tr1.json");
            otohane_io::work::save_gain_reference(&staged_ref, &first).unwrap();

            let state_path = state_root.join("Tr1.json");
            let build_ref_dir = state_root.join("builds/Tr1");
            let build_ref_path = build_ref_dir.join(format!("{build_hex}.json"));
            let targets = CommitTargets {
                output: &output,
                state_dir_name: STATE_DIR,
                gain_reference_path: &gain_ref_path,
                target_lufs: Some(-23.0),
                staged_gain_reference: Some(staged_ref),
                project_id: "Tr1",
                build_reference_dir: &build_ref_dir,
                build_reference_path: &build_ref_path,
            };
            let fail_target = if fail_on_state {
                state_path.clone()
            } else {
                build_ref_path.clone()
            };
            let err = commit_build_with_writer(
                targets,
                sample_pending(state_path.clone(), Some(staged_dir.clone()), &build_hex),
                |path, value| {
                    if path == fail_target {
                        Err(io::Error::other("injected metadata write failure"))
                    } else {
                        write_json(path, value)
                    }
                },
            )
            .unwrap_err();
            assert_eq!(
                err.outcome_reason(),
                OutcomeReason::Stop("publication".into())
            );
            assert!(!output.join("Tr1").join(&build_hex).exists());
            assert!(staged_dir.join("marker.txt").is_file());
            assert!(!build_ref_path.exists());
            assert!(!state_path.exists());
            assert!(!gain_ref_path.exists());
        }
    }

    #[test]
    fn commit_build_preserves_preexisting_gain_reference_on_metadata_rollback() {
        let temp = tempfile::tempdir().unwrap();
        let output = temp.path().join("build");
        let state_root = output.join(STATE_DIR);
        let gain_ref_path = state_root.join("gain-reference.json");
        let existing = otohane_plan::edit::GainReference::new(-26.0, -23.0, -1.0).unwrap();
        otohane_io::work::save_gain_reference(&gain_ref_path, &existing).unwrap();

        let staging = PublicationStaging::create(&output).unwrap();
        let build_hex = "d".repeat(64);
        let staged_dir = staging.path().join("Tr2").join(&build_hex);
        fs::create_dir_all(&staged_dir).unwrap();
        fs::write(staged_dir.join("marker.txt"), b"payload").unwrap();

        let state_path = state_root.join("Tr2.json");
        let build_ref_dir = state_root.join("builds/Tr2");
        let build_ref_path = build_ref_dir.join(format!("{build_hex}.json"));
        let targets = CommitTargets {
            output: &output,
            state_dir_name: STATE_DIR,
            gain_reference_path: &gain_ref_path,
            target_lufs: Some(-23.0),
            staged_gain_reference: None,
            project_id: "Tr2",
            build_reference_dir: &build_ref_dir,
            build_reference_path: &build_ref_path,
        };
        assert!(commit_build_with_writer(
            targets,
            sample_pending(state_path.clone(), Some(staged_dir.clone()), &build_hex),
            |_, _| Err(io::Error::other("injected failure")),
        )
        .is_err());
        assert!(!output.join("Tr2").join(&build_hex).exists());
        assert!(staged_dir.join("marker.txt").is_file());
        assert_eq!(
            otohane_io::work::load_gain_reference(&gain_ref_path).unwrap(),
            Some(existing)
        );
    }

    #[test]
    fn recorded_local_voice_diff_lu_check_detects_drift_and_missing_field() {
        assert!(recorded_local_voice_diff_lu_matches(
            &serde_json::json!({ "local_voice_diff_lu": 6.0 }),
            6.0
        ));
        assert!(recorded_local_voice_diff_lu_matches(
            &serde_json::json!({ "local_voice_diff_lu": -0.0 }),
            0.0
        ));
        assert!(!recorded_local_voice_diff_lu_matches(
            &serde_json::json!({ "local_voice_diff_lu": 6.0 }),
            3.0
        ));
        assert!(!recorded_local_voice_diff_lu_matches(
            &serde_json::json!({}),
            6.0
        ));
    }
}
