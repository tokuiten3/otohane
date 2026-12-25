use crate::commands::util::InvalidResultExt;
use std::{collections::BTreeMap, io};

use serde::{Deserialize, Serialize};

use otohane_io::script::Script;
use otohane_plan::{
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    timeline::TimelineIr,
};

use super::{
    analysis::BoundCoverage,
    checks::CheckReceipt,
    line_coverage::{self, Status as CoverageStatus},
    se_program::InputDiagnostic,
};
use crate::workflow::OutcomeReason;

mod projection;
mod recommendations;

use projection::build_rows;
use recommendations::classify_reasons;

pub(super) const SCHEMA: &str = "otohane.acceptance-inspection.v1";
pub(super) const METHOD: &str = "source_takes_projected_through_final_ir";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum FinalVoice {
    Measured,
    Unmeasured,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum RowVoice {
    Covered,
    Partial,
    Mismatch,
    Missing,
    Uncertain,
    Unmeasured,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Recommendation {
    EditorFix,
    RepairCandidate,
    ResendOriginal,
    Rerecord,
    ProducerReview,
    ProductionDependency,
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Origin {
    Intake,
    Archive,
}

impl Origin {
    fn as_str(self) -> &'static str {
        match self {
            Self::Intake => "explicit_intake",
            Self::Archive => "editing_archive",
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct Binding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_snapshot_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_script_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit_intake_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_sample_rate: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_snapshot_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_script_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeline_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decisions_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub voice_pcm_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mix_pcm_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub render_source_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub program_sample_rate: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct ProjectedSpan {
    pub source_frames: [i64; 2],
    pub voice_frames: [i64; 2],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct TakeProjection {
    #[serde(flatten)]
    pub take: line_coverage::Take,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub projections: Vec<ProjectedSpan>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct InspectionRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_line_number: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_line_number: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub editing_line_id: Option<String>,
    #[serde(flatten)]
    pub line: line_coverage::LineIdentity,
    pub status: CoverageStatus,
    pub reason: String,
    pub takes: Vec<TakeProjection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adopted_source_frames: Option<[i64; 2]>,
    pub final_voice: RowVoice,
    pub observations: Vec<line_coverage::SegmentObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ctc: Option<line_coverage::CtcEvidence>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Finding {
    Line {
        #[serde(skip_serializing_if = "Option::is_none")]
        recording_line_number: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        editing_line_number: Option<usize>,
        #[serde(skip_serializing_if = "Option::is_none")]
        line_id: Option<String>,
        status: RowVoice,
        reason: String,
        recommendation: Recommendation,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        alternatives: Vec<String>,
    },
    Check {
        check: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        fingerprint: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        severity: Option<String>,
        reason: String,
        recommendation: Recommendation,
    },
    Build {
        reason: String,
        recommendation: Recommendation,
    },
    Diagnostic {
        code: String,
        cue_id: String,
        line: usize,
        label: String,
        reason: String,
        recommendation: Recommendation,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Inspection {
    pub schema: String,
    pub method: String,
    pub final_voice: FinalVoice,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub binding: Binding,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rows: Vec<InspectionRow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
}

fn coverage_binding(
    document: &line_coverage::Document,
    sha256: ContentHash,
    origin: Origin,
) -> Binding {
    Binding {
        coverage_sha256: Some(sha256.to_hex()),
        coverage_snapshot_sha256: Some(document.snapshot_sha256.clone()),
        coverage_script_sha256: Some(document.script_sha256.clone()),
        coverage_origin: Some(origin.as_str().into()),
        explicit_intake_sha256: (origin == Origin::Intake).then(|| sha256.to_hex()),
        source_sha256: Some(document.source_sha256.clone()),
        source_sample_rate: Some(document.sample_rate),
        ..Binding::default()
    }
}

pub(super) fn render_source(snapshot: &InputSnapshot) -> Option<ContentHash> {
    snapshot
        .audio(AudioRole::Processed)
        .or_else(|| snapshot.audio(AudioRole::Edit))
        .map(|identity| identity.sha256())
}

fn geometry_trusted(checks: &BTreeMap<String, CheckReceipt>) -> bool {
    checks.get("voice.geometry").is_some_and(|check| {
        check.state == "measured"
            && !check
                .findings
                .iter()
                .any(|finding| finding.severity == "stop")
    })
}

pub(crate) struct InspectionContext<'a> {
    pub coverage: Option<&'a BoundCoverage>,
    pub origin: Origin,
    pub script: Option<&'a Script>,
    pub snapshot: Option<&'a InputSnapshot>,
    pub reasons: &'a [OutcomeReason],
    pub diagnostics: &'a [InputDiagnostic],
}

pub(super) struct RenderEvidence<'a> {
    pub ir: &'a TimelineIr,
    pub checks: &'a BTreeMap<String, CheckReceipt>,
    pub decisions: ContentHash,
    pub timeline: ContentHash,
    pub editing_coverage: Option<&'a BoundCoverage>,
}

enum FinalEvidence<'a> {
    Rendered(RenderEvidence<'a>),
    Unmeasured(&'a str),
}

pub(super) fn measured(context: InspectionContext<'_>, render: RenderEvidence<'_>) -> Inspection {
    inspect(context, FinalEvidence::Rendered(render))
}

pub(crate) fn unmeasured(context: InspectionContext<'_>, reason: &str) -> Inspection {
    inspect(context, FinalEvidence::Unmeasured(reason))
}

fn inspect(context: InspectionContext<'_>, final_evidence: FinalEvidence<'_>) -> Inspection {
    let InspectionContext {
        coverage,
        origin,
        script,
        snapshot,
        reasons,
        diagnostics,
    } = context;
    let (render, trusted, mut reason) = match &final_evidence {
        FinalEvidence::Rendered(render) => {
            let trusted = geometry_trusted(render.checks);
            let reason = if !trusted {
                Some("voice_geometry_unmeasured")
            } else if coverage.is_none() {
                Some("line_coverage_unavailable")
            } else {
                None
            };
            (Some(render), trusted, reason)
        }
        FinalEvidence::Unmeasured(reason) => (None, false, Some(*reason)),
    };
    let ir = render.map(|render| render.ir);
    let checks = render.map(|render| render.checks);
    let editing = render
        .filter(|_| origin == Origin::Intake)
        .and_then(|render| render.editing_coverage)
        .map(|coverage| &coverage.document);
    let (rows, row_findings, mapped) = coverage.map_or_else(
        || (Vec::new(), Vec::new(), true),
        |coverage| build_rows(&coverage.document, origin, script, ir, trusted, editing),
    );
    let mut findings = classify_reasons(reasons, diagnostics, checks);
    findings.extend(row_findings);
    let mut binding = coverage
        .map(|coverage| coverage_binding(&coverage.document, coverage.sha256, origin))
        .unwrap_or_default();
    if let Some(snapshot) = snapshot {
        binding.editing_snapshot_sha256 = Some(snapshot.identity().to_hex());
        binding.editing_script_sha256 = Some(snapshot.script().to_hex());
        binding.render_source_sha256 = render_source(snapshot).map(|hash| hash.to_hex());
    }
    if let Some(render) = render {
        binding.timeline_sha256 = Some(render.timeline.to_hex());
        binding.decisions_sha256 = Some(render.decisions.to_hex());
        binding.voice_pcm_sha256 = render
            .checks
            .get("voice.geometry")
            .map(|check| check.pcm_sha256.clone());
        binding.mix_pcm_sha256 = render
            .checks
            .get("mix.geometry")
            .map(|check| check.pcm_sha256.clone());
        binding.program_sample_rate = Some(u64::from(render.ir.clock().rate().hz()));
    }
    if !mapped && (ir.is_none() || reason.is_none()) {
        findings.push(Finding::Build {
            reason: "editing_script_drift".into(),
            recommendation: Recommendation::ProducerReview,
        });
        reason.get_or_insert("editing_script_drift");
    }
    Inspection {
        schema: SCHEMA.into(),
        method: METHOD.into(),
        final_voice: if reason.is_some() {
            FinalVoice::Unmeasured
        } else {
            FinalVoice::Measured
        },
        reason: reason.map(str::to_owned),
        binding,
        rows,
        findings,
    }
}

pub(crate) fn command_unmeasured(reason: &str) -> Inspection {
    Inspection {
        schema: SCHEMA.into(),
        method: METHOD.into(),
        final_voice: FinalVoice::Unmeasured,
        reason: Some(reason.to_owned()),
        binding: Binding::default(),
        rows: Vec::new(),
        findings: vec![Finding::Build {
            reason: "production_dependency".into(),
            recommendation: Recommendation::ProductionDependency,
        }],
    }
}

pub(crate) fn intake_contract(
    existing: ContentHash,
    intake_sha: Option<ContentHash>,
) -> io::Result<ContentHash> {
    match intake_sha {
        Some(hash) => super::digest(
            &serde_json::to_vec(&(
                "otohane.intake-inspection.v1",
                existing.to_hex(),
                hash.to_hex(),
            ))
            .or_invalid()?,
        ),
        None => Ok(existing),
    }
}
