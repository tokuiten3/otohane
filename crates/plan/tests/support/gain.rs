use crate::{
    method,
    support::{self, hash, source},
};
use otohane_plan::{
    bundle::Channels, gain_plan::RetainedVoice, measurement::*, snapshot::InputSnapshot,
    time::Clock,
};
use std::collections::BTreeMap;
pub fn producer_in_work(
    work: &str,
    track: &str,
    loudness: Option<f64>,
    peak: f64,
) -> (InputSnapshot, MeasurementResult<RetainedVoice>) {
    let raw = support::binding(work, track, "edit", hash(1), source(), 1000);
    let snapshot = InputSnapshot::new(support::bound_input(raw, Channels::Stereo, None)).unwrap();
    let ir = support::voice_timeline(
        snapshot.bundle().clone(),
        Clock::new(1, source().rate()).unwrap(),
        &[("voice", 0, 50)],
    );
    let context = MeasurementContext::new(MeasurementContextInput {
        id: format!("measurement-{track}"),
        check_id: "retained-voice".into(),
        target: MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Voice)
            .unwrap(),
        method: method::method(&[]),
        required: true,
        conditions: BTreeMap::new(),
    })
    .unwrap();
    let state = match loudness {
        Some(loudness) => MeasurementState::Measured(RetainedVoice {
            integrated_lufs: FiniteValue::new(loudness).unwrap(),
            sample_peak_dbfs: FiniteValue::new(peak).unwrap(),
        }),
        None => MeasurementState::Unmeasured {
            reason: "meter has no valid windows".into(),
        },
    };
    (
        snapshot,
        MeasurementResult::new(context, state, vec![]).unwrap(),
    )
}
