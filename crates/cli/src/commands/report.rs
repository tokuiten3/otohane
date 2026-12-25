use std::{collections::BTreeMap, path::PathBuf};

use otohane_io::{
    snapshot::{ProcessedSyncEvidence, ProcessedSyncFailure},
    work::{ReferenceAudio, Track},
};
use serde::Serialize;

use crate::{
    pass::{self, VoicePassError},
    workflow::{OutcomeReason, Status},
};

use super::{arguments::Command, se_divergence, state::Attempt};

#[derive(Clone, Serialize)]
pub(super) struct TrackResult {
    track: String,
    pub(super) status: Status,
    pub(super) reasons: Vec<OutcomeReason>,
    pub(super) artifacts: Vec<PathBuf>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) questions: Vec<super::map::ReviewQuestion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) draft_mix_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) draft: Option<serde_json::Value>,
    pub(super) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) processed_sync: Option<ProcessedSyncEvidence>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_attempt: Option<Attempt>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) acceptance_inspection: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) performance_attributions: Option<BTreeMap<String, serde_json::Value>>,
}

#[derive(Serialize)]
pub(super) struct Report {
    status: Status,
    exit_code: i32,
    stage: &'static str,
    tracks: Vec<TrackResult>,
    error: Option<String>,
    reasons: Vec<OutcomeReason>,
    #[serde(skip_serializing_if = "Option::is_none")]
    acceptance_inspection: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) se_cross_track_findings: Vec<se_divergence::Finding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) inputs: Option<Inputs>,
}

#[derive(Serialize)]
pub(super) struct Inputs {
    pub(super) edit: Vec<InputAudio>,
    pub(super) references: Vec<InputAudio>,
}

#[derive(Serialize)]
pub(super) struct InputAudio {
    pub(super) id: String,
    pub(super) path: PathBuf,
    pub(super) duration_s: f64,
    pub(super) channels: u32,
    pub(super) sample_rate: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) kind: Option<otohane_io::work::ReferenceKind>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) track: Option<String>,
}

impl InputAudio {
    pub(super) fn read_with_frames(
        id: &str,
        path: &std::path::Path,
        note: Option<String>,
    ) -> std::io::Result<(Self, u64)> {
        let info = otohane_io::audio::AudioReader::open(path)?.info();
        Ok((
            Self {
                id: id.to_owned(),
                path: path.to_owned(),
                duration_s: info.frames as f64 / f64::from(info.sample_rate),
                channels: info.channels,
                sample_rate: info.sample_rate,
                note,
                kind: None,
                track: None,
            },
            info.frames,
        ))
    }

    pub(super) fn read(
        id: &str,
        path: &std::path::Path,
        note: Option<String>,
    ) -> std::io::Result<Self> {
        Self::read_with_frames(id, path, note).map(|(audio, _)| audio)
    }

    pub(super) fn reference(reference: &ReferenceAudio) -> std::io::Result<Self> {
        let audio = Self::read(&reference.id, &reference.audio, reference.note.clone())?;
        Ok(Self {
            kind: reference.kind,
            track: reference.track.clone(),
            ..audio
        })
    }
}

impl Report {
    pub(super) fn from_tracks(stage: &'static str, tracks: Vec<TrackResult>) -> Self {
        let status = tracks
            .iter()
            .map(|item| item.status)
            .max_by_key(|status| status.exit_code())
            .unwrap_or(Status::NotRun);
        let reasons = tracks
            .iter()
            .flat_map(|track| track.reasons.iter().cloned())
            .collect();
        Self {
            status,
            exit_code: status.exit_code(),
            stage,
            tracks,
            error: None,
            reasons,
            acceptance_inspection: None,
            se_cross_track_findings: Vec::new(),
            inputs: None,
        }
    }

    pub(super) fn command_error(error: VoicePassError, inspection: bool) -> Self {
        let status = error.status();
        Self {
            status,
            exit_code: status.exit_code(),
            stage: "command",
            tracks: Vec::new(),
            reasons: vec![error.outcome_reason()],
            error: Some(error.to_string()),
            acceptance_inspection: inspection
                .then(|| pass::command_unmeasured_json("command_failed")),
            se_cross_track_findings: Vec::new(),
            inputs: None,
        }
    }

    pub(super) fn print(self, json: bool) -> i32 {
        if json {
            match serde_json::to_string(&self) {
                Ok(json) => super::write_stdout(&json),
                Err(error) => {
                    eprintln!("{error}");
                    return 4;
                }
            }
        } else {
            super::write_stdout(&format!("{} {}", self.stage, self.exit_code));
            for item in &self.tracks {
                super::write_stdout(&format!("{} {:?}", item.track, item.status));
                if let Some(draft) = &item.draft {
                    super::write_stdout(&format!(
                        "  試聴専用・昇格不可 未適用検査: {}",
                        draft["not_enforced"]
                    ));
                }
                for path in &item.artifacts {
                    super::write_stdout(&path.display().to_string());
                }
                for reason in &item.reasons {
                    if let OutcomeReason::EditFinding {
                        track,
                        blocking,
                        finding,
                    } = reason
                    {
                        let level = if *blocking { "要修正" } else { "警告" };
                        super::write_stdout(&format!("  {track} {level} {finding}"));
                    }
                }
                for question in &item.questions {
                    super::write_stdout(&format!("  要判断 {}", serde_json::json!(question)));
                }
                if let Some(attributions) = &item.performance_attributions {
                    for (id, attribution) in attributions {
                        super::write_stdout(&format!("  演技 {id} {attribution}"));
                    }
                }
                if let Some(attempt) = item
                    .last_attempt
                    .as_ref()
                    .filter(|attempt| attempt.status != Status::Complete)
                {
                    super::write_stdout(&format!("  直近のbuild試行 {:?}", attempt.status));
                    if let Some(error) = &attempt.error {
                        eprintln!("{error}");
                    }
                }
                if let Some(error) = &item.error {
                    eprintln!("{error}");
                }
            }
            for finding in &self.se_cross_track_findings {
                super::write_stdout(&finding.to_string());
            }
            if let Some(inputs) = &self.inputs {
                for (role, audio) in inputs
                    .edit
                    .iter()
                    .map(|audio| ("編集対象", audio))
                    .chain(inputs.references.iter().map(|audio| ("参考音", audio)))
                {
                    let relation = match (audio.kind, audio.track.as_deref()) {
                        (Some(otohane_io::work::ReferenceKind::AlternateTake), Some(track)) => {
                            format!(" (別テイク: {track})")
                        }
                        (Some(otohane_io::work::ReferenceKind::AlternateTake), None) => {
                            " (別テイク)".into()
                        }
                        (Some(otohane_io::work::ReferenceKind::OtherScene), _) => {
                            " (別シーン)".into()
                        }
                        (None, _) => String::new(),
                    };
                    super::write_stdout(&format!(
                        "{role} {} {:.3}秒 {}ch {}Hz{relation}",
                        audio.id, audio.duration_s, audio.channels, audio.sample_rate
                    ));
                }
            }
            if let Some(error) = &self.error {
                eprintln!("{error}");
            }
        }
        self.exit_code
    }
}

impl TrackResult {
    pub(super) fn from_voice(
        track: &Track,
        outcome: pass::VoicePassOutcome,
        attempt: Option<Attempt>,
    ) -> Self {
        Self::new(
            track,
            outcome.status,
            outcome.reasons,
            outcome.artifact.into_iter().collect(),
            attempt,
        )
    }

    pub(super) fn new(
        track: &Track,
        status: Status,
        reasons: Vec<OutcomeReason>,
        artifacts: Vec<PathBuf>,
        last_attempt: Option<Attempt>,
    ) -> Self {
        Self {
            track: track.name.clone(),
            status,
            reasons,
            artifacts,
            error: None,
            draft_mix_sha256: None,
            draft: None,
            processed_sync: None,
            last_attempt,
            acceptance_inspection: None,
            performance_attributions: None,
            questions: vec![],
        }
    }

    pub(super) fn failed(
        track: &Track,
        command: Command,
        error: &VoicePassError,
        diagnostic: String,
        last_attempt: Option<Attempt>,
    ) -> Self {
        let mut report = Self::new(
            track,
            error.status(),
            vec![error.outcome_reason()],
            vec![],
            last_attempt,
        );
        report.error = Some(diagnostic);
        report.processed_sync = match error {
            VoicePassError::Io(err) if command == Command::Check => err
                .get_ref()
                .and_then(|cause| cause.downcast_ref::<ProcessedSyncFailure>())
                .map(|failure| (*failure.0).clone()),
            _ => None,
        };
        report
    }
}
