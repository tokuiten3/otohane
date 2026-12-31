use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use serde::{Deserialize, Serialize};

use otohane_io::observations::method_document;
use otohane_plan::{
    decisions::{Id, Severity},
    measurement::{Finding, MeasurementResult, MeasurementState, RenderScope},
};
use otohane_render::{
    cutcheck::{
        script::FINAL_ASR_CONTRACT,
        script_review::{ScriptReview, CHECK_ID as SCRIPT_REVIEW_CHECK},
        ALIGNMENT_CHECK,
    },
    physical_qc::{PeakEvent, PhysicalMetric},
    voice_build::VoiceMeasurements,
};

pub(super) use otohane_render::cutcheck::script::SCRIPT_MATCH_CHECK;
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum CheckState {
    Measured,
    Unmeasured,
    OutOfScope,
    NotApplicable,
    #[serde(untagged)]
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum PublishedSeverity {
    Known(Severity),
    Unknown(String),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckReceipt {
    pub(super) check_id: String,
    pub(super) target: String,
    pub(super) snapshot_sha256: String,
    pub(super) timeline_sha256: String,
    pub(super) pcm_sha256: String,
    pub(super) method: Value,
    pub(super) required: bool,
    pub(super) conditions: BTreeMap<String, String>,
    pub(super) state: CheckState,
    pub(super) reason: Option<String>,
    pub(super) value: Option<Value>,
    pub(super) findings: Vec<CheckFinding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct CheckFinding {
    pub(super) id: String,
    pub(super) fingerprint: String,
    pub(super) severity: PublishedSeverity,
    pub(super) reason: String,
}

impl CheckReceipt {
    pub(super) fn advisory(
        check_id: &str,
        target: String,
        snapshot_sha256: String,
        timeline_sha256: String,
        pcm_sha256: String,
        findings: Vec<CheckFinding>,
    ) -> Self {
        Self {
            check_id: check_id.into(),
            target,
            snapshot_sha256,
            timeline_sha256,
            pcm_sha256,
            method: json!({"check": check_id}),
            required: false,
            conditions: BTreeMap::new(),
            state: CheckState::Measured,
            reason: None,
            value: None,
            findings,
        }
    }
}

pub(super) fn final_asr_provider(checks: &BTreeMap<String, CheckReceipt>) -> Option<Value> {
    let conditions = &checks.get(SCRIPT_MATCH_CHECK)?.conditions;
    if conditions.get("contract")? != FINAL_ASR_CONTRACT {
        return None;
    }
    serde_json::from_str(conditions.get("provider")?).ok()
}

pub(super) fn required_names() -> [&'static str; 7] {
    [
        "mix.geometry",
        "voice.geometry",
        "mix.saturation",
        "mix.true_peak",
        ALIGNMENT_CHECK,
        otohane_render::cutcheck::ctc_boundary::ID,
        SCRIPT_REVIEW_CHECK,
    ]
}

pub(super) fn required_measurements(
    options: &super::VoicePassOptions<'_>,
) -> io::Result<BTreeSet<Id>> {
    required_names()
        .into_iter()
        .chain(options.script_match.is_some().then_some(SCRIPT_MATCH_CHECK))
        .map(|name| Id::parse(name.into()).map_err(invalid))
        .collect()
}

pub(super) fn erase<T>(result: &MeasurementResult<T>) -> io::Result<MeasurementResult<()>> {
    erase_with_findings(result, |_| true)
}

pub(super) fn erase_with_findings<T>(
    result: &MeasurementResult<T>,
    include: impl Fn(&Finding) -> bool,
) -> io::Result<MeasurementResult<()>> {
    let state = match result.state() {
        MeasurementState::Measured(_) => MeasurementState::Measured(()),
        MeasurementState::Unmeasured { reason } => MeasurementState::Unmeasured {
            reason: reason.clone(),
        },
        MeasurementState::NotApplicable { reason } => MeasurementState::NotApplicable {
            reason: reason.clone(),
        },
    };
    let findings = result
        .findings()
        .iter()
        .filter(|finding| include(finding))
        .cloned()
        .collect();
    MeasurementResult::new(result.context().clone(), state, findings).or_invalid()
}

pub(super) struct EditReviews {
    pub script: MeasurementResult<Vec<ScriptReview>>,
    pub notes: Vec<MeasurementResult<Value>>,
}

pub(super) fn review_edit(
    track: &otohane_io::work::PreparedTrack,
    archived: &super::analysis::LoadedAnalysis,
    resolved: &[otohane_plan::edit_v3::ResolvedSpan],
    program: &super::se_program::PlannedSe,
    gain: &super::work_gain::GainReceipt,
    qc: &VoiceMeasurements,
) -> io::Result<EditReviews> {
    let mut notes = super::se_program::check_plan(program, &qc.physical)?;
    notes.extend(super::work_gain::check_offset_boost(
        track.snapshot.source_binding().track_id().as_str(),
        gain,
        &qc.physical,
    )?);
    notes.push(
        otohane_render::cutcheck::ctc_boundary::measure(
            qc.cutcheck.context().target(),
            archived.analysis_id,
            track.snapshot.bundle().extent(),
            program
                .ir
                .items()
                .iter()
                .map(|item| item.voice().map(|clip| clip.source())),
            archived.peaks.as_deref(),
        )
        .or_invalid()?,
    );
    let reviews = super::script_review::measure(
        track,
        &archived.analysis,
        &program.ir,
        qc.cutcheck.context().target(),
        resolved,
    )?;
    Ok(EditReviews {
        script: reviews,
        notes,
    })
}

pub(super) fn check_receipts(
    qc: &VoiceMeasurements,
    reviews: &EditReviews,
) -> BTreeMap<String, CheckReceipt> {
    macro_rules! values {
        ($results:expr, $($field:ident $(.$get:ident())?),+ ) => {
            $results.iter().map(|r| receipt_with_value(r, |v| json!({
                $(stringify!($field): v.$field$(.$get())?),+
            })))
        }
    }
    qc.physical
        .iter()
        .map(|r| receipt_with_value(r, physical_value))
        .chain(values!(
            qc.seams,
            program_frame,
            before_db.value(),
            after_db.value(),
            step_db.value()
        ))
        .chain(qc.fade_choices.iter().map(receipt))
        .chain(qc.seam_gaps.iter().map(receipt))
        .chain([
            receipt(&qc.cutcheck_script),
            receipt(&reviews.script),
            receipt(&qc.cutcheck),
        ])
        .chain(values!(
            qc.attenuation,
            program_frame,
            attenuation_db.value()
        ))
        .chain(values!(
            qc.onsets,
            program_frame,
            source_cut_frame,
            floor_db.value(),
            sound_before_cut_frames
        ))
        .chain(qc.se_levels.iter().map(receipt))
        .chain(qc.dialogue_gaps.iter().map(receipt))
        .chain(reviews.notes.iter().map(receipt))
        .collect()
}

fn physical_value(metric: &PhysicalMetric) -> Value {
    let events = |events: &[PeakEvent]| {
        events
            .iter()
            .map(|event| {
                json!({
                    "start_frame": event.start_frame, "end_frame": event.end_frame,
                    "peak_frame": event.peak_frame, "peak_channel": event.peak_channel,
                    "peak_linear": event.peak_linear, "samples": event.samples,
                })
            })
            .collect::<Vec<_>>()
    };
    match metric {
        PhysicalMetric::Geometry {
            sample_rate,
            channels,
            frames,
        } => json!({
            "sample_rate": sample_rate,
            "channels": channels,
            "encoding": "pcm24",
            "frames": frames,
            "nonfinite_samples": 0,
            "invalid_pcm24_samples": 0,
        }),
        PhysicalMetric::Saturation {
            samples,
            sample_peak_dbfs,
            events: detected,
        } => json!({
            "samples": samples,
            "sample_peak_dbfs": sample_peak_dbfs.map(|peak| peak.value()),
            "events": events(detected),
        }),
        PhysicalMetric::TruePeak {
            linear_by_channel,
            events: detected,
        } => json!({
            "linear_by_channel": linear_by_channel.iter().map(|peak| peak.value()).collect::<Vec<_>>(),
            "events": events(detected),
        }),
    }
}

pub(super) fn receipt<T: Serialize>(result: &MeasurementResult<T>) -> (String, CheckReceipt) {
    receipt_with_value(result, |value| json!(value))
}

pub(super) fn se_target(id: &str) -> String {
    format!("se:{id}")
}

const SEAM_PREFIX: &str = "seam:";

pub(super) fn seam_index(scope: &str) -> Option<usize> {
    scope.strip_prefix(SEAM_PREFIX)?.parse().ok()
}

pub(super) fn target_name(scope: &RenderScope) -> String {
    match scope {
        RenderScope::Mix => "mix".into(),
        RenderScope::Voice => "voice".into(),
        RenderScope::Seam(index) => format!("{SEAM_PREFIX}{index}"),
        RenderScope::SePlacement(id) => se_target(id.as_str()),
    }
}

fn receipt_with_value<T>(
    result: &MeasurementResult<T>,
    value: impl FnOnce(&T) -> Value,
) -> (String, CheckReceipt) {
    let context = result.context();
    let target = context.target();
    let scope = target_name(target.scope());
    let (state, reason, value) = match result.state() {
        MeasurementState::Measured(metric) => (CheckState::Measured, None, Some(value(metric))),
        MeasurementState::Unmeasured { reason } => {
            (CheckState::Unmeasured, Some(reason.clone()), None)
        }
        MeasurementState::NotApplicable { reason }
            if context.check_id().as_str() == SCRIPT_MATCH_CHECK && !context.required() =>
        {
            (CheckState::OutOfScope, Some(reason.clone()), None)
        }
        MeasurementState::NotApplicable { reason } => {
            (CheckState::NotApplicable, Some(reason.clone()), None)
        }
    };
    let findings = result
        .findings()
        .iter()
        .map(|finding| CheckFinding {
            id: finding.id().as_str().into(),
            fingerprint: finding.fingerprint().to_hex(),
            severity: PublishedSeverity::Known(finding.severity()),
            reason: finding.reason().into(),
        })
        .collect();
    (
        context.id().as_str().into(),
        CheckReceipt {
            check_id: context.check_id().as_str().into(),
            target: scope,
            snapshot_sha256: target.snapshot_id().to_hex(),
            timeline_sha256: target.ir_hash().to_hex(),
            pcm_sha256: target.pcm_hash().to_hex(),
            method: method_document(context.method()),
            required: context.required(),
            conditions: {
                let mut conditions = context.conditions().clone();
                let capability = match (context.check_id().as_str(), &state, context.required()) {
                    (_, CheckState::OutOfScope, _) => "out_of_scope",
                    (SCRIPT_MATCH_CHECK, _, _) | (_, _, false) => "optional",
                    _ => "required",
                };
                conditions.insert("capability".into(), capability.into());
                conditions
            },
            state,
            reason,
            value,
            findings,
        },
    )
}

pub(super) fn mix_review<'a>(
    physical: &'a [otohane_render::physical_qc::PhysicalResult],
    review: &str,
    name: &str,
    parameters: BTreeMap<String, String>,
    contract: &'static str,
) -> io::Result<
    impl Fn(
            String,
            otohane_plan::decisions::Severity,
            String,
            Value,
        ) -> io::Result<MeasurementResult<Value>>
        + 'a,
> {
    use otohane_plan::{
        measurement::{FindingInput, MeasurementContext, MeasurementContextInput},
        observation::{MethodIdentity, MethodIdentityInput},
        snapshot::{ContentHash, VersionedContent},
    };
    let mix = physical
        .iter()
        .map(MeasurementResult::context)
        .find(|context| context.id().as_str() == "mix.geometry")
        .ok_or_else(|| invalid(format!("{review} has no measured mix identity")))?;
    let target = mix.target();
    let implementation = VersionedContent::contract(name, "v1").or_invalid()?;
    let method = MethodIdentity::new(MethodIdentityInput {
        parameters,
        parameters_hash: implementation.hash(),
        implementation,
        models: BTreeMap::new(),
        runtime: mix.method().runtime.clone(),
        provider: "otohane-cli".into(),
    })
    .or_invalid()?;
    Ok(move |id: String, severity, reason: String, value: Value| {
        let context = MeasurementContext::new(MeasurementContextInput {
            id: id.clone(),
            check_id: id.clone(),
            target: target.clone(),
            method: method.clone(),
            required: false,
            conditions: BTreeMap::from([("contract".into(), contract.into())]),
        })
        .or_invalid()?;
        let material = serde_json::to_vec(&(
            &id,
            &reason,
            &value,
            target.snapshot_id().to_hex(),
            target.ir_hash().to_hex(),
            target.pcm_hash().to_hex(),
            method.implementation.hash().to_hex(),
        ))
        .or_invalid()?;
        let finding = Finding::new(
            FindingInput {
                id,
                fingerprint: ContentHash::of(&material),
                severity,
                reason,
            },
            &context,
        )
        .or_invalid()?;
        MeasurementResult::new(context, MeasurementState::Measured(value), vec![finding])
            .or_invalid()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn regression_sealed_provider_preserves_final_asr_identity() {
        let provider = json!({"name":"cloud","options":{"locale":"ja"}});
        let receipt: CheckReceipt = serde_json::from_value(json!({
            "check_id": SCRIPT_MATCH_CHECK, "target": "voice", "snapshot_sha256": "a".repeat(64),
            "timeline_sha256": "b".repeat(64), "pcm_sha256": "c".repeat(64),
            "method": {}, "required": false, "state": "measured", "findings": [],
            "conditions": {"contract":FINAL_ASR_CONTRACT, "provider":provider.to_string()}
        }))
        .unwrap();
        let sealed =
            final_asr_provider(&BTreeMap::from([(SCRIPT_MATCH_CHECK.to_owned(), receipt)]))
                .unwrap();
        assert_eq!(
            serde_json::to_vec(&sealed).unwrap(),
            serde_json::to_vec(&provider).unwrap()
        );
        assert_eq!(
            serde_json::to_vec(&(required_names(), sealed, Some("offline"))).unwrap(),
            serde_json::to_vec(&(required_names(), provider, Some("offline"))).unwrap()
        );
    }

    #[test]
    fn published_seam_names_keep_numeric_aliases() {
        assert_eq!(seam_index(&target_name(&RenderScope::Seam(1))), Some(1));
        assert_eq!(seam_index("seam:01"), Some(1));
        assert_eq!(seam_index("seam:+1"), Some(1));
        assert_eq!(seam_index("seam-an-actor-001"), None);
        assert_eq!(seam_index("se:1"), None);
    }
}
