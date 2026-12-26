#![cfg(test)]

use otohane_perception::cloud_asr::{ALIGNED_SCHEMA, CONDITION_PARAMETER, CONDITION_SCHEMA};
use otohane_perception::conditions::{conditions_from_worker, method_projection};
use otohane_plan::{
    observation::{MethodIdentity, MethodIdentityInput, ModelIdentity},
    snapshot::{ContentHash, VersionedContent},
};
use serde_json::{json, Value};
use std::collections::BTreeMap;

fn hash(c: char) -> ContentHash {
    ContentHash::parse_hex(&c.to_string().repeat(64)).unwrap()
}
fn expected() -> Value {
    json!({"schema":CONDITION_SCHEMA,
      "cloud_asr":{"provider":"openai","model":"gpt-transcribe","base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null},
      "audio_prep":{"filter":"mono","window_policy":{"frames":100}},
      "aligner":{"star_logp":-0.5,"pads_s":[0.1,0.2],"min_score":0.3,"max_mora_per_s":14,"window":{"gap_s":2},"ctc":"otohane-dsp/fixture",
        "emission":{"device":"cpu","batch_size":1,"precision":"fp32","dtype":"float32","attention_backend":"native","execution_version":"v1","batch_policy":"one","normalization_dtype":"float32","log_softmax_dtype":"float32","emission_dtype":"float32","core_frames_16k":100,"context_frames_16k":10,"stride_frames_16k":2,"receptive_field_frames_16k":3,"chunk_ownership":"center","resampler":"native","star_emission":"mean"},
        "g2p":{"g2p":"openjtalk","g2p_version":"1","g2p_options":{}}}})
}
fn worker() -> Value {
    let config = expected();
    let mut result = json!({"cloud_asr":config["cloud_asr"],"audio_prep":config["audio_prep"],"aligner":config["aligner"]});
    result["aligner"]["ctc_threads"] = json!(1);
    result["aligner"]["numpy"] = json!("1.0");
    result["aligner"]["emission_sha256"] = json!("a".repeat(64));
    result
}
fn method(
    conditions: Value,
    preprocessing: &str,
    model: char,
    identity: Option<Value>,
    runtime: char,
) -> MethodIdentity {
    let mut params = BTreeMap::from([
        (CONDITION_PARAMETER.into(), conditions.to_string()),
        ("preprocessing".into(), preprocessing.into()),
    ]);
    if let Some(identity) = identity {
        params.insert("worker_identity".into(), identity.to_string());
    }
    let version = |name: &str, c| VersionedContent::new(name.into(), "v1".into(), hash(c)).unwrap();
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::contract(ALIGNED_SCHEMA, "v1").unwrap(),
        parameters: params,
        parameters_hash: hash(runtime),
        models: BTreeMap::from([
            (
                "ctc".into(),
                ModelIdentity::Known {
                    sha256: hash(model),
                },
            ),
            ("g2p".into(), ModelIdentity::Known { sha256: hash('4') }),
            ("ffmpeg".into(), ModelIdentity::Known { sha256: hash('5') }),
        ]),
        runtime: version("runtime", runtime),
        provider: runtime.to_string(),
    })
    .unwrap()
}
#[test]
fn conditions_separate_provenance_and_are_available_before_inference() {
    let config = expected();
    let first = worker();
    let mut second = first.clone();
    second["aligner"]["ctc_threads"] = json!(8);
    second["aligner"]["numpy"] = json!("2.0");
    second["aligner"]["emission_sha256"] = json!("b".repeat(64));
    assert_eq!(conditions_from_worker(&first).unwrap(), config);
    assert_eq!(conditions_from_worker(&second).unwrap(), config);
    let before = method(config.clone(), "mono", '1', None, 'a');
    let after = method(config.clone(), "mono", '1', Some(second), 'b');
    let projection = method_projection(&before).unwrap().unwrap();
    assert_eq!(Some(projection.clone()), method_projection(&after).unwrap());
    let mut changed = config.clone();
    changed["aligner"]["pads_s"] = json!([0.5, 0.2]);
    for alternate in [
        method(config.clone(), "stereo", '1', None, 'a'),
        method(config.clone(), "mono", '2', None, 'a'),
        method(changed, "mono", '1', None, 'a'),
    ] {
        assert_ne!(
            Some(&projection),
            method_projection(&alternate).unwrap().as_ref()
        );
    }
    let mut mismatch = first.clone();
    mismatch["aligner"]["ctc"] = json!("native");
    assert!(method_projection(&method(config.clone(), "mono", '1', Some(mismatch), 'a')).is_err());
    let mut unknown = first;
    unknown["aligner"]["future_condition"] = json!(1);
    assert!(conditions_from_worker(&unknown).is_err());
    let mut invalid = config.clone();
    invalid["aligner"]["new_condition"] = json!(1);
    assert!(method_projection(&method(invalid, "mono", '1', None, 'a')).is_err());
}

#[test]
fn worker_missing_ctc_is_rejected_without_guessing() {
    let mut incomplete = worker();
    incomplete["aligner"].as_object_mut().unwrap().remove("ctc");
    let error = conditions_from_worker(&incomplete).unwrap_err();
    assert!(error.to_string().contains("aligner.ctc missing"));
}

#[test]
fn device_and_batch_require_explicit_valid_route_conditions() {
    for (field, invalid) in [
        ("/cloud_asr/model", Value::Null),
        ("/cloud_asr/provider", json!("other")),
        ("/cloud_asr/base_url", json!("http://127.0.0.1:8000/v1")),
        ("/aligner/emission/device", json!("")),
        ("/aligner/emission/batch_size", json!("1")),
    ] {
        let mut response = worker();
        *response.pointer_mut(field).unwrap() = invalid;
        assert!(conditions_from_worker(&response).is_err(), "{field}");
    }
}

#[test]
fn openai_and_gemini_accept_arbitrary_valid_model_names() {
    for model in ["gpt-transcribe", "gpt-4o-transcribe", "whisper-1"] {
        let mut response = worker();
        response["cloud_asr"]["model"] = json!(model);
        assert!(conditions_from_worker(&response).is_ok(), "{model}");
    }
    for (model, level, other) in [
        ("gemini-2.5-pro", Value::Null, json!("low")),
        ("gemini-4-carbon", json!("low"), Value::Null),
        ("gemini-flash-latest", json!("high"), json!("max")),
    ] {
        let mut response = worker();
        response["cloud_asr"]["provider"] = json!("gemini");
        response["cloud_asr"]["model"] = json!(model);
        response["cloud_asr"]["prompt_sha256"] = json!("a".repeat(64));
        response["cloud_asr"]["thinking_level"] = level;
        assert!(conditions_from_worker(&response).is_ok(), "{model}");
        response["cloud_asr"]["thinking_level"] = other;
        assert!(conditions_from_worker(&response).is_err(), "{model}");
    }
    for invalid in ["", "-bad", "bad model", "bad?model", &"a".repeat(201)] {
        let mut response = worker();
        response["cloud_asr"]["model"] = json!(invalid);
        assert!(conditions_from_worker(&response).is_err(), "{invalid}");
    }
}

#[test]
fn compatible_endpoints_are_part_of_the_conditions() {
    let mut response = worker();
    response["cloud_asr"]["provider"] = json!("openai-compatible");
    response["cloud_asr"]["model"] = json!("large-v3");
    assert!(conditions_from_worker(&response).is_err());
    let mut seen = Vec::new();
    for base in ["http://127.0.0.1:8000/v1", "https://asr.example.com/v1"] {
        response["cloud_asr"]["base_url"] = json!(base);
        seen.push(conditions_from_worker(&response).unwrap());
    }
    assert_ne!(seen[0], seen[1]);
    for base in [
        "ftp://127.0.0.1/v1",
        "https://user:pass@asr.example.com/v1",
        "https://asr.example.com/v1?key=a",
    ] {
        response["cloud_asr"]["base_url"] = json!(base);
        assert!(conditions_from_worker(&response).is_err(), "{base}");
    }
}
