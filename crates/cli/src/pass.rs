use std::{
    io::{self, Read},
    path::{Path, PathBuf},
};

use crate::util::{invalid, sha256_hex};
use otohane_io::{build_artifacts::BuildId, filesystem::open_source};
use otohane_plan::{
    decisions::DecisionError,
    snapshot::ContentHash,
    time::{Clock, Program},
};
use otohane_render::voice_build::{BuildStage, VoiceBuildError};

use crate::workflow::{self, OutcomeReason, Referral, Status, WorkflowError};

mod acceptance;
mod acoustics;
#[cfg(test)]
mod test_support;
pub(crate) use acoustics::FILE as ACOUSTIC_FILE;
mod listening;
pub(crate) use listening::{attest, facts, hash_audio_range, pack, reconcile};
mod analysis;
pub(crate) use analysis::{
    analyze_loaded_pcm, excerpt_observations, observe_loaded_pcm, AnalysisSidecar, SealedRevision,
};
pub use analysis::{analyze_measured_pcm, analyze_recorded, AnalysisInputs, BoundCoverage};
pub mod dialogue;
mod dialogue_gaps;
pub(crate) mod dialogue_positions;
pub(crate) use dialogue_gaps::{Reading, Receipt as GapInputs, FILE as DIALOGUE_GAP_FILE};
mod build;
pub mod destinations;
mod drop_levels;
pub use build::finish_edit;
pub(crate) use build::{finish_edit_with_drop_energy_cached, BuildDestination};
mod build_report;
pub(crate) use build_report::{
    mix_inputs, probe_build, published_se_levels, ClipFrameRanges, ProbeBuild, PublishedSeLevel,
};
mod checks;
pub mod edit;
mod executable;
mod finding;
pub(crate) use executable::{prepare_resources, ExecutableIdentity, PRODUCT_CODE};
pub(crate) mod gain_reference;
mod identity;
pub(crate) use edit::validate_edit_plan_cached;
mod line_coverage;
pub(crate) use line_coverage::{LineCoverageEvidence, FILE as LINE_COVERAGE_FILE};
mod post_build;
mod publication;
pub(crate) use publication::replace_draft_mix;
mod script_match;
pub use script_match::ScriptMatchSource;
mod script_review;
mod se_boundaries;
#[expect(
    clippy::unreachable,
    reason = "Script::se_cues yields only SE lines to the let-else pattern"
)]
mod se_program;
pub(crate) mod speaker_qa;
pub(crate) use se_program::{speaker_effects, standalone_lengths};
#[cfg_attr(
    test,
    expect(
        clippy::unwrap_in_result,
        reason = "The fixture unwraps a known interval difference"
    )
)]
mod se_spacing_activity;
pub(crate) use se_spacing_activity::SPLICE_ABSOLUTE_DBFS;
pub(crate) mod transcript;
mod verification;
pub use verification::check_published_edit;
pub(crate) use verification::{check_published_edit_cached, PublicationInputs};
mod work_gain;
pub use work_gain::WorkGainTrack;
pub(crate) use work_gain::{lane_plan, PassCache};

pub struct VoicePassOptions<'a> {
    pub work_root: &'a Path,
    pub soundcraft_binary: &'a Path,
    pub output: &'a Path,
    pub program_clock: Clock<Program>,
    pub work_gain_tracks: &'a [WorkGainTrack<'a>],
    pub referrals: Vec<Referral>,
    pub script_match: Option<ScriptMatchSource<'a>>,
}

#[derive(Debug)]
pub enum VoicePassError {
    Io(io::Error),
    Workflow(WorkflowError),
    Publication(io::Error),
    InvalidReport(io::Error),
}

fn se_label_gain_stop_reason(error: &io::Error) -> Option<OutcomeReason> {
    use otohane_io::work::{SeLabelGainError, SeLabelGainErrorKind};

    let error = error.get_ref()?.downcast_ref::<SeLabelGainError>()?;
    let code = match error.kind {
        SeLabelGainErrorKind::UnknownLabel => "se_label_gain_adjustment.unknown_label",
        SeLabelGainErrorKind::UnusedLabel => "se_label_gain_adjustment.unused_label",
    };
    Some(OutcomeReason::Stop(code.into()))
}

impl VoicePassError {
    pub(crate) fn gain_stop(source: io::Error) -> Self {
        VoiceBuildError::Stopped {
            stage: BuildStage::Gain,
            source,
        }
        .into()
    }

    pub fn status(&self) -> Status {
        match self {
            Self::Io(_) | Self::InvalidReport(_) => Status::NotRun,
            Self::Workflow(error) => error.status(),
            Self::Publication(_) => Status::Incomplete,
        }
    }

    pub(crate) fn outcome_reason(&self) -> OutcomeReason {
        let label_gain_error = match self {
            Self::Io(error) => se_label_gain_stop_reason(error),
            Self::Workflow(WorkflowError::Build(VoiceBuildError::NotRun(error))) => {
                se_label_gain_stop_reason(error)
            }
            _ => None,
        };
        if let Some(reason) = label_gain_error {
            return reason;
        }

        match self {
            Self::Io(error) => workflow::observation_unavailable_reason(error)
                .map_or(OutcomeReason::InvalidInput, |code| {
                    OutcomeReason::ObservationUnavailable(code.into())
                }),
            Self::InvalidReport(_) => OutcomeReason::InvalidReport,
            Self::Publication(_) => OutcomeReason::Stop("publication".into()),
            Self::Workflow(WorkflowError::StaleSnapshot | WorkflowError::StaleBuildOutput) => {
                OutcomeReason::StaleInputs
            }
            Self::Workflow(WorkflowError::BuildStopped(VoiceBuildError::Stopped {
                stage, ..
            })) => {
                let code = match stage {
                    BuildStage::Gain => "gain",
                    BuildStage::SoundCraft => "soundcraft",
                    BuildStage::ProgramProjection => "program_projection",
                    BuildStage::Quality => "quality",
                    BuildStage::Publication => "publication",
                };
                OutcomeReason::Stop(code.into())
            }
            Self::Workflow(error) => OutcomeReason::CommandError(error.reason()),
        }
    }
}

impl From<io::Error> for VoicePassError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<VoiceBuildError> for VoicePassError {
    fn from(error: VoiceBuildError) -> Self {
        Self::Workflow(match error {
            VoiceBuildError::NotRun(_) => WorkflowError::Build(error),
            VoiceBuildError::Stopped { .. } => WorkflowError::BuildStopped(error),
        })
    }
}

impl From<DecisionError> for VoicePassError {
    fn from(error: DecisionError) -> Self {
        Self::Workflow(WorkflowError::Decision(error))
    }
}

impl std::fmt::Display for VoicePassError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) | Self::Publication(error) | Self::InvalidReport(error) => {
                error.fmt(formatter)
            }
            Self::Workflow(error) => write!(formatter, "{error:?}"),
        }
    }
}

impl std::error::Error for VoicePassError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) | Self::Publication(error) | Self::InvalidReport(error) => Some(error),
            Self::Workflow(WorkflowError::Build(VoiceBuildError::NotRun(error))) => Some(error),
            Self::Workflow(WorkflowError::BuildStopped(VoiceBuildError::Stopped {
                source,
                ..
            })) => Some(source),
            Self::Workflow(_) => None,
        }
    }
}

#[derive(Debug)]
pub struct VoicePassOutcome {
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
    pub build_id: Option<BuildId>,
    pub artifact: Option<PathBuf>,
    pub draft_mix_sha256: Option<String>,
}

impl VoicePassOutcome {
    pub(crate) fn incomplete(reasons: impl IntoIterator<Item = OutcomeReason>) -> Self {
        Self {
            status: Status::Incomplete,
            reasons: reasons.into_iter().collect(),
            build_id: None,
            artifact: None,
            draft_mix_sha256: None,
        }
    }
}

pub(crate) fn archived_coverage(
    root: &Path,
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    analysis_id: ContentHash,
) -> Option<BoundCoverage> {
    analysis::load_analysis(root, snapshot, analysis_id)
        .ok()
        .and_then(|archived| archived.coverage)
}

pub(crate) fn unmeasured_fallback(
    coverage: Option<&BoundCoverage>,
    script: Option<&otohane_io::script::Script>,
    snapshot: Option<&otohane_plan::snapshot::InputSnapshot>,
    reasons: &[OutcomeReason],
    reason: &str,
) -> io::Result<serde_json::Value> {
    let inspection = post_build::unmeasured(
        post_build::InspectionContext {
            coverage,
            script,
            snapshot,
            reasons,
            diagnostics: &[],
        },
        reason,
    );
    serde_json::to_value(&inspection).map_err(invalid)
}

pub(crate) fn command_unmeasured_json(reason: &str) -> serde_json::Value {
    serde_json::to_value(post_build::command_unmeasured(reason)).unwrap_or(serde_json::Value::Null)
}

pub(crate) fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    open_source(path)?.read_to_end(&mut data)?;
    Ok(data)
}

pub(crate) fn digest(bytes: &[u8]) -> io::Result<ContentHash> {
    ContentHash::parse_hex(&sha256_hex(bytes)).map_err(invalid)
}

fn source_frames(span: otohane_plan::interval::SourceRange) -> [i64; 2] {
    [span.start().value(), span.end().value()]
}

fn bound_range(
    extent: otohane_plan::interval::SourceRange,
    [start, end]: [i64; 2],
    error: &str,
) -> io::Result<otohane_plan::interval::SourceRange> {
    use crate::util::{ensure, InvalidResultExt};
    let span = otohane_plan::interval::SourceRange::from_values(extent.clock(), start, end)
        .or_invalid()?;
    ensure!(extent.contains(span).or_invalid()?, error);
    Ok(span)
}

fn bound_spans(
    extent: otohane_plan::interval::SourceRange,
    rows: Vec<[i64; 2]>,
    error: &str,
) -> io::Result<otohane_plan::interval::DisjointSpans<otohane_plan::time::Source>> {
    use crate::util::InvalidResultExt;
    let spans = rows
        .into_iter()
        .map(|row| bound_range(extent, row, error))
        .collect::<io::Result<_>>()?;
    otohane_plan::interval::DisjointSpans::new(extent.clock(), spans).or_invalid()
}
