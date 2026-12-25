use super::scene;
use super::scene::hash;
use otohane_perception::asr_alignment::{
    align_asr_windows, split_transcript_windows, AlignedAsrDocument, Morpheme, RawTranscript,
};
use otohane_perception::observation;
use otohane_perception::observation::{AsrResponse, Attempt, Binding};
use otohane_perception::replay::ReplayStore;
use otohane_plan::observation::{
    MethodIdentity, MethodIdentityInput, ModelIdentity, Observation, ObservationOrigin,
    ObservationSubject,
};
use otohane_plan::snapshot::{AudioRole, ContentHash, InputSnapshot, VersionedContent};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub(super) fn fixture() -> (InputSnapshot, Binding, MethodIdentity) {
    let snapshot = scene::snapshot(1000, "Tr1", None);
    let extent = snapshot.bundle().extent();
    let edit = snapshot.audio(AudioRole::Edit).unwrap().media();
    let binding = Binding {
        id: "asr-1".into(),
        snapshot_id: hash('c'),
        subject: ObservationSubject {
            role: AudioRole::Edit,
            media_id: Some(edit.id().clone()),
            range: extent,
        },
    };
    (snapshot, binding, asr_method().clone())
}

pub(super) fn asr_method() -> &'static MethodIdentity {
    static METHOD: std::sync::OnceLock<MethodIdentity> = std::sync::OnceLock::new();
    METHOD.get_or_init(|| {
        MethodIdentity::new(MethodIdentityInput {
            implementation: VersionedContent::contract(
                otohane_perception::cloud_asr::ALIGNED_SCHEMA,
                "v1",
            )
            .unwrap(),
            parameters: BTreeMap::from([
                ("preprocessing".into(), "mono-16k-v1".into()),
                (
                    otohane_perception::cloud_asr::CONDITION_PARAMETER.into(),
                    otohane_perception::conditions::conditions_from_worker(
                        &aligned(&document(), hash('a')).as_value()["identity"],
                    )
                    .unwrap()
                    .to_string(),
                ),
            ]),
            parameters_hash: hash('d'),
            models: BTreeMap::from([
                ("ctc".into(), ModelIdentity::Known { sha256: hash('2') }),
                ("g2p".into(), ModelIdentity::Known { sha256: hash('3') }),
                ("ffmpeg".into(), ModelIdentity::Known { sha256: hash('4') }),
            ]),
            runtime: VersionedContent::new("runtime".into(), "v1".into(), hash('b')).unwrap(),
            provider: "perception-server".into(),
        })
        .unwrap()
    })
}

pub(super) fn preparation(frames: u64, samples: u64) -> Value {
    json!({
        "schema": otohane_perception::observation_windows::PREPARATION_SCHEMA,
        "source_frames": frames,
        "source_sample_rate": 48000,
        "samples_16k": samples,
        "prepared_pcm_sha256": "6".repeat(64),
        "ffmpeg_sha256": "4".repeat(64),
        "filter": otohane_perception::observation_windows::FILTER_STEREO,
        "windows_16k": [[0, samples]],
        "windows_source": [[0, frames]],
        "window_policy": {"min_s":12.0,"max_s":24.0,"rms_win_ms":20,"smooth_ms":200},
    })
}

pub(super) fn document() -> Value {
    let preparation = preparation(1000, 334);
    json!({"source_frames":1000,"source_sample_rate":48000,
      "preparation": preparation,
      "identity":{"cloud_asr":{"provider":"openai","model":"gpt-transcribe","base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null},
        "aligner":{"emission_sha256":"5".repeat(64),
          "emission":{"model_file_digest":"2".repeat(64),"device":"cpu","batch_size":1,"precision":"fp32","dtype":"float32","attention_backend":"native","execution_version":"v1","batch_policy":"one","normalization_dtype":"float32","log_softmax_dtype":"float32","emission_dtype":"float32","core_frames_16k":100,"context_frames_16k":10,"stride_frames_16k":2,"receptive_field_frames_16k":3,"chunk_ownership":"center","resampler":"native","star_emission":"mean"},
          "g2p":{"g2p_dictionary_digest":"3".repeat(64),"g2p":"openjtalk","g2p_version":"1","g2p_options":{}}},
        "audio_prep":{"ffmpeg_sha256":preparation["ffmpeg_sha256"],"samples_16k":334,"filter":preparation["filter"],"window_policy":preparation["window_policy"],
          "input16k_sha256":"7".repeat(64),"prepared_pcm_sha256":preparation["prepared_pcm_sha256"]}},
      "transcript_windows":[{"window":0,"text":"声と未整列","start_sample":0,"end_sample":334}]})
}

pub(super) fn raw_document(doc: &Value) -> Value {
    json!({"schema":otohane_perception::cloud_asr::TRANSCRIPT_SCHEMA,
        "source_frames": doc["source_frames"], "source_sample_rate": doc["source_sample_rate"],
        "preparation": doc["preparation"], "windows": doc["transcript_windows"],
        "cloud_asr": doc["identity"]["cloud_asr"], "audio_prep": doc["identity"]["audio_prep"]})
}

pub(super) fn align_fixture(
    raw: &RawTranscript,
    doc: &Value,
    source: ContentHash,
) -> AlignedAsrDocument {
    let units = split_transcript_windows(raw).unwrap();
    let mut rows = vec![vec![0.0, -20.0]; 167];
    rows[70] = vec![-20.0, 0.0];
    let emission = observation::RawEmissions {
        schema: otohane_perception::emission::EMISSION_SCHEMA.into(),
        labels: vec!["-".into(), "a".into()],
        blank_index: 0,
        rows,
        matrix_sha256: ContentHash::parse_hex(
            doc["identity"]["aligner"]["emission_sha256"]
                .as_str()
                .unwrap(),
        )
        .unwrap(),
        model_sha256: hash('2'),
        source_sha256: source,
        sample_rate: 48000,
        source_frames: 1000,
        stride: 2,
        model_sample_rate: 16000,
        worker_identity: doc["identity"]["aligner"]["emission"].clone(),
    };
    let readings = units
        .iter()
        .map(|unit| {
            (
                unit.text().to_owned(),
                vec![Morpheme {
                    start: 0,
                    end: unit.text().chars().count(),
                    text: unit.text().into(),
                    pronunciation: doc["test_pronunciation"].as_str().unwrap_or("").to_owned(),
                    romanization: "a".into(),
                    phones: Vec::new(),
                }],
            )
        })
        .collect();
    align_asr_windows(
        raw,
        &units,
        &emission,
        &readings,
        &doc["identity"]["aligner"]["g2p"],
    )
    .unwrap()
}

pub(super) fn aligned(doc: &Value, source: ContentHash) -> AlignedAsrDocument {
    align_fixture(
        &RawTranscript::from_document(raw_document(doc)).unwrap(),
        doc,
        source,
    )
}

pub(super) fn live_asr(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    doc: &AlignedAsrDocument,
) -> otohane_perception::Result<Observation> {
    observation::asr(
        snapshot,
        binding.clone(),
        Attempt::Succeeded {
            method: method.clone(),
            origin: ObservationOrigin::Live,
            payload: AsrResponse::Native(doc),
        },
    )
}

pub(super) fn replay_store() -> (tempfile::TempDir, ReplayStore) {
    let directory = tempfile::tempdir().unwrap();
    let store = ReplayStore::new(directory.path());
    (directory, store)
}

pub(super) fn emission_fixture(
    base: &MethodIdentity,
    score: f32,
) -> (MethodIdentity, observation::RawEmissions) {
    let row = vec![score, f32::NEG_INFINITY];
    let mut digest = Sha256::new();
    for value in &row {
        digest.update(value.to_le_bytes());
    }
    let matrix_sha256 = ContentHash::parse_hex(&format!("{:x}", digest.finalize())).unwrap();
    let mut identity = document()["identity"]["aligner"]["emission"].clone();
    identity["stride_frames_16k"] = json!(320);
    identity["torch_build_digest"] = json!("original");
    let conditions =
        otohane_perception::conditions::ctc_conditions_from_worker(&identity, 16000).unwrap();
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: base.implementation.clone(),
        parameters: BTreeMap::from([
            ("ctc_conditions_v1".into(), conditions.to_string()),
            ("preprocessing".into(), "mono-16k-v1".into()),
        ]),
        parameters_hash: base.parameters_hash,
        models: BTreeMap::from([("ctc".into(), ModelIdentity::Known { sha256: hash('2') })]),
        runtime: base.runtime.clone(),
        provider: base.provider.as_str().into(),
    })
    .unwrap();
    (
        method,
        observation::RawEmissions {
            schema: otohane_perception::emission::EMISSION_SCHEMA.into(),
            labels: vec!["blank".into(), "a".into()],
            blank_index: 0,
            rows: vec![row],
            matrix_sha256,
            model_sha256: hash('2'),
            source_sha256: hash('a'),
            sample_rate: 48000,
            source_frames: 1000,
            stride: 320,
            model_sample_rate: 16000,
            worker_identity: identity,
        },
    )
}
