use super::{bind, plan_error, Attempt, Binding};
use crate::{
    asr_alignment::{wildcard_index, STAR_LOGP},
    Error, Result,
};
use otohane_dsp::ctc::{ctc_forced_align, torch_mean_ranges, WindowOutcome};
use otohane_plan::{
    interval::SourceRange,
    observation::{
        CtcAlignment, CtcToken, MethodIdentity, MethodIdentityInput, Observation,
        ObservationFailureKind, ObservationKind, ObservationOrigin, ObservationProvenance,
        ObservationProvenanceInput, ObservationState, ObservationValue,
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
        || !emission
            .subject()
            .range
            .contains(window)
            .map_err(plan_error)?
    {
        return Err(Error::value(
            "CTC input does not bind this snapshot and window",
        ));
    }
    let mut subject = emission.subject().clone();
    subject.range = window;
    let binding = Binding {
        id,
        snapshot_id: snapshot.identity(),
        subject,
    };
    let ObservationState::Observed(ObservationValue::CtcEmissions(value)) = emission.state() else {
        return bind(
            snapshot,
            binding,
            ObservationKind::CtcAlignment,
            Attempt::NotApplicable("CTC emission was unavailable".into()),
            None,
        );
    };
    let star = wildcard_index(&value.labels);
    let target: Vec<i32> = labels
        .iter()
        .map(|label| {
            let index = value
                .labels
                .iter()
                .position(|v| v == label)
                .or_else(|| (*label == "*").then_some(star))
                .filter(|&i| i != value.blank_index)
                .ok_or_else(|| Error::value(format!("invalid CTC target label: {label}")))?;
            i32::try_from(index).map_err(|_| Error::value("CTC class index exceeds i32"))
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
    let method = alignment_method(emission, window, labels)?;
    let provenance = alignment_provenance(emission)?;
    let attempt = if frames.is_empty()
        || frames
            .windows(2)
            .any(|pair| pair[0].range.end() != pair[1].range.start())
    {
        infeasible(
            method,
            "CTC window does not contain contiguous complete emission frames",
        )
    } else {
        let rows: Vec<_> = frames
            .iter()
            .flat_map(|f| f.log_probs.iter().map(|&p| p as f32))
            .collect();
        let mut outcome = ctc_forced_align(
            &rows,
            value.labels.len(),
            frames.len(),
            &[(0, frames.len(), target.clone())],
            value.blank_index,
            star,
            STAR_LOGP,
            1,
        )
        .map_err(Error::value)?;
        match outcome.pop().expect("one CTC job") {
            WindowOutcome::Infeasible(reason) => infeasible(method, reason),
            WindowOutcome::Aligned(aligned) if aligned.tokens != target => {
                infeasible(method, "CTC path does not cover the requested target")
            }
            WindowOutcome::Aligned(aligned) => {
                let mut tokens = Vec::with_capacity(aligned.tokens.len());
                for (&label, &[begin, end]) in labels.iter().zip(aligned.spans.as_chunks::<2>().0) {
                    let (begin, end) = (begin as usize, end as usize);
                    let probability = torch_mean_ranges(&aligned.scores, &[(begin, end)])
                        .map_err(Error::value)?;
                    if probability == 0.0 {
                        return bind(
                            snapshot,
                            binding,
                            ObservationKind::CtcAlignment,
                            infeasible(method, "CTC token has no nonzero probability evidence"),
                            Some(provenance),
                        );
                    }
                    tokens.push(CtcToken {
                        label: label.to_owned(),
                        range: SourceRange::new(
                            frames[begin].range.start(),
                            frames[end - 1].range.end(),
                        )
                        .map_err(plan_error)?,
                        log_probability: probability.ln(),
                    });
                }
                Attempt::Succeeded {
                    method,
                    origin: ObservationOrigin::Live,
                    payload: ObservationValue::CtcAlignment(CtcAlignment { tokens }),
                }
            }
        }
    };
    bind(
        snapshot,
        binding,
        ObservationKind::CtcAlignment,
        attempt,
        Some(provenance),
    )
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
    .map_err(plan_error)
}

fn infeasible(method: MethodIdentity, reason: impl Into<String>) -> Attempt<ObservationValue> {
    Attempt::Failed {
        method,
        kind: ObservationFailureKind::ExecutionFailed,
        origin: ObservationOrigin::Live,
        code: "AlignmentInfeasible".into(),
        reason: reason.into(),
    }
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
        (
            "alignment_labels".into(),
            serde_json::to_string(labels).map_err(|err| Error::value(err.to_string()))?,
        ),
        ("alignment_star_logp".into(), STAR_LOGP.to_string()),
    ]);
    let parameters_json =
        serde_json::to_vec(&parameters).map_err(|err| Error::value(err.to_string()))?;
    let parameters_hash = ContentHash::from(<[u8; 32]>::from(Sha256::digest(parameters_json)));
    let platform = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::contract("native-ctc-alignment", "v1")
            .map_err(plan_error)?,
        parameters_hash,
        parameters,
        models: parent.models.clone(),
        runtime: VersionedContent::contract("native", &platform).map_err(plan_error)?,
        provider: "otohane-dsp".into(),
    })
    .map_err(plan_error)
}
