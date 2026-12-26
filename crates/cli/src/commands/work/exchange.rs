use super::{
    edit, hash_path, invalid, latest_analysis, pass, ContentHash, OutcomeReason, PreparedTrack,
    Runner, Status, Track, TrackResult, VoicePassError, HELP,
};
use crate::commands::{excerpt, transcript, util::InvalidResultExt};
use otohane_io::excerpt::Endpoint;
use std::{
    io,
    path::{Path, PathBuf},
};
impl Runner<'_> {
    fn final_dialogue_observations(
        &self,
        track: &Track,
        prepared: &PreparedTrack,
    ) -> io::Result<(
        otohane_plan::observation::Observation,
        Option<crate::pass::dialogue::RecordedDialogue>,
    )> {
        let external = self.args.asr_transcript.as_ref().map(|path| {
            crate::commands::observation::Acquisition::External(
                pass::pack::asr::Response::standalone(path.clone()),
            )
        });
        self.settings.input(track)?.dialogue_observations(
            prepared,
            self.settings.g2p_dictionary_sha256.as_deref(),
            external.as_ref().or(self.settings.acquisition.as_ref()),
            &track.audio.edit,
        )
    }

    pub(super) fn transcript(&self, track: &Track) -> Result<TrackResult, VoicePassError> {
        let prepared = self.prepared(track)?;
        let audio = &track.audio.edit;
        let source_sha = hash_path(audio)?;
        let script_sha = hash_path(&track.script)?;
        let binding = prepared.snapshot.source_binding();
        crate::commands::util::ensure!(
            source_sha.to_hex() == binding.sha256()
                && script_sha.to_hex() == prepared.script.sha256
                && prepared.script.sha256 == prepared.snapshot.script().to_hex(),
            "finished transcript inputs changed during preparation"
        );
        let (asr, local) = self.final_dialogue_observations(track, &prepared)?;
        let document = pass::transcript::build(&prepared, audio, &asr, local.as_ref())?;
        if document.source.sha256 != binding.sha256()
            || document.script.sha256 != prepared.script.sha256
            || hash_path(audio)? != source_sha
            || hash_path(&track.script)? != script_sha
        {
            return Err(invalid("finished transcript inputs changed during observation").into());
        }
        let out = self.args.out.as_deref().expect("validated --out");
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
        Ok(TrackResult::new(track, status, reasons, vec![path], None))
    }

    pub(super) fn excerpt(
        &self,
        track: &Track,
        state: &Path,
    ) -> Result<excerpt::Outcome, VoicePassError> {
        if !track.voices.is_empty() && self.args.from.as_deref() == Some(Path::new("build")) {
            let report = if let Some(path) = &self.args.build_report {
                if path.file_name().and_then(|s| s.to_str())
                    != Some(crate::commands::voice_draft::REPORT)
                {
                    self.report_build(track, path)?;
                }
                path.clone()
            } else {
                let outcome = self.published(track, state, false)?;
                outcome
                    .artifact
                    .ok_or_else(|| invalid("missing published multi-speaker build"))?
                    .join("build-report.json")
            };
            let range = self.args.lines.as_deref().and_then(Path::to_str).ok_or_else(|| invalid("multi-speaker excerpt requires --lines bXXXX-bYYYY or projected line numbers"))?;
            return Ok(excerpt::blocks(
                track,
                &report,
                range,
                self.args.out.as_deref().expect("validated --out"),
            )?);
        }
        let prepared = self.prepared(track)?;
        let selection = match (&self.args.selection, &self.args.lines) {
            (Some(path), None) => otohane_io::excerpt::Selection::load(path)?,
            (None, Some(lines)) => otohane_io::excerpt::Selection::lines(
                lines
                    .to_str()
                    .ok_or_else(|| invalid("--lines が不正です"))?,
            )?,
            _ => return Err(invalid(HELP).into()),
        };
        if selection
            .script_sha256
            .as_ref()
            .is_some_and(|sha| *sha != prepared.script.sha256)
        {
            return Err(invalid("指定の script_sha256 が作品入力の台本と違います").into());
        }
        let mut protected = vec![track.script.clone(), track.audio.edit.clone()];
        protected.extend(self.args.asr_transcript.iter().cloned());
        protected.extend(self.args.selection.iter().cloned());
        let gaps = |root: &Path, id: ContentHash| -> io::Result<_> {
            let archive = pass::SealedRevision::read(&root.join(id.to_hex()), Some(id))?;
            archive.gaps(&prepared.snapshot)
        };
        let (target, evidence) = if self.args.from.as_deref() == Some(Path::new("build")) {
            let outcome = if let Some(path) = &self.args.build_report {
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
            if pass::digest(&timeline_bytes)? != report.timeline_sha256 {
                return Err(invalid("抜粋の timeline が build と一致しません").into());
            }
            protected.extend([report_path, timeline_path]);
            let timeline: serde_json::Value =
                serde_json::from_slice(&timeline_bytes).or_invalid()?;
            let voice = timeline["items"]
                .as_array()
                .ok_or_else(|| invalid("timeline に items がありません"))?
                .iter()
                .filter(|item| item["kind"] == "voice")
                .map(|item| {
                    let at = |key: &str, i: usize| {
                        item[key][i]
                            .as_i64()
                            .ok_or_else(|| invalid("timeline の声の片が不正です"))
                    };
                    Ok((at("program", 0)?, at("program", 1)?, at("source", 0)?))
                })
                .collect::<io::Result<Vec<_>>>()?;
            let mut evidence = gaps(&published.analysis_root, id)?;
            if selection.clips.iter().any(|clip| {
                matches!(clip.from, Endpoint::Line(_)) || matches!(clip.to, Endpoint::Line(_))
            }) {
                protected.extend([
                    dir.join(edit::EDIT_FILE),
                    dir.join(otohane_io::analysis::FILE),
                ]);
                edit::resolve_excerpt_readings(
                    &dir,
                    &prepared,
                    report.decisions_sha256,
                    &mut evidence.readings,
                )?;
            }
            (
                excerpt::Target {
                    from: "build",
                    audio: dir.join("mix.wav"),
                    sha256: report.mix_sha256,
                    build_id: Some(build.to_hex()),
                    analysis_id: published.analysis_id.clone(),
                    voice: Some(voice),
                },
                evidence,
            )
        } else {
            let (from, id, evidence) = if self.args.audio.is_some() {
                let (asr, local) = self.final_dialogue_observations(track, &prepared)?;
                let evidence =
                    pass::excerpt_observations(&prepared, &track.audio.edit, &asr, local.as_ref())?;
                let id = pass::digest(&serde_json::to_vec(&evidence).or_invalid()?)?.to_hex();
                ("final", id, evidence)
            } else {
                let root = self.analysis_root(track);
                let id = latest_analysis(&root)?;
                let evidence = gaps(&root, id)?;
                ("source", id.to_hex(), evidence)
            };
            (
                excerpt::Target {
                    from,
                    audio: track.audio.edit.clone(),
                    sha256: ContentHash::parse_hex(prepared.snapshot.source_binding().sha256())
                        .or_invalid()?,
                    build_id: None,
                    analysis_id: id,
                    voice: None,
                },
                evidence,
            )
        };
        let out = self.args.out.as_deref().expect("validated --out");
        Ok(excerpt::run(
            excerpt::Inputs {
                script: &prepared.script,
                snapshot_sha256: &prepared.snapshot.identity().to_hex(),
                evidence: &evidence,
                selection: &selection,
                out,
                protected: &protected.iter().map(PathBuf::as_path).collect::<Vec<_>>(),
            },
            target,
        )?)
    }
}
