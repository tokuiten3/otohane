use super::asr_fixture::{emission_fixture, fixture, replay_store};
use super::scene::hash;
use otohane_perception::observation;
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{
    MethodIdentity, MethodIdentityInput, ObservationOrigin, ObservationState, ObservationValue,
};
use serde_json::json;

#[test]
fn ctc_emission_replay_restores_exact_frames_and_first_provenance() {
    let (snapshot, binding, asr_method) = fixture();
    let (method, raw) = emission_fixture(&asr_method, -1.25);
    let observe = |raw: &observation::RawEmissions| {
        observation::live_ctc_emissions(&snapshot, &binding, &method, raw)
    };
    let (_temp, store) = replay_store();
    let key = observation::ctc_replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    assert_ne!(
        Some(key),
        observation::replay_key(&snapshot, &binding, &asr_method).unwrap()
    );
    assert!(
        observation::load_ctc_replay(&store, &snapshot, &binding, &method)
            .unwrap()
            .is_none()
    );
    let first = observe(&raw).unwrap();
    assert_eq!(
        observation::publish_ctc_replay(&store, &snapshot, &binding, &first, &raw).unwrap(),
        Some(key)
    );

    let mut retry = raw.clone();
    retry.worker_identity["torch_build_digest"] = json!("different environment");
    let second = observe(&retry).unwrap();
    assert_ne!(first.provenance(), second.provenance());
    assert_eq!(
        observation::publish_ctc_replay(&store, &snapshot, &binding, &second, &retry).unwrap(),
        Some(key)
    );

    let (_, changed) = emission_fixture(&asr_method, -2.5);
    let different = observe(&changed).unwrap();
    assert_eq!(
        observation::publish_ctc_replay(&store, &snapshot, &binding, &different, &changed)
            .unwrap_err()
            .kind,
        otohane_perception::ErrorKind::ReplayResultChanged
    );

    let (restored, restored_raw) =
        observation::load_ctc_replay(&store, &snapshot, &binding, &method)
            .unwrap()
            .unwrap();
    assert_eq!(
        restored.origin(),
        Some(ObservationOrigin::Replay { cache_key: key })
    );
    assert_eq!(restored.provenance(), first.provenance());
    assert_eq!(restored.state(), first.state());
    assert_eq!(restored_raw.rows, raw.rows);
    let payload = store.restore(&key.to_hex()).unwrap().unwrap();
    let header = payload.split(|&byte| byte == b'\n').next().unwrap();
    let header: serde_json::Value = serde_json::from_slice(header).unwrap();
    assert_eq!(header["key"], key.to_hex());
    assert_eq!(header["emission"]["model_sha256"], "2".repeat(64));
    assert_eq!(header["emission"]["source_sha256"], "a".repeat(64));
    assert!(
        matches!(restored.state(), ObservationState::Observed(ObservationValue::CtcEmissions(value))
        if value.frames[0].log_probs == [-1.25, f64::NEG_INFINITY] && value.frames[0].range.end().value() == 960)
    );

    retry.worker_identity["device"] = json!("cuda:0");
    assert!(observe(&retry)
        .unwrap_err()
        .message
        .contains("conditions mismatch"));
    let mut parameters = method.parameters.clone();
    parameters.insert(
        otohane_perception::conditions::CTC_CONDITION_PARAMETER.into(),
        otohane_perception::conditions::ctc_conditions_from_worker(&retry.worker_identity, 16000)
            .unwrap()
            .to_string(),
    );
    let cuda = MethodIdentity::new(MethodIdentityInput {
        parameters,
        ..(*method).clone()
    })
    .unwrap();
    assert_ne!(
        Some(key),
        observation::ctc_replay_key(&snapshot, &binding, &cuda).unwrap()
    );
    assert!(
        observation::load_ctc_replay(&store, &snapshot, &binding, &cuda)
            .unwrap()
            .is_none()
    );
    retry = raw;
    retry.rows[0][0] = -9.0;
    assert!(observe(&retry)
        .unwrap_err()
        .message
        .contains("matrix digest mismatch"));
}

#[test]
fn native_alignment_preserves_emission_coordinates_across_acquisitions() {
    use otohane_plan::observation::{
        CtcEmissions, CtcFrame, Observation, ObservationInput, ASR_MIN_CTC_SCORE,
    };

    let (snapshot, binding, method) = fixture();
    let clock = binding.subject.range.clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let rows = [
        [-6.0, -0.01, -7.0, -8.0],
        [-6.0, -0.02, -7.0, -8.0],
        [-0.001, -7.0, -7.0, -8.0],
        [-6.0, -7.0, -0.02, -8.0],
        [-6.0, -7.0, -0.01, -8.0],
    ];
    let mut first = None;
    for (width, origin) in [
        (3, ObservationOrigin::Live),
        (
            3,
            ObservationOrigin::Replay {
                cache_key: hash('f'),
            },
        ),
        (
            4,
            ObservationOrigin::Replay {
                cache_key: hash('e'),
            },
        ),
    ] {
        let payload = ObservationValue::CtcEmissions(CtcEmissions {
            labels: ["-", "a", "b", "*"][..width]
                .iter()
                .map(|label| (*label).to_owned())
                .collect(),
            blank_index: 0,
            frames: rows
                .iter()
                .enumerate()
                .map(|(i, row)| CtcFrame {
                    range: range(i as i64 * 10, (i as i64 + 1) * 10),
                    log_probs: row[..width].to_vec(),
                })
                .collect(),
        });
        let emission = Observation::new(
            ObservationInput {
                acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                    method: method.clone(),
                    origin,
                    provenance: None,
                }),
                id: "ctc-emission".into(),
                snapshot_id: snapshot.identity(),
                subject: binding.subject.clone(),
                state: ObservationState::Observed(payload),
            },
            &snapshot,
        )
        .unwrap();
        let aligned = observation::align_ctc(
            &snapshot,
            &emission,
            "aligned".into(),
            range(0, 50),
            &["a", "b"],
        )
        .unwrap();
        let ObservationState::Observed(ObservationValue::CtcAlignment(result)) = aligned.state()
        else {
            panic!("expected native alignment, found {:?}", aligned.state());
        };
        assert_eq!(result.tokens[0].range, range(0, 20));
        assert_eq!(result.tokens[1].range, range(30, 50));
        assert_eq!(result.tokens[0].label, "a");
        assert_eq!(result.tokens[1].label, "b");
        assert!(aligned
            .provenance()
            .unwrap()
            .raw_identity()
            .unwrap()
            .contains("ctc-emission"));
        if let Some(baseline) = &first {
            assert_eq!(baseline, &aligned);
        } else {
            first = Some(aligned);
        }
        let failed = observation::align_ctc(
            &snapshot,
            &emission,
            "failed".into(),
            range(0, 10),
            &["a", "b"],
        )
        .unwrap();
        assert!(
            matches!(failed.state(), ObservationState::Failed { failure, .. } if failure.code == "AlignmentInfeasible")
        );
        let missed = observation::check_line_reading(
            &snapshot,
            &emission,
            "line-check-miss".into(),
            range(20, 50),
            &["a"],
        )
        .unwrap();
        assert!(matches!(
            missed.alignment.state(),
            ObservationState::Observed(ObservationValue::CtcAlignment(_))
        ));
        assert!(missed.matched.is_none());
        let checked = observation::check_line_reading(
            &snapshot,
            &emission,
            "line-check".into(),
            range(0, 50),
            &["a", "b"],
        )
        .unwrap();
        let matched = checked.matched.expect("supported line reading");
        assert_eq!(matched.range, range(10, 40));
        assert_eq!((matched.supported_tokens, matched.total_tokens), (2, 2));
    }
    let mixed = ObservationValue::CtcEmissions(CtcEmissions {
        labels: ["-", "a", "b", "c", "d", "*"].map(str::to_owned).to_vec(),
        blank_index: 0,
        frames: (0..8)
            .map(|i| {
                let start = i as i64 * 10;
                let row = match i {
                    0 | 6 | 7 => [-9.0, -9.0, -9.0, -9.0, -9.0, -0.01],
                    1 => [-9.0, -0.01, -9.0, -9.0, -9.0, -9.0],
                    2 => [-9.0, -0.02, -9.0, -9.0, -9.0, -9.0],
                    _ => [-9.0, -9.0, -9.0, -9.0, -9.0, -9.0],
                };
                CtcFrame {
                    range: range(start, start + 10),
                    log_probs: row.to_vec(),
                }
            })
            .collect(),
    });
    let emission = Observation::new(
        ObservationInput {
            acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                method: method.clone(),
                origin: ObservationOrigin::Live,
                provenance: None,
            }),
            id: "ctc-emission-mixed".into(),
            snapshot_id: snapshot.identity(),
            subject: binding.subject.clone(),
            state: ObservationState::Observed(mixed),
        },
        &snapshot,
    )
    .unwrap();
    let checked = observation::check_line_reading(
        &snapshot,
        &emission,
        "line-check-mixed".into(),
        range(0, 80),
        &["a", "b", "c", "d"],
    )
    .unwrap();
    let ObservationState::Observed(ObservationValue::CtcAlignment(aligned)) =
        checked.alignment.state()
    else {
        panic!(
            "expected native alignment, found {:?}",
            checked.alignment.state()
        );
    };
    let ObservationState::Observed(ObservationValue::CtcEmissions(emissions)) = emission.state()
    else {
        panic!("fixture has another shape")
    };
    let (mut count, mut sum, mut supported) = (0usize, 0.0, 0usize);
    for token in aligned.tokens.iter().filter(|t| t.label != "*") {
        let begin = emissions
            .frames
            .partition_point(|f| f.range.start().value() < token.range.start().value());
        let end = emissions
            .frames
            .partition_point(|f| f.range.end().value() <= token.range.end().value());
        let n = end - begin;
        count += n;
        let probability = token.log_probability.exp();
        sum += n as f64 * probability;
        supported += usize::from(probability >= ASR_MIN_CTC_SCORE);
    }
    assert!(sum / count as f64 >= ASR_MIN_CTC_SCORE);
    assert_eq!(supported, 1);
    assert!(checked.matched.is_none());
    println!("native CTC: live and replay both located a at 0..20 and b at 30..50, insufficient frames were reported");
}
