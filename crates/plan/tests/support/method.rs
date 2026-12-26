#![allow(
    dead_code,
    reason = "Integration tests use different subsets of these helpers"
)]
use otohane_plan::{
    observation::{MethodIdentity, MethodIdentityInput},
    snapshot::{ContentHash, VersionedContent},
};
use std::collections::BTreeMap;
pub fn method(parameters: &[(&str, &str)]) -> MethodIdentity {
    let hash = ContentHash::parse_hex(&"aa".repeat(32)).unwrap();
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::new("synthetic-meter".into(), "v1".into(), hash).unwrap(),
        parameters: parameters
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect(),
        parameters_hash: hash,
        models: BTreeMap::new(),
        runtime: VersionedContent::new("synthetic-runtime".into(), "v1".into(), hash).unwrap(),
        provider: "synthetic".into(),
    })
    .unwrap()
}

pub fn observation(
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    id: &str,
    range: otohane_plan::interval::SourceRange,
    state: otohane_plan::observation::ObservationState<otohane_plan::observation::ObservationValue>,
    origin: otohane_plan::observation::ObservationOrigin,
    parameters: &[(&str, &str)],
) -> otohane_plan::observation::Observation {
    use otohane_plan::observation::{
        Observation, ObservationInput, ObservationState, ObservationSubject,
    };
    let attempted = !matches!(state, ObservationState::NotObserved { .. });
    Observation::new(
        ObservationInput {
            id: id.into(),
            snapshot_id: snapshot.identity(),
            subject: ObservationSubject {
                role: otohane_plan::snapshot::AudioRole::Edit,
                media_id: Some(snapshot.bundle().edit().id().clone()),
                range,
            },
            method: attempted.then(|| method(parameters)),
            origin: attempted.then_some(origin),
            provenance: None,
            state,
        },
        snapshot,
    )
    .unwrap()
}
