use super::{worker_provenance, Binding};
use crate::{
    asr_alignment::AlignedAsrDocument, cloud_asr::ALIGNED_SCHEMA, conditions,
    observation_windows::ObservationPreparation, replay::ReplayStore, Error, Result,
};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        asr_position_from_metrics, AsrSegment, AsrTranscript, MethodIdentity, Observation,
        ObservationOrigin, ObservationValue, UnalignedText,
    },
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const REPLAY_SCHEMA: &str = "otohane.bound-observation-replay.v2";

pub fn live_asr(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    document: &AlignedAsrDocument,
) -> Result<Observation> {
    if document.source_sha256 != binding.audio(snapshot)?.sha256() {
        return Err(Error::value("source digest mismatch"));
    }
    bind_asr(
        snapshot,
        binding,
        method,
        ObservationOrigin::Live,
        document.as_value(),
    )
}

fn bind_asr(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    origin: ObservationOrigin,
    document: &Value,
) -> Result<Observation> {
    let audio = binding.audio(snapshot)?;
    let preparation = check_geometry(document, audio)?;
    check_identity(&document["identity"], method, &preparation)?;
    let provenance = worker_provenance(&document["identity"])?;
    let transcript = transcript(document, audio, &preparation)?;
    binding.observed(
        snapshot,
        method,
        origin,
        provenance,
        ObservationValue::Asr(transcript),
    )
}

fn check_geometry(document: &Value, audio: &AudioIdentity) -> Result<ObservationPreparation> {
    let rate = u64::from(audio.clock().rate().hz());
    let frames = audio.media().frames();
    if document["schema"] != ALIGNED_SCHEMA
        || document["source_sample_rate"].as_u64() != Some(rate)
        || document["source_frames"].as_i64() != Some(frames)
    {
        return Err(Error::value("worker source geometry or schema mismatch"));
    }
    let preparation: ObservationPreparation =
        serde_json::from_value(document["preparation"].clone())
            .map_err(|_| Error::value("worker preparation missing or invalid"))?;
    preparation.validate()?;
    if preparation.source_sample_rate != rate || preparation.source_frames as i64 != frames {
        return Err(Error::value("worker preparation geometry mismatch"));
    }
    Ok(preparation)
}

fn check_identity(
    identity: &Value,
    method: &MethodIdentity,
    preparation: &ObservationPreparation,
) -> Result<()> {
    let expected = conditions::method_projection(method)?
        .ok_or_else(|| Error::value("invalid cloud ASR method models"))?;
    let aligner = &identity["aligner"];
    let audio_prep = &identity["audio_prep"];
    for (label, model, digest) in [
        ("CTC", "ctc", &aligner["emission"]["model_file_digest"]),
        ("g2p", "g2p", &aligner["g2p"]["g2p_dictionary_digest"]),
        ("ffmpeg", "ffmpeg", &audio_prep["ffmpeg_sha256"]),
    ] {
        if expected["models"][model] != *digest {
            return Err(Error::value(format!("{label} identity mismatch")));
        }
    }
    if audio_prep["ffmpeg_sha256"] != preparation.ffmpeg_sha256
        || audio_prep["filter"] != preparation.filter
        || audio_prep["samples_16k"].as_u64() != Some(preparation.samples_16k)
        || audio_prep["window_policy"] != serde_json::to_value(&preparation.window_policy)?
        || audio_prep["prepared_pcm_sha256"] != preparation.prepared_pcm_sha256
        || !audio_prep["input16k_sha256"]
            .as_str()
            .is_some_and(otohane_foundation::digest::is_sha256_hex)
    {
        return Err(Error::value("worker preparation identity mismatch"));
    }
    if expected["conditions"] != conditions::conditions_from_worker(identity)? {
        return Err(Error::value("worker conditions mismatch"));
    }
    Ok(())
}

fn transcript(
    document: &Value,
    audio: &AudioIdentity,
    preparation: &ObservationPreparation,
) -> Result<AsrTranscript> {
    let range =
        |start, end| SourceRange::from_values(audio.clock(), start, end).map_err(Error::from);
    let segments = document["units"]
        .as_array()
        .ok_or_else(|| Error::value("worker units missing"))?
        .iter()
        .map(|unit| segment(unit, range))
        .collect::<Result<_>>()?;
    let windows = document["transcript_windows"]
        .as_array()
        .ok_or_else(|| Error::value("raw transcript windows missing"))?;
    if windows.len() != preparation.windows_16k.len() {
        return Err(Error::value(
            "transcript windows differ from the preparation",
        ));
    }
    let mut unaligned = Vec::new();
    for (index, (window, (&prepared, &(start, end)))) in windows
        .iter()
        .zip(
            preparation
                .windows_16k
                .iter()
                .zip(&preparation.windows_source),
        )
        .enumerate()
    {
        let text = text(window)?;
        let sample = |key| {
            window[key]
                .as_u64()
                .ok_or_else(|| Error::value("invalid 16 kHz transcript window"))
        };
        let samples = (sample("start_sample")?, sample("end_sample")?);
        let ordinal = window["window"]
            .as_u64()
            .ok_or_else(|| Error::value("transcript window ordinal missing"))?;
        if ordinal != index as u64 || samples != prepared {
            return Err(Error::value(
                "transcript window differs from the preparation",
            ));
        }
        if !text.trim().is_empty() {
            unaligned.push(UnalignedText {
                text,
                window: range(start as i64, end as i64)?,
            });
        }
    }
    let unplaced: Vec<[i64; 2]> = serde_json::from_value(document["unplaced_ranges"].clone())?;
    let unplaced = unplaced
        .into_iter()
        .map(|[start, end]| range(start, end))
        .collect::<Result<_>>()?;
    let spans = |ranges| DisjointSpans::new(audio.clock(), ranges).map_err(Error::from);
    Ok(AsrTranscript {
        coverage: spans(vec![range(0, audio.media().frames())?])?,
        segments,
        unaligned,
        unplaced_ranges: Some(spans(unplaced)?),
    })
}

fn segment(unit: &Value, range: impl Fn(i64, i64) -> Result<SourceRange>) -> Result<AsrSegment> {
    let score = unit["score"]
        .as_f64()
        .ok_or_else(|| Error::value("ASR unit score missing or invalid"))?;
    let speed = match unit.get("mora_per_s") {
        Some(Value::Null) => None,
        Some(speed) => Some(
            speed
                .as_f64()
                .ok_or_else(|| Error::value("ASR unit speed invalid"))?,
        ),
        None => return Err(Error::value("ASR unit speed missing")),
    };
    let frame = |key| {
        unit[key]
            .as_i64()
            .ok_or_else(|| Error::value("invalid source frame"))
    };
    Ok(AsrSegment {
        text: text(unit)?,
        range: range(frame("start_frame")?, frame("end_frame")?)?,
        position: asr_position_from_metrics(score, speed),
    })
}

fn text(raw: &Value) -> Result<String> {
    raw["text"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::value("missing text"))
}

pub fn replay_key(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<ContentHash>> {
    binding.replay_key(
        snapshot,
        conditions::method_projection(method)?,
        "otohane.observation-method-cache.v4",
    )
}

pub fn publish_replay(
    store: &ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    observation: &Observation,
    document: &AlignedAsrDocument,
) -> Result<Option<ContentHash>> {
    let Some(method) = observation
        .method()
        .filter(|_| observation.can_reuse_cache())
    else {
        return Ok(None);
    };
    if &live_asr(snapshot, binding, method, document)? != observation {
        return Err(Error::value("cache payload differs from observed data"));
    }
    let key = replay_key(snapshot, binding, method)?
        .ok_or_else(|| Error::value("unknown model cannot cache"))?;
    let source = document.source_sha256;
    let document = document.as_value();
    let payload = json!({
        "schema":REPLAY_SCHEMA,
        "key":key.to_hex(),"source_sha256":source.to_hex(),
        "document_sha256":document_sha256(document)?,"document":document,
    });
    if let Some(first) = store.publish_or_restore(
        &key.to_hex(),
        &serde_json::to_vec(&payload)?,
        json!({"format":"bound-observation"}),
    )? {
        let first = decode_replay(&first, snapshot, binding, method, key)?;
        if first.state() != observation.state() {
            return Err(crate::replay::changed_result());
        }
    }
    Ok(Some(key))
}

pub fn load_replay(
    store: &ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<Observation>> {
    let Some(key) = replay_key(snapshot, binding, method)? else {
        return Ok(None);
    };
    store
        .restore(&key.to_hex())?
        .map(|bytes| decode_replay(&bytes, snapshot, binding, method, key))
        .transpose()
}

fn decode_replay(
    bytes: &[u8],
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    key: ContentHash,
) -> Result<Observation> {
    let payload: Value = serde_json::from_slice(bytes)?;
    if payload["key"] != key.to_hex()
        || payload["source_sha256"] != binding.audio(snapshot)?.sha256().to_hex()
    {
        return Err(Error::value("replay binding mismatch"));
    }
    let document = &payload["document"];
    if document["schema"] != ALIGNED_SCHEMA || !document["unplaced_ranges"].is_array() {
        return Err(Error::value(
            "replay ASR v2 document or unplaced ranges missing",
        ));
    }
    if payload["schema"] != REPLAY_SCHEMA
        || payload["document_sha256"] != document_sha256(document)?
    {
        return Err(Error::value("replay document SHA or schema mismatch"));
    }
    bind_asr(
        snapshot,
        binding,
        method,
        ObservationOrigin::Replay { cache_key: key },
        document,
    )
}

fn document_sha256(document: &Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(document)?)
    ))
}
