use super::*;
use crate::commands::util::project_component;

impl Runner<'_> {
    pub(super) fn analysis_root(&self, track: &Track) -> PathBuf {
        self.analysis_base
            .join(project_component(&track.project_id).as_ref())
    }

    pub(super) fn state_root(&self) -> PathBuf {
        self.work.output.join(self.work.state_dir_name())
    }

    pub(super) fn attempt_path(&self, track: &Track) -> PathBuf {
        self.state_root()
            .join("attempts")
            .join(format!("{}.json", track.project_id))
    }

    pub(super) fn edit_reference(
        &self,
        track: &Track,
        selected: bool,
    ) -> io::Result<Option<(PathBuf, EditReference)>> {
        let edit = self.edit_path(track, selected, &self.args.edit, "edit.json")?;
        let Some(edit) = edit else { return Ok(None) };
        let catalog = self.edit_path(track, selected, &self.args.map, "map.json")?;
        let drop_heard =
            self.edit_path(track, selected, &self.args.drop_heard, "drop-facts.json")?;
        drop_heard
            .as_deref()
            .map(crate::pass::facts::refuse_legacy)
            .transpose()?;
        Ok(Some((
            edit,
            EditReference {
                catalog,
                drop_heard,
            },
        )))
    }

    pub(super) fn edit_path(
        &self,
        track: &Track,
        selected: bool,
        path: &Option<PathBuf>,
        filename: &str,
    ) -> io::Result<Option<PathBuf>> {
        track_file(
            path.as_deref()
                .filter(|path| selected || is_track_pattern(path)),
            track,
            filename,
            selected,
        )
    }

    pub(super) fn edit_analysis(
        &self,
        track: &Track,
        paths: edit::EditPaths<'_>,
    ) -> io::Result<state::Archive> {
        if self.args.analysis.is_none() {
            if let Some(path) = paths.catalog {
                let id = crate::commands::map::analysis_id(path)?;
                return state::lookup_analysis_id(
                    &self.state_root(),
                    self.work_root,
                    &track.project_id,
                    id,
                );
            }
        }
        let root = self.analysis_root(track);
        let id = latest_analysis(&root).or_else(|error| {
            paths.load(&track.audio.edit)?;
            Err(error)
        })?;
        Ok(state::Archive { root, id })
    }

    pub(super) fn companion_references(
        &self,
        selected: &Track,
    ) -> io::Result<Vec<AnalysisReference>> {
        if self
            .work
            .resolved_settings
            .editing
            .voice
            .target_lufs
            .is_some()
        {
            return Ok(Vec::new());
        }
        let mut refs = Vec::new();
        for track in self
            .work
            .tracks
            .iter()
            .filter(|track| track.name != selected.name)
        {
            let Some((ledger, reference)) = self.edit_reference(track, false)? else {
                if self.args.draft {
                    continue;
                }
                return Err(invalid(
                    "複数トラックの --edit には全トラックを指定できるフォルダか {track} / {n} パターンが必要です",
                ));
            };
            if self.args.draft && !ledger.is_file() {
                continue;
            }
            if reference.catalog.is_none() {
                if self.args.draft {
                    continue;
                }
                return Err(invalid(
                    "複数トラックの --map には全トラックを指定できるフォルダか {track} / {n} パターンが必要です",
                ));
            }
            if self.args.draft
                && reference
                    .catalog
                    .as_deref()
                    .is_some_and(|path| !path.is_file())
            {
                continue;
            }
            let archive = match self.edit_analysis(track, reference.paths(&ledger)) {
                Ok(archive) => archive,
                Err(_) if self.args.draft => continue,
                Err(error) => return Err(error),
            };
            refs.push(AnalysisReference {
                track: track.name.clone(),
                root: archive.root,
                id: archive.id.to_hex(),
                edit_ledger: ledger,
                edit: Some(reference),
            });
        }
        Ok(refs)
    }

    pub(super) fn prepare_companions(
        &self,
        references: &[AnalysisReference],
    ) -> Result<Vec<Companion>, VoicePassError> {
        references
            .iter()
            .map(|reference| {
                let track = self.companion_track(reference)?;
                let prepared = self.prepared(track)?;
                let plan = default_plan(&prepared)?;
                let id = ContentHash::parse_hex(&reference.id).or_invalid()?;
                let edit = reference.edit.as_ref().ok_or_else(|| {
                    invalid("公開済み build のトラックに edit.v3 の参照がありません")
                })?;
                let edit = self.checked_edit(
                    &prepared,
                    track,
                    &reference.root,
                    id,
                    edit.paths(&reference.edit_ledger),
                )?;
                Ok(Companion {
                    track: prepared,
                    id,
                    plan,
                    edit,
                })
            })
            .collect()
    }

    pub(super) fn companion_track(&self, reference: &AnalysisReference) -> io::Result<&Track> {
        self.work
            .tracks
            .iter()
            .find(|track| track.name == reference.track)
            .ok_or_else(|| {
                invalid(format!(
                    "作品からトラックがなくなりました {}",
                    reference.track
                ))
            })
    }

    pub(super) fn transcripts(&self, track: &Track) -> io::Result<Option<RecordedScriptMatch>> {
        self.settings
            .input(track)?
            .script_match
            .as_ref()
            .map(|path| RecordedScriptMatch::decode(&fs::read(path)?))
            .transpose()
    }

    pub(super) fn load_intake(
        &self,
        track: &Track,
        prepared: &PreparedTrack,
    ) -> io::Result<Option<pass::BoundCoverage>> {
        let Some(dir) = self.args.intake_analysis.as_ref() else {
            return Ok(None);
        };
        let source = prepared
            .snapshot
            .audio(AudioRole::Edit)
            .ok_or_else(|| invalid("intake coverage needs the edit audio identity"))?
            .sha256();
        read_intake(dir, self.work, track, source).map(Some)
    }

    pub(super) fn fallback_inspection(
        &self,
        track: &Track,
        reasons: &[OutcomeReason],
    ) -> Option<serde_json::Value> {
        let script = Script::load_without_se(&track.script).ok();
        let cached = self.prepared.get_ready(&track.project_id).is_some();
        let snapshot = if cached {
            self.prepared(track)
                .ok()
                .map(|entry| entry.snapshot.clone())
        } else {
            None
        };
        if let Some(inspection) = coverage_fallback(
            self.args,
            self.work,
            track,
            script.as_ref(),
            snapshot.as_ref(),
            reasons,
            "build_not_completed",
        ) {
            return Some(inspection);
        }
        let coverage = snapshot.as_ref().and_then(|snapshot| {
            let (ledger, reference) = self.edit_reference(track, true).ok()??;
            let archive = self.edit_analysis(track, reference.paths(&ledger)).ok()?;
            pass::archived_coverage(&archive.root, snapshot, archive.id)
        });
        pass::unmeasured_fallback(
            coverage.as_ref(),
            false,
            script.as_ref(),
            snapshot.as_ref(),
            reasons,
            "build_not_completed",
        )
        .ok()
    }

    pub(super) fn options<'a>(
        &'a self,
        prepared: &PreparedTrack,
        recorded_script_match: Option<&'a RecordedScriptMatch>,
        work_gain_tracks: &'a [WorkGainTrack<'a>],
        intake: Option<&'a pass::BoundCoverage>,
    ) -> io::Result<VoicePassOptions<'a>> {
        Ok(VoicePassOptions {
            work_root: self.work_root,
            soundcraft_binary: &self.settings.soundcraft,
            output: &self.work.output,
            plan: default_plan(prepared)?,
            work_gain_tracks,
            referrals: vec![],
            recorded_script_match,
            live_script_match: if recorded_script_match.is_none() {
                let prompt = if self.work.is_v1() {
                    self.work.resolved_settings.analysis.asr_prompt.as_deref()
                } else {
                    prepared.project.settings.gemini_prompt.as_deref()
                };
                self.settings.final_asr(self.args.final_asr, prompt)?
            } else {
                None
            },
            intake_coverage: intake,
        })
    }
}

fn read_intake(
    dir: &Path,
    work: &Work,
    track: &Track,
    source: ContentHash,
) -> io::Result<pass::BoundCoverage> {
    let root = dir.join(project_component(&track.project_id).as_ref());
    let id = latest_analysis(&root)?;
    pass::load_intake_coverage(&root, id, &work.work_id, &track.name, source)
}

fn coverage_fallback(
    args: &Arguments,
    work: &Work,
    track: &Track,
    script: Option<&Script>,
    snapshot: Option<&otohane_plan::snapshot::InputSnapshot>,
    reasons: &[OutcomeReason],
    reason: &str,
) -> Option<serde_json::Value> {
    let dir = args.intake_analysis.as_ref()?;
    let coverage = hash_path(&track.audio.edit)
        .ok()
        .and_then(|source| read_intake(dir, work, track, source).ok());
    let intake = coverage.is_some();
    pass::unmeasured_fallback(
        coverage.as_ref(),
        intake,
        script,
        snapshot,
        reasons,
        if intake {
            reason
        } else {
            "intake_analysis_unavailable"
        },
    )
    .ok()
}

pub(super) fn build_input_failure(args: &Arguments, work: &Work, error: &VoicePassError) -> Report {
    let tracks = work
        .tracks
        .iter()
        .filter(|track| args.tracks.is_empty() || args.tracks.contains(&track.name))
        .map(|track| {
            let reasons = vec![error.outcome_reason()];
            let mut result =
                TrackResult::failed(track, args.command, error, error.to_string(), None);
            let script = Script::load_without_se(&track.script).ok();
            result.acceptance_inspection = coverage_fallback(
                args,
                work,
                track,
                script.as_ref(),
                None,
                &reasons,
                "build_input_failed",
            )
            .or_else(|| {
                pass::unmeasured_fallback(
                    None,
                    false,
                    script.as_ref(),
                    None,
                    &reasons,
                    "build_input_failed",
                )
                .ok()
            });
            result
        })
        .collect();
    Report::from_tracks(args.command.stage(), tracks)
}

pub(super) fn unresolved_companions(companions: &[Companion]) -> Option<VoicePassOutcome> {
    let mut unresolved = companions
        .iter()
        .filter(|track| track.edit.ready.is_none())
        .peekable();
    unresolved.peek()?;
    Some(VoicePassOutcome::incomplete(
        unresolved.flat_map(|track| track.edit.reasons.iter().cloned()),
    ))
}

pub(super) fn latest_analysis(root: &Path) -> io::Result<ContentHash> {
    let latest: String = read_json(&root.join("latest.json"))?;
    ContentHash::parse_hex(&latest).or_invalid()
}

pub(super) fn is_track_pattern(path: &Path) -> bool {
    let value = path.to_string_lossy();
    path.is_dir() || track_pattern(&value)
}

fn track_pattern(value: &str) -> bool {
    ["{project_id}", "{track}", "{n}", "{nn}", "{speaker}"]
        .iter()
        .any(|pattern| value.contains(pattern))
}

pub(super) fn track_file(
    path: Option<&Path>,
    track: &Track,
    filename: &str,
    allow_direct: bool,
) -> io::Result<Option<PathBuf>> {
    let Some(path) = path else { return Ok(None) };
    if path.is_dir() {
        let nested = path
            .join(project_component(&track.project_id).as_ref())
            .join(filename);
        if allow_direct && !nested.exists() {
            let direct = path.join(filename);
            if direct.is_file() {
                return Ok(Some(direct));
            }
        }
        return Ok(Some(nested));
    }
    let value = path.to_string_lossy();
    if !track_pattern(&value) {
        return Ok(Some(path.to_owned()));
    }
    let mut value = value
        .replace(
            "{project_id}",
            project_component(&track.project_id).as_ref(),
        )
        .replace("{track}", &track.name);
    if value.contains("{speaker}") {
        value = value.replace(
            "{speaker}",
            track
                .speaker
                .as_deref()
                .ok_or_else(|| invalid("path requires a speaker"))?,
        );
    }
    for token in ["{n}", "{nn}"] {
        if value.contains(token) {
            let number = expand_track_path(token, &track.name)?;
            value = value.replace(token, &number);
        }
    }
    Ok(Some(PathBuf::from(value)))
}

pub(super) fn gain_tracks<'a>(
    references: &'a [AnalysisReference],
    prepared: &'a [Companion],
) -> Vec<WorkGainTrack<'a>> {
    references
        .iter()
        .zip(prepared)
        .map(|(reference, track)| WorkGainTrack {
            track: track.track.as_ref(),
            analysis_root: &reference.root,
            analysis_id: track.id,
            edit: track
                .edit
                .ready
                .as_ref()
                .expect("companion preflight passed"),
            plan: track.plan.clone(),
        })
        .collect()
}

pub(super) fn default_plan(track: &PreparedTrack) -> io::Result<VoicePlanInput> {
    Ok(VoicePlanInput {
        program_clock: program_clock(track)?,
        clean: DisjointSpans::empty(track.snapshot.bundle().clock()),
        split_points: vec![],
        gain: GainDb::unity(),
        seam_requests: vec![],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn track_file_falls_back_to_direct_file_only_for_selected_track() {
        let dir = tempfile::tempdir().unwrap();
        let work_dir = dir.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            "work_id: demo\noutput: build\ntracks: [Tr1, Tr3]\nscript: '{track}.txt'\naudio: {edit: '{track}.wav'}\n",
        )
        .unwrap();
        for track in ["Tr1", "Tr3"] {
            std::fs::write(work_dir.join(format!("{track}.txt")), "hello\n").unwrap();
            std::fs::write(work_dir.join(format!("{track}.wav")), b"").unwrap();
        }
        let work = Work::load(&work_dir).unwrap();
        let tr1 = &work.tracks[0];
        let tr3 = &work.tracks[1];

        let flat = dir.path().join("map_Tr3");
        std::fs::create_dir(&flat).unwrap();
        std::fs::write(flat.join("map.json"), "{}").unwrap();

        assert_eq!(
            track_file(Some(&flat), tr3, "map.json", true).unwrap(),
            Some(flat.join("map.json"))
        );
        assert_eq!(
            track_file(Some(&flat), tr1, "map.json", false).unwrap(),
            Some(flat.join("demo_Tr1").join("map.json"))
        );

        let nested = flat.join("demo_Tr3").join("map.json");
        std::fs::create_dir_all(nested.parent().unwrap()).unwrap();
        std::fs::write(&nested, "{}").unwrap();
        assert_eq!(
            track_file(Some(&flat), tr3, "map.json", true).unwrap(),
            Some(nested)
        );
    }

    #[test]
    fn work_v1_uses_state_dir_and_n1_target_lufs() {
        let dir = tempfile::tempdir().unwrap();
        let work_dir = dir.path().join("work");
        std::fs::create_dir(&work_dir).unwrap();
        std::fs::write(
            work_dir.join("otohane.yaml"),
            concat!(
                "schema: otohane.work.v1\n",
                "work_id: demo\n",
                "editing:\n",
                "  voice:\n",
                "    target_lufs: -23.0\n",
                "script: '{track}.txt'\n",
                "audio: { edit: '{track}.wav' }\n",
                "tracks: [{ id: Tr1 }, { id: Tr2 }]\n",
            ),
        )
        .unwrap();
        for track in ["Tr1", "Tr2"] {
            std::fs::write(work_dir.join(format!("{track}.txt")), "hello\n").unwrap();
            std::fs::write(work_dir.join(format!("{track}.wav")), b"").unwrap();
        }
        let work = Work::load(&work_dir).unwrap();
        assert!(work.is_v1());
        assert_eq!(work.state_dir_name(), ".otohane");
        assert_eq!(
            work.gain_reference_path(),
            work.output.join(".otohane/gain-reference.json")
        );
        assert_eq!(
            work.resolved_settings.editing.voice.target_lufs,
            Some(-23.0)
        );
    }
}
