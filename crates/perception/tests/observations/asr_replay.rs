use super::asr_fixture::{
    align_fixture, aligned, document, fixture, preparation, raw_document, replay_store,
};
use super::scene::hash;
use otohane_perception::asr_alignment::{
    align_asr_windows, split_transcript_windows, RawTranscript,
};
use otohane_perception::cloud_asr::CONDITION_PARAMETER;
use otohane_perception::g2p::Morpheme;
use otohane_perception::observation::{self, live_asr};
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{
    MethodIdentity, MethodIdentityInput, ModelIdentity, ObservationOrigin, ObservationState,
    ObservationValue,
};
use otohane_plan::snapshot::{AudioRole, InputSnapshot, InputSnapshotInput, VersionedContent};
use serde_json::{json, Value};
use std::collections::BTreeMap;

#[test]
fn routes_preserve_same_raw_observation_and_states() {
    let (snapshot, binding, method) = fixture();
    let doc = document();
    let raw = raw_document(&doc);
    let local_input = RawTranscript::from_document(
        serde_json::from_slice(&serde_json::to_vec(&raw).unwrap()).unwrap(),
    )
    .unwrap();
    let server = json!({"blob_sha256":"a".repeat(64),"document":raw});
    let server_input = RawTranscript::from_document(server["document"].clone()).unwrap();
    let local_doc = align_fixture(&local_input, &doc, hash('a'));
    let server_doc = align_fixture(&server_input, &doc, hash('a'));
    assert_eq!(local_doc.as_value(), server_doc.as_value());
    assert!(
        RawTranscript::from_document(json!({"units":[{"position_verified":true}],
        "schema":otohane_perception::cloud_asr::ALIGNED_SCHEMA}))
        .is_err()
    );
    let local = live_asr(&snapshot, &binding, &method, &local_doc).unwrap();
    let online = live_asr(&snapshot, &binding, &method, &server_doc).unwrap();
    let (_temp, store) = replay_store();
    let key = observation::publish_replay(&store, &snapshot, &binding, &local, &local_doc)
        .unwrap()
        .unwrap();
    let replay = observation::load_replay(&store, &snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    assert_eq!(local, online);
    assert_eq!(online.state(), replay.state());
    assert_eq!(local.provenance(), replay.provenance());
    assert_eq!(
        local.provenance().unwrap().output_hashes["emission_sha256"],
        hash('5')
    );
    assert_eq!(
        local.provenance().unwrap().environment["aligner.ctc_threads"],
        "1"
    );
    assert_eq!(
        replay.origin(),
        Some(ObservationOrigin::Replay { cache_key: key })
    );
    assert_eq!(local.method(), Some(&method));
    assert_eq!(local.snapshot_id(), snapshot.identity());
    let mut empty = doc.clone();
    empty["transcript_windows"][0]["text"] = json!("");
    let got = live_asr(&snapshot, &binding, &method, &aligned(&empty, hash('a'))).unwrap();
    assert!(
        matches!(got.state(),ObservationState::Observed(ObservationValue::Asr(v)) if v.segments.is_empty() && v.unplaced_ranges.as_ref().unwrap().spans().is_empty())
    );
    assert!(live_asr(&snapshot, &binding, &method, &aligned(&doc, hash('f'))).is_err());
    let mut unverified = doc.clone();
    unverified["test_pronunciation"] = json!("ア");
    let result = live_asr(
        &snapshot,
        &binding,
        &method,
        &aligned(&unverified, hash('a')),
    )
    .unwrap();
    assert!(
        matches!(result.state(), ObservationState::Observed(ObservationValue::Asr(v)) if v.segments[0].position == otohane_plan::observation::AsrPositionEvidence::Unverified && v.unaligned[0].text == "声と未整列" && v.unaligned[0].window.end().value() == 1000 && v.unplaced_ranges.as_ref().unwrap().spans() == v.coverage.spans())
    );
}

#[test]
fn alignment_places_units_or_explains_the_rejected_window() {
    let doc = document();
    for (duration, frames, romanization, expected, reason) in [
        (2.0, 100, "a", Some((3307, 6836)), None),
        (0.1, 3, "aa", None, Some("targets length")),
        (2.0, 3, "a", None, Some("no_emission_coverage")),
        (2.0, 100, "", None, Some("no_tokens")),
    ] {
        let source_frames = (duration * 11_025.0) as i64;
        let samples = (duration * 16_000.0) as u64;
        let mut value = raw_document(&doc);
        let mut preparation = preparation(source_frames as u64, samples);
        preparation["source_sample_rate"] = json!(11025);
        value["preparation"] = preparation;
        value["source_frames"] = json!(source_frames);
        value["source_sample_rate"] = json!(11025);
        value["audio_prep"]["samples_16k"] = json!(samples);
        value["windows"] =
            json!([{"window":0, "start_sample":0,"end_sample":samples,"text":"声x"}]);
        let raw = RawTranscript::from_document(value).unwrap();
        let units = split_transcript_windows(&raw).unwrap();
        let mut rows = vec![vec![0.0, -20.0, f32::NEG_INFINITY]; frames];
        if frames > 21 && !romanization.is_empty() {
            rows[19][0] = f32::NEG_INFINITY;
            rows[20] = vec![f32::NEG_INFINITY, -20.0, 0.0];
            rows[21][0] = f32::NEG_INFINITY;
        }
        let emission = observation::RawEmissions {
            schema: otohane_perception::observation::EMISSION_SCHEMA.into(),
            labels: vec!["-".into(), "*".into(), "a".into()],
            blank_index: 0,
            rows,
            matrix_sha256: hash('5'),
            model_sha256: hash('2'),
            source_sha256: hash('a'),
            sample_rate: 11025,
            source_frames,
            stride: 320,
            model_sample_rate: 16000,
            worker_identity: doc["identity"]["aligner"]["emission"].clone(),
        };
        let readings = BTreeMap::from([(
            "声x".into(),
            vec![
                Morpheme {
                    start: 0,
                    end: 1,
                    text: "声".into(),
                    pronunciation: "".into(),
                    romanization: romanization.into(),
                    phones: Vec::new(),
                },
                Morpheme {
                    start: 1,
                    end: 2,
                    text: "x".into(),
                    pronunciation: "".into(),
                    romanization: "".into(),
                    phones: Vec::new(),
                },
            ],
        )]);
        let got = align_asr_windows(
            &raw,
            &units,
            &emission,
            &readings,
            &doc["identity"]["aligner"]["g2p"],
        )
        .unwrap();
        let got = got.as_value();
        if let Some((start, end)) = expected {
            assert_eq!(got["units"][0]["start_frame"], start);
            assert_eq!(got["units"][0]["end_frame"], end);
            assert_eq!(got["units"][0]["flags"], json!(["unmodelled_chars"]));
            assert_eq!(got["unplaced_ranges"], json!([]));
        } else {
            assert_eq!(got["units"], json!([]));
            assert_eq!(got["unplaced_ranges"], json!([[0, source_frames]]));
            assert!(got["unplaced_units"][0]["reason"]
                .as_str()
                .unwrap()
                .contains(reason.unwrap()));
        }
    }
}

#[test]
fn multi_window_alignment_preserves_flags_rejections_and_document_bytes() {
    let mut doc = raw_document(&document());
    doc["source_frames"] = json!(120 * 48_000);
    doc["preparation"] = preparation(120 * 48_000, 120 * 16_000);
    doc["audio_prep"]["samples_16k"] = json!(120 * 16_000);
    let intervals = [
        (0, 20, "あ。空"),
        (20, 60, ""),
        (60, 70, "い"),
        (70, 120, "う"),
    ];
    let ranges = |rate: usize| intervals.map(|(a, b, _)| [a * rate, b * rate]);
    doc["preparation"]["windows_16k"] = json!(ranges(16_000));
    doc["preparation"]["windows_source"] = json!(ranges(48_000));
    doc["windows"] = Value::Array(intervals.into_iter().enumerate().map(|(window,(a,b,text))| json!({"window":window,"start_sample":a*16_000,"end_sample":b*16_000,"text":text})).collect());
    let raw = RawTranscript::from_document(doc).unwrap();
    let units = split_transcript_windows(&raw).unwrap();
    let mut rows = vec![vec![0.0, -20.0]; 700];
    rows[80] = vec![-20.0, -2.0];
    let emission = observation::RawEmissions {
        schema: observation::EMISSION_SCHEMA.into(),
        labels: vec!["-".into(), "a".into()],
        blank_index: 0,
        rows,
        matrix_sha256: hash('5'),
        model_sha256: hash('2'),
        source_sha256: hash('a'),
        sample_rate: 48000,
        source_frames: 120 * 48_000,
        stride: 1600,
        model_sample_rate: 16000,
        worker_identity: json!({}),
    };
    let readings = units
        .iter()
        .map(|unit| {
            let text = unit.text();
            let tokens = match text {
                "い" => 160,
                "空" => 0,
                _ => 1,
            };
            (
                text.to_owned(),
                vec![Morpheme {
                    start: 0,
                    end: text.chars().count(),
                    text: text.into(),
                    pronunciation: "アイウエオ".into(),
                    romanization: "a".repeat(tokens),
                    phones: Vec::new(),
                }],
            )
        })
        .collect();
    let aligned = align_asr_windows(&raw, &units, &emission, &readings, &json!({})).unwrap();
    let value = aligned.as_value();
    assert_eq!(value["units"][0]["flags"], json!(["low_score", "squeezed"]));
    assert_eq!(value["align_stats"]["failed_windows"], 1);
    assert_eq!(value["unplaced_units"][0]["reason"], "no_tokens");
    assert_eq!(value["unplaced_units"][3]["reason"], "no_emission_coverage");
    assert_eq!(
        otohane_plan::snapshot::ContentHash::of(serde_json::to_vec(value).unwrap()).to_hex(),
        "958107630daa5e478ed0276e9e49a3916c22da839a37b1fefb2deed9544f681c"
    );
}

fn revised(method: &MethodIdentity, name: &str, value: &str) -> MethodIdentity {
    let mut parameters = method.parameters.clone();
    let mut conditions: Value = serde_json::from_str(&parameters[CONDITION_PARAMETER]).unwrap();
    conditions["aligner"][name] = serde_json::from_str(value).unwrap();
    parameters.insert(CONDITION_PARAMETER.into(), conditions.to_string());
    MethodIdentity::new(MethodIdentityInput {
        parameters,
        ..(**method).clone()
    })
    .unwrap()
}
#[test]
fn method_cache_source_range_and_unknown_model_are_bound() {
    let (snapshot, binding, method) = fixture();
    let base = observation::replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    for (name, value) in [
        ("min_score", "0.4"),
        ("star_logp", "-3.0"),
        ("window", "{\"gap_s\":3}"),
    ] {
        assert_ne!(
            base,
            observation::replay_key(&snapshot, &binding, &revised(&method, name, value))
                .unwrap()
                .unwrap()
        );
        let original = document();
        let left = live_asr(&snapshot, &binding, &method, &aligned(&original, hash('a'))).unwrap();
        let mismatch = live_asr(
            &snapshot,
            &binding,
            &revised(&method, name, value),
            &aligned(&original, hash('a')),
        );
        assert_eq!(left.method(), Some(&method));
        assert!(mismatch.is_err());
    }
    let mut other = binding.clone();
    other.subject.range = SourceRange::from_values(binding.subject.range.clock(), 0, 900).unwrap();
    assert_ne!(
        base,
        observation::replay_key(&snapshot, &other, &method)
            .unwrap()
            .unwrap()
    );
    let mut models = method.models.clone();
    models.insert(
        "ffmpeg".into(),
        ModelIdentity::Unknown {
            reason: "not reported by provider".into(),
        },
    );
    models.insert(
        "ctc".into(),
        ModelIdentity::Unknown {
            reason: "provider did not report".into(),
        },
    );
    let unknown = MethodIdentity::new(MethodIdentityInput {
        models,
        ..(*method).clone()
    })
    .unwrap();
    assert_eq!(
        observation::replay_key(&snapshot, &binding, &unknown).unwrap(),
        None
    );
}

#[test]
fn empty_windows_still_cover_only_their_actual_ranges() {
    let (snapshot, binding, method) = fixture();
    let mut doc = document();
    doc["preparation"]["windows_16k"] = json!([[0, 167], [167, 334]]);
    doc["preparation"]["windows_source"] = json!([[0, 501], [501, 1000]]);
    doc["transcript_windows"] = json!([{"window":0,"text":"","start_sample":0,"end_sample":167},{"window":1,"text":"","start_sample":167,"end_sample":334}]);
    let result = live_asr(&snapshot, &binding, &method, &aligned(&doc, hash('a'))).unwrap();
    assert!(
        matches!(result.state(),ObservationState::Observed(ObservationValue::Asr(v)) if v.coverage.spans().len()==1 && v.coverage.spans()[0].start().value()==0 && v.coverage.spans()[0].end().value()==1000 && v.unaligned.is_empty())
    );
}

#[test]
fn replay_rejects_forged_source_and_payload() {
    let (snapshot, binding, method) = fixture();
    let key = observation::replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    let (_temp, store) = replay_store();
    let forged = json!({"schema":"otohane.bound-observation-replay.v2","key":key.to_hex(),"source_sha256":"f".repeat(64),"document":document()});
    store
        .publish(
            &key.to_hex(),
            &serde_json::to_vec(&forged).unwrap(),
            json!({}),
        )
        .unwrap();
    assert!(observation::load_replay(&store, &snapshot, &binding, &method).is_err());
    let doc = document();
    let observed = live_asr(&snapshot, &binding, &method, &aligned(&doc, hash('a'))).unwrap();
    let mut wrong = doc.clone();
    wrong["transcript_windows"][0]["text"] = json!("別の声");
    let (_temp2, store2) = replay_store();
    assert!(observation::publish_replay(
        &store2,
        &snapshot,
        &binding,
        &observed,
        &aligned(&wrong, hash('a'))
    )
    .is_err());
}

#[test]
fn worker_conditions_change_method_and_cache_key() {
    let (snapshot, binding, method) = fixture();
    let doc = document();
    let key = observation::replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    for (field, value) in [
        ("/aligner/pads_s", json!([0.2, 0.3])),
        ("/aligner/max_mora_per_s", json!(13)),
        ("/aligner/ctc", json!("otohane_dp/v1")),
        (
            "/audio_prep/filter",
            json!(otohane_perception::observation_windows::FILTER_MONO),
        ),
        (
            "/cloud_asr",
            json!({"provider":"openai-compatible","model":"large-v3","base_url":"http://127.0.0.1:8000/v1",
                "language":"ja","prompt_sha256":null,"thinking_level":null}),
        ),
        ("/aligner/emission/device", json!("mps")),
        ("/aligner/emission/device", json!("cuda:0")),
        ("/aligner/emission/batch_size", json!(2)),
    ] {
        let mut altered = aligned(&doc, hash('a')).as_value().clone();
        *altered["identity"].pointer_mut(field).unwrap() = value;
        if field == "/audio_prep/filter" {
            altered["preparation"]["filter"] = altered["identity"]["audio_prep"]["filter"].clone();
        }
        let mut params = method.parameters.clone();
        params.insert(
            CONDITION_PARAMETER.into(),
            otohane_perception::conditions::conditions_from_worker(&altered["identity"])
                .unwrap()
                .to_string(),
        );
        let changed = MethodIdentity::new(MethodIdentityInput {
            parameters: params,
            ..(*method).clone()
        })
        .unwrap();
        assert_ne!(
            key,
            observation::replay_key(&snapshot, &binding, &changed)
                .unwrap()
                .unwrap()
        );
        let result = live_asr(&snapshot, &binding, &changed, &aligned(&doc, hash('a')));
        assert!(result.is_err(), "{field}");
    }
}

#[test]
fn asr_replay_rebinds_after_script_and_profile_change() {
    let (snapshot, binding, method) = fixture();
    let doc = document();
    let source = live_asr(&snapshot, &binding, &method, &aligned(&doc, hash('a'))).unwrap();
    let (_temp, store) = replay_store();
    let key = observation::publish_replay(
        &store,
        &snapshot,
        &binding,
        &source,
        &aligned(&doc, hash('a')),
    )
    .unwrap()
    .unwrap();
    let next = InputSnapshot::new(InputSnapshotInput {
        identity: hash('f'),
        source: snapshot.source_binding().clone(),
        bundle: snapshot.bundle().clone(),
        audio: vec![snapshot.audio(AudioRole::Edit).unwrap().clone()],
        config: snapshot.config(),
        script: hash('9'),
        profile: VersionedContent::new("profile".into(), "v2".into(), hash('8')).unwrap(),
        se_labels: None,
        se_catalog: None,
    })
    .unwrap();
    assert_eq!(
        observation::replay_key(&next, &binding, &method).unwrap(),
        Some(key)
    );
    let rebound = observation::load_replay(&store, &next, &binding, &method)
        .unwrap()
        .unwrap();
    assert!(observation::publish_replay(
        &store,
        &next,
        &binding,
        &source,
        &aligned(&doc, hash('a'))
    )
    .is_err());
    assert_eq!(rebound.snapshot_id(), next.identity());
    assert_eq!(source.state(), rebound.state());
}

#[test]
fn replay_key_excludes_environment_and_output_but_checks_response_conditions() {
    let (snapshot, binding, method) = fixture();
    let base = observation::replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    let version = VersionedContent::new("other-runtime".into(), "v2".into(), hash('7')).unwrap();
    let changed_runtime = MethodIdentity::new(MethodIdentityInput {
        parameters_hash: hash('6'),
        runtime: version,
        provider: "other-provider".into(),
        ..(*method).clone()
    })
    .unwrap();
    assert_eq!(
        Some(base),
        observation::replay_key(&snapshot, &binding, &changed_runtime).unwrap()
    );
    let mut changed = document();
    changed["identity"]["aligner"]["emission"]["torch_build_digest"] = json!("2.7");
    changed["identity"]["aligner"]["emission_sha256"] = json!("6".repeat(64));
    let observed = live_asr(
        &snapshot,
        &binding,
        &changed_runtime,
        &aligned(&changed, hash('a')),
    )
    .unwrap();
    assert_eq!(
        observed.provenance().unwrap().environment["aligner.ctc_threads"],
        "1"
    );
    assert_eq!(
        observed.provenance().unwrap().environment["emission.torch_build_digest"],
        "2.7"
    );
    assert_eq!(
        observed.provenance().unwrap().output_hashes["emission_sha256"],
        hash('6')
    );
    let (_temp, store) = replay_store();
    assert!(
        observation::load_replay(&store, &snapshot, &binding, &method)
            .unwrap()
            .is_none()
    );
    let key = observation::publish_replay(
        &store,
        &snapshot,
        &binding,
        &observed,
        &aligned(&changed, hash('a')),
    )
    .unwrap();
    let later_doc = document();
    let observe = |doc| live_asr(&snapshot, &binding, &method, &aligned(doc, hash('a'))).unwrap();
    let later = observe(&later_doc);
    assert_eq!(observed.state(), later.state());
    assert_ne!(observed.provenance(), later.provenance());
    assert_eq!(
        observation::publish_replay(
            &store,
            &snapshot,
            &binding,
            &later,
            &aligned(&later_doc, hash('a'))
        )
        .unwrap(),
        key
    );
    let mut divergent = later_doc.clone();
    divergent["transcript_windows"][0]["text"] = json!("再実行の別結果");
    let other = observe(&divergent);
    assert_ne!(observed.state(), other.state());
    assert_eq!(
        observation::publish_replay(
            &store,
            &snapshot,
            &binding,
            &other,
            &aligned(&divergent, hash('a'))
        )
        .unwrap_err()
        .kind,
        otohane_perception::ErrorKind::ReplayResultChanged
    );
    let replay = observation::load_replay(&store, &snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    assert_eq!(
        replay.origin(),
        Some(ObservationOrigin::Replay { cache_key: base })
    );
    assert_eq!(observed.provenance(), replay.provenance());
    assert_eq!(observed.state(), replay.state());
    let other_conditions = revised(&method, "pads_s", "[0.8,0.2]");
    assert_eq!(
        live_asr(
            &snapshot,
            &binding,
            &other_conditions,
            &aligned(&changed, hash('a'))
        )
        .unwrap_err()
        .message,
        "worker conditions mismatch"
    );
}

#[test]
fn worker_models_must_match_the_method() {
    let (snapshot, binding, method) = fixture();
    let worker = aligned(&document(), hash('a'));
    for (model, message) in [
        ("ctc", "CTC identity mismatch"),
        ("g2p", "g2p identity mismatch"),
        ("ffmpeg", "ffmpeg identity mismatch"),
    ] {
        let mut models = method.models.clone();
        models.insert(model.into(), ModelIdentity::Known { sha256: hash('9') });
        let other = MethodIdentity::new(MethodIdentityInput {
            models,
            ..(*method).clone()
        })
        .unwrap();
        let error = live_asr(&snapshot, &binding, &other, &worker).unwrap_err();
        assert_eq!(error.message, message);
    }
}

#[test]
fn replay_key_includes_implementation_identity() {
    let (snapshot, binding, method) = fixture();
    let base = observation::replay_key(&snapshot, &binding, &method)
        .unwrap()
        .unwrap();
    let worker = method.implementation.id().as_str();
    for (id, version, content) in [
        ("other-worker", "v1", 'b'),
        (worker, "v2", 'b'),
        (worker, "v1", '7'),
    ] {
        let implementation =
            VersionedContent::new(id.into(), version.into(), hash(content)).unwrap();
        let changed = MethodIdentity::new(MethodIdentityInput {
            implementation,
            ..(*method).clone()
        })
        .unwrap();
        match observation::replay_key(&snapshot, &binding, &changed) {
            Ok(key) => assert!(id == worker && key != Some(base)),
            Err(error) => assert!(id != worker, "{error:?}"),
        }
    }
}
