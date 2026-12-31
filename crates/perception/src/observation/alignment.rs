use crate::{
    asr_alignment::{wildcard_index, STAR_LOGP},
    Error, Result,
};
use otohane_dsp::ctc::{forced_align, torch_mean_ranges, Emission, WindowOutcome};
use otohane_plan::{
    interval::SourceRange,
    observation::{
        CtcAlignment, CtcEmissions, CtcToken, MethodIdentity, MethodIdentityInput, Observation,
        ObservationAbsence, ObservationFailure, ObservationFailureKind, ObservationInput,
        ObservationKind, ObservationOrigin, ObservationProvenance, ObservationProvenanceInput,
        ObservationState, ObservationValue,
    },
    snapshot::{ContentHash, InputSnapshot, VersionedContent},
};
use sha2::{Digest, Sha256};

pub fn align_ctc(
    snapshot: &InputSnapshot,
    emission: &Observation,
    id: String,
    window: SourceRange,
    labels: &[&str],
) -> Result<Observation> {
    if emission.kind() != ObservationKind::CtcEmissions
        || emission.snapshot_id() != snapshot.identity()
        || !emission.subject().range.contains(window)?
    {
        return Err(Error::value(
            "CTC input does not bind this snapshot and window",
        ));
    }
    let mut subject = emission.subject().clone();
    subject.range = window;
    let (method, origin, provenance, state) = match emission.ctc_emissions() {
        Some(value) => (
            Some(alignment_method(emission, window, labels)?),
            Some(ObservationOrigin::Live),
            Some(alignment_provenance(emission)?),
            align_window(value, window, labels)?,
        ),
        None => (
            None,
            None,
            None,
            ObservationState::NotObserved {
                requested: ObservationKind::CtcAlignment,
                reason: ObservationAbsence::NotApplicable {
                    reason: "CTC emission was unavailable".into(),
                },
            },
        ),
    };
    Observation::new(
        ObservationInput {
            id,
            snapshot_id: snapshot.identity(),
            subject,
            method,
            origin,
            state,
            provenance,
        },
        snapshot,
    )
    .map_err(Error::from)
}

fn align_window(
    value: &CtcEmissions,
    window: SourceRange,
    labels: &[&str],
) -> Result<ObservationState<ObservationValue>> {
    let star = wildcard_index(&value.labels);
    let target: Vec<usize> = labels
        .iter()
        .map(|label| {
            value
                .labels
                .iter()
                .position(|v| v == label)
                .or_else(|| (*label == "*").then_some(star))
                .filter(|&i| i != value.blank_index)
                .ok_or_else(|| Error::value(format!("invalid CTC target label: {label}")))
        })
        .collect::<Result<_>>()?;
    if target.is_empty() {
        return Err(Error::value("CTC target is empty"));
    }
    let start = value
        .frames
        .partition_point(|f| f.range.start().value() < window.start().value());
    let end = value
        .frames
        .partition_point(|f| f.range.end().value() <= window.end().value());
    let frames = if end > start {
        &value.frames[start..end]
    } else {
        &[]
    };
    if frames.is_empty()
        || frames
            .windows(2)
            .any(|pair| pair[0].range.end() != pair[1].range.start())
    {
        return Ok(infeasible(
            "CTC window does not contain contiguous complete emission frames",
        ));
    }
    let rows: Vec<_> = frames
        .iter()
        .flat_map(|f| f.log_probs.iter().map(|&p| p as f32))
        .collect();
    let window = Emission {
        log_probs: &rows,
        classes: value.labels.len(),
        frames: frames.len(),
        blank: value.blank_index,
        star,
        star_logp: STAR_LOGP,
    };
    let aligned = match forced_align(&window, &target).map_err(Error::value)? {
        WindowOutcome::Infeasible(reason) => return Ok(infeasible(reason)),
        WindowOutcome::Aligned(aligned) => aligned,
    };
    let mut tokens = Vec::with_capacity(labels.len());
    for (&label, span) in labels.iter().zip(&aligned.spans) {
        let probability =
            torch_mean_ranges(&aligned.scores, std::slice::from_ref(span)).map_err(Error::value)?;
        if probability == 0.0 {
            return Ok(infeasible("CTC token has no nonzero probability evidence"));
        }
        tokens.push(CtcToken {
            label: label.to_owned(),
            range: SourceRange::new(
                frames[span.start].range.start(),
                frames[span.end - 1].range.end(),
            )?,
            log_probability: probability.ln(),
        });
    }
    Ok(ObservationState::Observed(ObservationValue::CtcAlignment(
        CtcAlignment { tokens },
    )))
}

fn infeasible(reason: impl Into<String>) -> ObservationState<ObservationValue> {
    ObservationState::Failed {
        requested: ObservationKind::CtcAlignment,
        failure: ObservationFailure {
            kind: ObservationFailureKind::ExecutionFailed,
            code: "AlignmentInfeasible".into(),
            reason: reason.into(),
        },
    }
}

fn alignment_provenance(emission: &Observation) -> Result<ObservationProvenance> {
    let parent = emission.provenance();
    let environment = parent
        .into_iter()
        .flat_map(|record| &record.environment)
        .map(|(key, value)| (format!("emission.{key}"), value.clone()))
        .collect();
    let outputs: std::collections::BTreeMap<_, _> = parent
        .into_iter()
        .flat_map(|record| &record.output_hashes)
        .map(|(key, value)| (key, value.to_hex()))
        .collect();
    let raw = serde_json::json!({
        "emission_id": emission.id().as_str(),
        "emission_output_hashes": outputs,
        "emission_raw_identity": parent.and_then(ObservationProvenance::raw_identity),
    });
    ObservationProvenance::new(ObservationProvenanceInput {
        environment,
        output_hashes: std::collections::BTreeMap::new(),
        raw_identity: Some(raw.to_string()),
    })
    .map_err(Error::from)
}

fn alignment_method(
    emission: &Observation,
    window: SourceRange,
    labels: &[&str],
) -> Result<MethodIdentity> {
    let parent = emission.method().expect("observed CTC has a method");
    let mut parameters = parent.parameters.clone();
    parameters.extend([
        (
            "emission_implementation".into(),
            parent.implementation.hash().to_hex(),
        ),
        (
            "emission_parameters".into(),
            parent.parameters_hash.to_hex(),
        ),
        (
            "alignment_window".into(),
            format!("{}..{}", window.start().value(), window.end().value()),
        ),
        ("alignment_labels".into(), serde_json::to_string(labels)?),
        ("alignment_star_logp".into(), STAR_LOGP.to_string()),
    ]);
    let parameters_json = serde_json::to_vec(&parameters)?;
    let parameters_hash = ContentHash::from(<[u8; 32]>::from(Sha256::digest(parameters_json)));
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::contract("native-ctc-alignment", "v1")?,
        parameters_hash,
        parameters,
        models: parent.models.clone(),
        runtime: VersionedContent::contract("native", &platform)?,
        provider: "otohane-dsp".into(),
    })
    .map_err(Error::from)
}
