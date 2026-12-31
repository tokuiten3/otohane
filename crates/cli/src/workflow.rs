use std::collections::{BTreeMap, BTreeSet};

use otohane_plan::{
    decisions::{DecisionError, Id, Severity},
    measurement::{MeasurementResult, MeasurementState},
    snapshot::InputSnapshot,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Complete,
    Incomplete,
    WaitingForUser,
    NotRun,
}
impl Status {
    pub fn exit_code(self) -> i32 {
        match self {
            Self::Complete => 0,
            Self::Incomplete => 2,
            Self::WaitingForUser => 3,
            Self::NotRun => 4,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Referral {
    pub subject_id: Id,
    pub reason: String,
    pub candidates: Vec<ReferralCandidate>,
    pub recommended: Id,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReferralCandidate {
    pub id: Id,
    pub description: String,
}

#[derive(Debug)]
pub enum BuildFailure<E> {
    NotRun(E),
    Stopped(E),
}
#[derive(Debug)]
pub struct BuildOutput<T> {
    pub artifact: T,
    pub measurements: Vec<MeasurementResult<()>>,
    pub referrals: Vec<Referral>,
}
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "detail", rename_all = "snake_case")]
pub enum OutcomeReason {
    StaleInputs,
    MissingReport,
    AmbiguousPublishedBuild,
    NotRun,
    BuildUnfinished,
    EditFinding {
        track: String,
        blocking: bool,
        finding: serde_json::Value,
    },
    InvalidInput,
    ObservationUnavailable(String),
    InvalidReport,
    CommandError(ErrorReason),
    Referred(Referral),
    Stop(String),
    RequiredMissing(String),
    RequiredUnmeasured(String),
    Review(String),
}
#[derive(Debug)]
struct ObservationUnavailable {
    code: String,
    detail: String,
}

impl std::fmt::Display for ObservationUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{} ({})", self.detail, self.code)
    }
}
impl std::error::Error for ObservationUnavailable {}

pub(crate) fn observation_unavailable(code: &str, detail: impl ToString) -> std::io::Error {
    std::io::Error::other(ObservationUnavailable {
        code: code.into(),
        detail: detail.to_string(),
    })
}

pub(crate) fn observation_unavailable_reason(error: &std::io::Error) -> Option<String> {
    error
        .get_ref()?
        .downcast_ref::<ObservationUnavailable>()
        .map(|reason| reason.code.clone())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorReason {
    StaleInputs,
    InvalidReferral,
    InvalidEdit,
    BuildNotRun,
    BuildStopped,
    InvalidBuildOutput,
}
#[derive(Debug)]
pub enum WorkflowError<B> {
    StaleSnapshot,
    StaleBuildOutput,
    InvalidBuildOutput,
    InvalidBuildReferral,
    Decision(DecisionError),
    Build(B),
    BuildStopped(B),
}

impl<B> WorkflowError<B> {
    pub fn status(&self) -> Status {
        match self {
            Self::BuildStopped(_)
            | Self::StaleBuildOutput
            | Self::InvalidBuildOutput
            | Self::InvalidBuildReferral => Status::Incomplete,
            _ => Status::NotRun,
        }
    }
    pub fn reason(&self) -> ErrorReason {
        match self {
            Self::StaleSnapshot | Self::StaleBuildOutput => ErrorReason::StaleInputs,
            Self::InvalidBuildReferral => ErrorReason::InvalidReferral,
            Self::InvalidBuildOutput => ErrorReason::InvalidBuildOutput,
            Self::Decision(_) => ErrorReason::InvalidEdit,
            Self::Build(_) => ErrorReason::BuildNotRun,
            Self::BuildStopped(_) => ErrorReason::BuildStopped,
        }
    }
}

pub(crate) fn build_error<B>(failure: BuildFailure<B>) -> WorkflowError<B> {
    match failure {
        BuildFailure::NotRun(error) => WorkflowError::Build(error),
        BuildFailure::Stopped(error) => WorkflowError::BuildStopped(error),
    }
}

pub(crate) fn check_rendered_output<A, B>(
    current: &InputSnapshot,
    required_measurements: &BTreeMap<Id, Id>,
    output: BuildOutput<A>,
) -> Result<(Status, Vec<OutcomeReason>, A), WorkflowError<B>> {
    let mut reasons = Vec::new();
    let mut reported = BTreeSet::new();
    for result in &output.measurements {
        let context = result.context();
        if context.target().snapshot_id() != current.identity() {
            return Err(WorkflowError::StaleBuildOutput);
        }
        if !reported.insert(context.id())
            || required_measurements
                .get(context.id())
                .is_some_and(|check| check != context.check_id() || !context.required())
        {
            return Err(WorkflowError::InvalidBuildOutput);
        }
        if context.required() && matches!(result.state(), MeasurementState::Unmeasured { .. }) {
            reasons.push(OutcomeReason::RequiredUnmeasured(
                context.id().as_str().into(),
            ));
        }
        for finding in result.findings() {
            match finding.severity() {
                Severity::Stop => reasons.push(OutcomeReason::Stop(finding.id().as_str().into())),
                Severity::Review => {
                    reasons.push(OutcomeReason::Review(finding.id().as_str().into()))
                }
                Severity::Report => (),
            }
        }
    }
    reasons.extend(
        required_measurements
            .keys()
            .filter(|id| !reported.contains(id))
            .map(|id| OutcomeReason::RequiredMissing(id.as_str().into())),
    );
    let has_referrals = !output.referrals.is_empty();
    if !valid_referrals(&output.referrals, |id| {
        reasons
            .iter()
            .any(|reason| matches!(reason, OutcomeReason::Review(review) if review == id))
    }) {
        return Err(WorkflowError::InvalidBuildReferral);
    }
    reasons.extend(output.referrals.into_iter().map(OutcomeReason::Referred));
    let status = if has_referrals {
        Status::WaitingForUser
    } else if reasons.is_empty() {
        Status::Complete
    } else {
        Status::Incomplete
    };
    Ok((status, reasons, output.artifact))
}

fn valid_referrals(referrals: &[Referral], subject_exists: impl Fn(&str) -> bool) -> bool {
    let mut subjects = BTreeSet::new();
    referrals.iter().all(|referral| {
        let mut candidates = BTreeSet::new();
        subject_exists(referral.subject_id.as_str())
            && subjects.insert(&referral.subject_id)
            && !referral.reason.trim().is_empty()
            && referral.candidates.iter().all(|candidate| {
                !candidate.description.trim().is_empty() && candidates.insert(&candidate.id)
            })
            && candidates.contains(&referral.recommended)
    })
}

#[cfg(test)]
mod tests;
