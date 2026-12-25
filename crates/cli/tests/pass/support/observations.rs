use super::audio::{FRAMES, RATE};
use super::files::hash;
use otohane_io::work::PreparedTrack;
use otohane_plan::bundle::Channels;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::observation::{
    AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
    EnvelopeWindow, MethodIdentity, MethodIdentityInput, Observation, ObservationInput,
    ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
};
use otohane_plan::snapshot::{AudioRole, ContentHash, VersionedContent};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

pub(crate) fn synthetic_ctc_files() -> [(&'static str, &'static [u8]); 4] {
    [
        ("config.json", br#"{"fixture":"ctc-config"}"#),
        ("model.safetensors", b"synthetic CTC weights"),
        (
            "preprocessor_config.json",
            br#"{"fixture":"ctc-preprocessor"}"#,
        ),
        ("vocab.json", br#"{"PAD":0,"a":1}"#),
    ]
}

pub(crate) fn synthetic_ctc_model_digest() -> ContentHash {
    use sha2::{Digest, Sha256};

    let files: Vec<_> = synthetic_ctc_files()
        .into_iter()
        .map(|(name, bytes)| (name, format!("{:x}", Sha256::digest(bytes))))
        .collect();
    ContentHash::parse_hex(&format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(&files).unwrap())
    ))
    .unwrap()
}

pub(crate) fn recorded(
    track: &PreparedTrack,
    id: &str,
    payload: ObservationValue,
    parameters: BTreeMap<String, String>,
) -> Observation {
    let snapshot = &track.snapshot;
    let identifier = ContentHash::parse_hex(&"f".repeat(64)).unwrap();
    let version =
        VersionedContent::new("recorded-synthetic".into(), "v1".into(), identifier).unwrap();
    let method = MethodIdentity::new(MethodIdentityInput {
        implementation: version.clone(),
        runtime: version,
        parameters,
        parameters_hash: identifier,
        models: BTreeMap::new(),
        provider: "synthetic-replay".into(),
    })
    .unwrap();
    Observation::new(
        ObservationInput {
            id: id.into(),
            snapshot_id: snapshot.identity(),
            subject: ObservationSubject {
                role: AudioRole::Edit,
                media_id: Some(snapshot.bundle().edit().id().clone()),
                range: snapshot.bundle().extent(),
            },
            method: Some(method),
            origin: Some(ObservationOrigin::Replay {
                cache_key: identifier,
            }),
            state: ObservationState::Observed(payload),
            provenance: None,
        },
        snapshot,
    )
    .unwrap()
}

pub(crate) fn script_match_evidence(
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    timeline_sha256: &str,
    voice_pcm_sha256: &str,
    kana: &[(usize, &str)],
    raw: serde_json::Value,
    output: serde_json::Value,
) -> (
    Vec<u8>,
    otohane_render::cutcheck::script::RecordedScriptMatch,
) {
    use otohane_render::cutcheck::script::RecordedScriptMatch;
    use otohane_render::cutcheck::script::{PARAKEET_MODEL_SHA256, PARAKEET_VOCABULARY_SHA256};
    use otohane_render::cutcheck::script::{
        PARAKEET_NORMALIZATION_VERSION, PARAKEET_PROVIDER_NAME, PREPROCESSING_VERSION,
    };

    let kana: serde_json::Map<String, serde_json::Value> = kana
        .iter()
        .map(|(line, text)| (line.to_string(), json!(text)))
        .collect();
    let bytes = serde_json::to_vec(&json!({
        "schema": "otohane.cutcheck-transcript-evidence.v1",
        "snapshot_sha256": snapshot.identity().to_hex(),
        "timeline_sha256": timeline_sha256,
        "script_sha256": snapshot.script().to_hex(),
        "edit_sha256": snapshot.audio(AudioRole::Edit).unwrap().sha256().to_hex(),
        "voice_pcm_sha256": voice_pcm_sha256,
        "provider": PARAKEET_PROVIDER_NAME,
        "provider_model_sha256": PARAKEET_MODEL_SHA256,
        "provider_vocabulary_sha256": PARAKEET_VOCABULARY_SHA256,
        "provider_conditions_sha256": "c".repeat(64),
        "normalization": PARAKEET_NORMALIZATION_VERSION,
        "preprocessing": PREPROCESSING_VERSION,
        "output_tail_padding_frames": 0,
        "script_kana": kana,
        "raw": raw,
        "output": output,
    }))
    .unwrap();
    let decoded = RecordedScriptMatch::decode(&bytes).unwrap();
    (bytes, decoded)
}

pub(crate) fn recorded_script_match(
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    reference: &otohane_render::voice_build::VoiceBuildEvidence,
    first: &str,
    second: &str,
) -> (
    Vec<u8>,
    otohane_render::cutcheck::script::RecordedScriptMatch,
) {
    let voice_pcm = reference.qc.cutcheck.context().target().pcm_hash().unwrap();
    standard_script_match(
        snapshot,
        &reference.timeline_sha256.to_hex(),
        &voice_pcm.to_hex(),
        first,
        second,
    )
}

pub(crate) fn standard_script_match(
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    timeline: &str,
    pcm: &str,
    first: &str,
    second: &str,
) -> (
    Vec<u8>,
    otohane_render::cutcheck::script::RecordedScriptMatch,
) {
    let times: Vec<_> = (0..first.chars().count())
        .map(|i| 0.2 + i as f64 / 20.0)
        .chain((0..second.chars().count()).map(|i| 7.0 + i as f64 / 20.0))
        .collect();
    let transcript = json!({"text": format!("{first}{second}"), "times": times});
    script_match_evidence(
        snapshot,
        timeline,
        pcm,
        &[(1, first), (2, second)],
        transcript.clone(),
        transcript,
    )
}

pub(crate) fn verified_speech(track: &PreparedTrack, readings: &[(&str, i64, i64)]) -> Observation {
    let bundle = track.snapshot.bundle();
    let clock = bundle.clock();
    recorded(
        track,
        "asr",
        ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            unaligned: vec![],
            coverage: DisjointSpans::new(clock, vec![bundle.extent()]).unwrap(),
            segments: readings
                .iter()
                .map(|&(text, start, end)| AsrSegment {
                    text: text.into(),
                    range: SourceRange::from_values(clock, start, end).unwrap(),
                    position: AsrPositionEvidence::ProviderVerified,
                })
                .collect(),
        }),
        BTreeMap::new(),
    )
}

pub(crate) fn analysis_at(
    track: &PreparedTrack,
    root: &Path,
    id: ContentHash,
) -> otohane_io::analysis::AnalysisArtifact {
    otohane_io::analysis::decode(
        fs::read(root.join(id.to_hex()).join("analysis.json")).unwrap(),
        &track.snapshot,
    )
    .unwrap()
}

pub(crate) fn test_envelope(
    track: &PreparedTrack,
    is_audible: impl Fn(SourceRange) -> bool,
) -> Observation {
    let clock = track.snapshot.bundle().clock();
    let range = |s, e| SourceRange::from_values(clock, s, e).unwrap();
    let channels = match track.snapshot.bundle().edit().channels() {
        Channels::Mono => 1,
        Channels::Stereo => 2,
    };
    recorded(
        track,
        "envelope",
        ObservationValue::Envelope(AcousticEnvelope {
            windows: (0..FRAMES)
                .step_by(480)
                .map(|start| {
                    let range = range(start, start + 480);
                    let rms = if is_audible(range) { 0.1 } else { 0.0 };
                    EnvelopeWindow {
                        range,
                        channels: vec![ChannelEnvelope { rms, peak: rms }; channels],
                    }
                })
                .collect(),
        }),
        [
            ("window_samples".into(), "480".into()),
            ("hop_samples".into(), "480".into()),
        ]
        .into(),
    )
}

pub(crate) fn read_archive(
    dir: impl AsRef<Path>,
    snapshot: &otohane_plan::snapshot::InputSnapshot,
) -> otohane_io::analysis::AnalysisArtifact {
    otohane_io::analysis::decode(
        fs::read(dir.as_ref().join("analysis.json")).unwrap(),
        snapshot,
    )
    .unwrap()
}

pub(crate) fn verified_transcript(
    track: &PreparedTrack,
    lines: &[(&str, i64, i64)],
) -> AsrTranscript {
    let clock = track.snapshot.bundle().clock();
    let extent = track.snapshot.bundle().extent();
    AsrTranscript {
        unplaced_ranges: None,
        coverage: DisjointSpans::new(clock, vec![extent]).unwrap(),
        segments: lines
            .iter()
            .map(|&(text, start, end)| AsrSegment {
                text: text.into(),
                range: SourceRange::from_values(clock, start, end).unwrap(),
                position: AsrPositionEvidence::ProviderVerified,
            })
            .collect(),
        unaligned: vec![],
    }
}

pub(crate) fn transcript_observation(
    track: &PreparedTrack,
    transcript: AsrTranscript,
) -> Observation {
    recorded(
        track,
        "asr",
        ObservationValue::Asr(transcript),
        Default::default(),
    )
}

pub(crate) fn synthetic_method<const N: usize>(
    name: &str,
    implementation: &str,
    ctc: Option<&MethodIdentity>,
    key: &str,
    conditions: String,
    models: [(&str, ContentHash); N],
) -> MethodIdentity {
    use otohane_plan::observation::ModelIdentity;
    let sha = ContentHash::parse_hex(implementation).unwrap();
    let implementation = VersionedContent::new(name.into(), "v1".into(), sha).unwrap();
    let runtime = ctc.map_or_else(|| implementation.clone(), |method| method.runtime.clone());
    MethodIdentity::new(MethodIdentityInput {
        implementation,
        runtime,
        parameters_hash: hash(conditions.as_bytes()),
        parameters: BTreeMap::from([
            (key.into(), conditions),
            ("preprocessing".into(), "mono-16k-v1".into()),
        ]),
        models: models
            .into_iter()
            .map(|(name, sha256)| (name.into(), ModelIdentity::Known { sha256 }))
            .collect(),
        provider: "synthetic".into(),
    })
    .unwrap()
}

pub(crate) struct SyntheticCtc {
    pub(crate) method: MethodIdentity,
    pub(crate) replay: ContentHash,
}

pub(crate) fn publish_synthetic_ctc(
    root: &Path,
    snapshot: &otohane_plan::snapshot::InputSnapshot,
    source_frames: i64,
    labels: Vec<String>,
    rows: Vec<Vec<f32>>,
) -> SyntheticCtc {
    use otohane_perception::{
        conditions::ctc_conditions_from_worker,
        observation::{live_ctc_emissions, publish_ctc_replay, Binding, RawEmissions},
        replay::ReplayStore,
    };

    let model_sha = synthetic_ctc_model_digest();
    let star = labels.iter().any(|label| label == "*");
    let mut worker = json!({
        "model_file_digest":model_sha.to_hex(), "device":"cpu", "batch_size":1,
        "precision":"fp32", "dtype":"float32", "attention_backend":"torch-cpu-default",
        "execution_version":"beatrice-v4-per-window-layer-norm-v1",
        "batch_policy":"consecutive-equal-length-no-padding", "normalization_dtype":"float32",
        "log_softmax_dtype":"float32", "emission_dtype":"float32",
        "core_frames_16k":32000, "context_frames_16k":320,
        "stride_frames_16k":320, "receptive_field_frames_16k":400,
        "chunk_ownership":"global-frame-start-half-open-core-v1",
        "resampler":"scipy.signal.resample_poly:kaiser(5.0):constant",
        "star_emission":"constant zero log-score, outer edges only",
    });
    if !star {
        worker["execution_version"] = json!("beatrice-v4-per-window-layer-norm-v2");
        worker["star_emission"] = json!(false);
        worker["framewise_gap_evidence"] = json!(false);
    }
    let method = synthetic_method(
        "fixture-ctc",
        &hash(b"fixture-ctc").to_hex(),
        None,
        "ctc_conditions_v1",
        ctc_conditions_from_worker(&worker, 16_000)
            .unwrap()
            .to_string(),
        [("ctc", model_sha)],
    );
    let matrix: Vec<_> = rows
        .iter()
        .flatten()
        .flat_map(|value| value.to_le_bytes())
        .collect();
    let binding = Binding {
        id: "ctc-emissions".into(),
        snapshot_id: snapshot.identity(),
        subject: ObservationSubject {
            role: AudioRole::Edit,
            media_id: Some(snapshot.bundle().edit().id().clone()),
            range: snapshot.bundle().extent(),
        },
    };
    let raw = RawEmissions {
        schema: otohane_perception::emission::EMISSION_SCHEMA.into(),
        labels,
        blank_index: 0,
        rows,
        matrix_sha256: hash(&matrix),
        model_sha256: model_sha,
        source_sha256: snapshot.audio(AudioRole::Edit).unwrap().sha256(),
        sample_rate: RATE,
        source_frames,
        stride: 320,
        model_sample_rate: 16_000,
        worker_identity: worker,
    };
    let emission = live_ctc_emissions(snapshot, binding.clone(), method.clone(), &raw).unwrap();
    let store = ReplayStore::new(root.join("ctc-cache"));
    let replay = publish_ctc_replay(&store, snapshot, &binding, &emission, &raw)
        .unwrap()
        .unwrap();
    SyntheticCtc { method, replay }
}

pub(crate) fn record_source_ctc(
    root: &Path,
    settings: &mut serde_json::Value,
    name: &str,
    track: &PreparedTrack,
) {
    const STRIDE: i64 = 960;
    let asr = fs::read(root.join(settings["tracks"][name]["asr"].as_str().unwrap())).unwrap();
    let recorded: serde_json::Value = serde_json::from_slice(&asr).unwrap();
    let spoken: Vec<_> = recorded["segments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|segment| {
            let [start, end] = [0, 1].map(|edge| segment["range"][edge].as_i64().unwrap());
            start..end
        })
        .collect();
    let source_frames = track.snapshot.bundle().extent().end().value();
    let rows = (0..source_frames / STRIDE)
        .map(|index| {
            let start = index * STRIDE;
            let voiced = spoken
                .iter()
                .any(|range| range.start <= start && start + STRIDE <= range.end);
            if voiced {
                vec![-20.0, 0.0]
            } else {
                vec![0.0, -20.0]
            }
        })
        .collect();
    let ctc = publish_synthetic_ctc(
        root,
        &track.snapshot,
        source_frames,
        vec!["-".into(), "a".into()],
        rows,
    );
    let dictionary = hash(b"synthetic OpenJTalk dictionary").to_hex();
    let file = format!("ctc-{}.json", name.replace(':', "-"));
    super::files::write_json(
        root.join(&file),
        &json!({
            "schema":"otohane.v2-recorded-local-alignment.v1",
            "snapshot_sha256":track.snapshot.identity().to_hex(),
            "asr_sha256":hash(&asr).to_hex(),
            "replay_dir":"ctc-cache",
            "emission_method":otohane_io::observations::method_document(&ctc.method),
            "g2p_dictionary_sha256":dictionary,
            "line_romanizations":{}, "segment_words":{},
        }),
    );
    settings["g2p_dictionary_sha256"] = json!(dictionary);
    settings["tracks"][name]["local_alignment"] = json!(file);
}
