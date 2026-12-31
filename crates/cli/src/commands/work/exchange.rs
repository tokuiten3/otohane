use super::{
    edit, hash_path, latest_analysis, pass, ContentHash, OutcomeReason, PreparedTrack, Runner,
    Status, Track, TrackResult, VoicePassError,
};
use crate::commands::{
    arguments::{ExcerptSelection, ExcerptSource},
    excerpt, transcript,
};
use crate::util::{invalid, InvalidResultExt};
use otohane_dsp::dialogue_gap::ClipSpan;
use otohane_io::{
    excerpt::Endpoint,
    timeline::{self, Item},
};
use std::{
    io,
    path::{Path, PathBuf},
};
struct ExcerptTarget {
    target: excerpt::Target,
    evidence: pass::GapInputs,
    protected: Vec<PathBuf>,
}
fn gaps(root: &Path, id: ContentHash, prepared: &PreparedTrack) -> io::Result<pass::GapInputs> {
    pass::SealedRevision::read(&root.join(id.to_hex()), Some(id))?.gaps(&prepared.snapshot)
}
impl Runner<'_> {
    fn final_dialogue_observations(
        &self,
        track: &Track,
        prepared: &PreparedTrack,
    ) -> io::Result<(
        otohane_plan::observation::Observation,
        Option<crate::pass::dialogue::RecordedDialogue>,
    )> {
        let external = self.args.command.asr_transcript().map(|path| {
            crate::commands::observation::Acquisition::External(
                pass::pack::asr::Response::standalone(path.to_owned()),
            )
        });
        self.settings.input(track)?.dialogue_observations(
            prepared,
            self.settings.g2p_dictionary_sha256.as_deref(),
            external.as_ref().or(self.settings.acquisition.as_ref()),
            &track.audio.edit,
        )
    }

    pub(super) fn transcript(
        &self,
        track: &Track,
        out: &Path,
    ) -> Result<TrackResult, VoicePassError> {
        let prepared = self.prepared(track)?;
        let audio = &track.audio.edit;
        let source_sha = hash_path(audio)?;
        let script_sha = hash_path(&track.script)?;
        let binding = prepared.snapshot.source_binding();
        crate::util::ensure!(
            source_sha == binding.sha256()
                && script_sha.to_hex() == prepared.script.sha256
                && prepared.script.sha256 == prepared.snapshot.script().to_hex(),
            "finished transcript inputs changed during preparation"
        );
        let (asr, local) = self.final_dialogue_observations(track, &prepared)?;
        let document = pass::transcript::build(&prepared, audio, &asr, local.as_ref())?;
        if document.source.sha256 != binding.sha256().to_hex()
            || document.script.sha256 != prepared.script.sha256
            || hash_path(audio)? != source_sha
            || hash_path(&track.script)? != script_sha
        {
            return Err(invalid("finished transcript inputs changed during observation").into());
        }

        let path = transcript::publish(out, &document)?;
        let missing = if document.coverage_frames.is_empty() {
            Some("asr_coverage")
        } else if document.rows.is_empty() && !document.script_lines.is_empty() {
            Some("timed_dialogue")
        } else {
            None
        };
        let status = if missing.is_some() {
            Status::Incomplete
        } else {
            Status::Complete
        };
        let reasons = missing
            .into_iter()
            .map(|reason| OutcomeReason::RequiredUnmeasured(reason.into()))
            .collect();
        Ok(TrackResult::new(track, status, reasons, vec![path]))
    }

    pub(super) fn excerpt(
        &self,
        track: &Track,
        state: &Path,
        source: &ExcerptSource,
        request: &ExcerptSelection,
        out: &Path,
    ) -> Result<excerpt::Outcome, VoicePassError> {
        if let (false, ExcerptSource::Build { report }) = (track.voices.is_empty(), source) {
            let report = if let Some(path) = report {
                self.report_build(track, path)?;
                path.clone()
            } else {
                let outcome = self.published(track, state, false)?;
                outcome
                    .artifact
                    .ok_or_else(|| invalid("missing published multi-speaker build"))?
                    .join("build-report.json")
            };
            let ExcerptSelection::Lines(range) = request else {
                return Err(invalid(
                    "multi-speaker excerpt requires --lines bXXXX-bYYYY or projected line numbers",
                )
                .into());
            };
            return Ok(excerpt::blocks(&report, range, out)?);
        }
        let prepared = self.prepared(track)?;
        let selection = match request {
            ExcerptSelection::File(path) => otohane_io::excerpt::Selection::load(path)?,
            ExcerptSelection::Lines(lines) => otohane_io::excerpt::Selection::lines(lines)?,
        };
        if selection
            .file
            .as_ref()
            .is_some_and(|file| file.script_sha256 != prepared.script.sha256)
        {
            return Err(invalid("指定の script_sha256 が作品入力の台本と違います").into());
        }
        let mut protected = vec![track.script.clone(), track.audio.edit.clone()];
        protected.extend(self.args.command.asr_transcript().map(Path::to_owned));
        if let ExcerptSelection::File(path) = request {
            protected.push(path.clone());
        }
        let resolved = match source {
            ExcerptSource::Build { report } => self.published_excerpt_target(
                track,
                state,
                &prepared,
                report.as_deref(),
                selection.clips.iter().any(|clip| {
                    matches!(clip.from, Endpoint::Line(_)) || matches!(clip.to, Endpoint::Line(_))
                }),
            )?,
            ExcerptSource::Final { .. } | ExcerptSource::Source => self.original_excerpt_target(
                track,
                &prepared,
                matches!(source, ExcerptSource::Final { .. }),
            )?,
        };
        protected.extend(resolved.protected);
        Ok(excerpt::run_with_fade(
            excerpt::Inputs {
                script: &prepared.script,
                snapshot_sha256: &prepared.snapshot.identity().to_hex(),
                evidence: &resolved.evidence,
                selection: &selection,
                out,
                protected: &protected.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            },
            resolved.target,
            &self.work.resolved_settings.editing.fade,
        )?)
    }

    fn published_excerpt_target(
        &self,
        track: &Track,
        state: &Path,
        prepared: &PreparedTrack,
        report: Option<&Path>,
        uses_lines: bool,
    ) -> Result<ExcerptTarget, VoicePassError> {
        let outcome = if let Some(path) = report {
            let build = self.report_build(track, path)?;
            let reference = self
                .published_reference(track, state, build)?
                .ok_or_else(|| invalid("指定した公開済み build の解析参照がありません"))?;
            self.verify_publication(track, reference, true)?
        } else {
            self.published(track, state, false)?
        };
        let (Status::Complete, Some(dir), Some(build)) =
            (outcome.status, outcome.artifact, outcome.build_id)
        else {
            return Err(invalid(
                "complete の公開済み build がありません（status で状態を確かめてください）",
            )
            .into());
        };
        let mut published = self
            .published_reference(track, state, build)?
            .ok_or_else(|| invalid("公開済み build の解析参照がありません"))?;
        published.locate(self.work_root)?;
        let report_path = dir.join("build-report.json");
        let report = pass::probe_build(&report_path)?;
        let id = ContentHash::parse_hex(&published.analysis_id).or_invalid()?;
        if report.id != build
            || report.measured_status != Status::Complete
            || report.snapshot_sha256 != prepared.snapshot.identity()
            || report.analysis_id != id
        {
            return Err(invalid("抜粋の build と解析参照が一致しません").into());
        }
        let timeline_path = dir.join("timeline.json");
        let timeline_bytes = pass::read(&timeline_path)?;
        if ContentHash::of(&timeline_bytes) != report.timeline_sha256 {
            return Err(invalid("抜粋の timeline が build と一致しません").into());
        }
        let mut protected = vec![report_path, timeline_path];
        let voice = timeline::decode(&timeline_bytes)?
            .items
            .iter()
            .filter_map(|item| match item {
                Item::Voice {
                    source, program, ..
                } => Some(ClipSpan {
                    program: (program[0], program[1]),
                    source_start: source[0],
                }),
                Item::Silence { .. } => None,
            })
            .collect();
        let mut evidence = gaps(&published.analysis_root, id, prepared)?;
        if uses_lines {
            protected.extend([
                dir.join(edit::EDIT_FILE),
                dir.join(otohane_io::analysis::FILE),
            ]);
            edit::resolve_excerpt_readings(
                &dir,
                prepared,
                report.decisions_sha256,
                &mut evidence.readings,
            )?;
        }
        Ok(ExcerptTarget {
            protected,
            target: excerpt::Target {
                from: "build",
                audio: dir.join("mix.wav"),
                sha256: report.mix_sha256,
                build_id: Some(build.to_hex()),
                analysis_id: published.analysis_id.clone(),
                voice: Some(voice),
            },
            evidence,
        })
    }

    fn original_excerpt_target(
        &self,
        track: &Track,
        prepared: &PreparedTrack,
        finished: bool,
    ) -> Result<ExcerptTarget, VoicePassError> {
        let (from, id, evidence) = if finished {
            let (asr, local) = self.final_dialogue_observations(track, prepared)?;
            let evidence =
                pass::excerpt_observations(prepared, &track.audio.edit, &asr, local.as_ref())?;
            let id = ContentHash::of(serde_json::to_vec(&evidence).or_invalid()?).to_hex();
            ("final", id, evidence)
        } else {
            let root = self.analysis_root(track);
            let id = latest_analysis(&root)?;
            let evidence = gaps(&root, id, prepared)?;
            ("source", id.to_hex(), evidence)
        };
        Ok(ExcerptTarget {
            protected: vec![],
            target: excerpt::Target {
                from,
                audio: track.audio.edit.clone(),
                sha256: prepared.snapshot.source_binding().sha256(),
                build_id: None,
                analysis_id: id,
                voice: None,
            },
            evidence,
        })
    }
}
