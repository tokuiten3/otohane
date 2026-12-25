use crate::{Error, Result};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrSegment, AsrTranscript, MethodIdentity, ModelIdentity, Observation, ObservationAbsence,
        ObservationFailure, ObservationFailureKind, ObservationInput, ObservationKind,
        ObservationOrigin, ObservationProvenance, ObservationProvenanceInput, ObservationState,
        ObservationSubject, ObservationValue, UnalignedText,
    },
    snapshot::{ContentHash, InputSnapshot},
};
use serde_json::Value;
use sha2::{Digest, Sha256};

mod alignment;
mod ctc;
pub mod dialogue;
pub mod gaps;
mod line_reading;
pub use alignment::align_ctc;
pub use ctc::{
    ctc_replay_key, live_ctc_emissions, load_ctc_replay, publish_ctc_replay, RawEmissions,
};
pub use line_reading::{check_line_reading, LineReadingCheck, LineReadingMatch};

#[derive(Clone)]
pub struct Binding {
    pub id: String,
    pub snapshot_id: ContentHash,
    pub subject: ObservationSubject,
}

pub enum Attempt<T> {
    NotRequested,
    NotApplicable(String),
    Failed {
        method: MethodIdentity,
        kind: ObservationFailureKind,
        origin: ObservationOrigin,
        code: String,
        reason: String,
    },
    Succeeded {
        method: MethodIdentity,
        origin: ObservationOrigin,
        payload: T,
    },
}

impl<T> Attempt<T> {}

fn plan_error(error: otohane_plan::Error) -> Error {
    Error::value(error.to_string())
}
fn bind(
    snapshot: &InputSnapshot,
    binding: Binding,
    requested: ObservationKind,
    attempt: Attempt<ObservationValue>,
    provenance: Option<ObservationProvenance>,
) -> Result<Observation> {
    let (method, origin, state) = match attempt {
        Attempt::NotRequested => (
            None,
            None,
            ObservationState::NotObserved {
                requested,
                reason: ObservationAbsence::NotRequested,
            },
        ),
        Attempt::NotApplicable(reason) => (
            None,
            None,
            ObservationState::NotObserved {
                requested,
                reason: ObservationAbsence::NotApplicable { reason },
            },
        ),
        Attempt::Failed {
            method,
            kind,
            origin,
            code,
            reason,
        } => (
            Some(method),
            Some(origin),
            ObservationState::Failed {
                requested,
                failure: ObservationFailure { kind, code, reason },
            },
        ),
        Attempt::Succeeded {
            method,
            origin,
            payload,
        } => {
            if payload.kind() != requested {
                return Err(Error::value("provider returned the wrong observation kind"));
            }
            (
                Some(method),
                Some(origin),
                ObservationState::Observed(payload),
            )
        }
    };
    Observation::new(
        ObservationInput {
            provenance,
            id: binding.id,
            snapshot_id: binding.snapshot_id,
            subject: binding.subject,
            method,
            origin,
            state,
        },
        snapshot,
    )
    .map_err(plan_error)
}

pub enum AsrResponse<'a> {
    Native(&'a crate::asr_alignment::AlignedAsrDocument),
    Replay(&'a ReplayEvidence),
}
fn worker_provenance(identity: &Value) -> Result<ObservationProvenance> {
    let mut environment = std::collections::BTreeMap::new();
    for (section, fields) in [
        ("aligner", &["ctc_threads", "torch", "numpy", "python"][..]),
        (
            "emission",
            &[
                "runtime_os_build",
                "device",
                "batch_size",
                "threads",
                "torch_build_digest",
                "cuda_version",
                "cudnn_version",
                "gpu_name",
                "gpu_capability",
                "gpu_total_memory",
                "cuda_identity",
            ][..],
        ),
    ] {
        let object = if section == "emission" {
            &identity["aligner"]["emission"]
        } else {
            &identity[section]
        };
        for field in fields {
            if let Some(value) = object.get(*field) {
                let display = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                if !display.trim().is_empty() {
                    environment.insert(format!("{section}.{field}"), display);
                }
            }
        }
    }
    let mut output_hashes = std::collections::BTreeMap::new();
    for (name, value) in [
        ("emission_sha256", &identity["aligner"]["emission_sha256"]),
        (
            "input16k_sha256",
            &identity["audio_prep"]["input16k_sha256"],
        ),
        (
            "prepared_pcm_sha256",
            &identity["audio_prep"]["prepared_pcm_sha256"],
        ),
    ] {
        if !value.is_null() {
            let digest = value
                .as_str()
                .ok_or_else(|| Error::value("invalid output digest"))?;
            output_hashes.insert(
                name.into(),
                ContentHash::parse_hex(digest).map_err(plan_error)?,
            );
        }
    }
    ObservationProvenance::new(ObservationProvenanceInput {
        environment,
        output_hashes,
        raw_identity: Some(serde_json::to_string(identity)?),
    })
    .map_err(plan_error)
}
fn worker_document<'a>(response: &'a AsrResponse<'a>, source_hash: &str) -> Result<&'a Value> {
    match response {
        AsrResponse::Native(document) => {
            if document.source_sha256.to_hex() != source_hash {
                return Err(Error::value("source digest mismatch"));
            }
            Ok(document.as_value())
        }
        AsrResponse::Replay(evidence) => {
            if evidence.source.to_hex() != source_hash {
                return Err(Error::value("replay source mismatch"));
            }
            Ok(&evidence.document)
        }
    }
}
fn range(raw: &Value, subject: SourceRange) -> Result<SourceRange> {
    let number = |key| {
        raw[key]
            .as_i64()
            .ok_or_else(|| Error::value("invalid source frame"))
    };
    SourceRange::from_values(
        subject.clock(),
        number("start_frame")?,
        number("end_frame")?,
    )
    .map_err(plan_error)
}
fn text(raw: &Value, key: &str) -> Result<String> {
    raw[key]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| Error::value(format!("missing {key}")))
}

pub fn asr(
    snapshot: &InputSnapshot,
    binding: Binding,
    attempt: Attempt<AsrResponse<'_>>,
) -> Result<Observation> {
    let mut provenance = None;
    let converted = match attempt {
        Attempt::Succeeded {
            method,
            origin,
            payload,
        } => {
            let audio = snapshot
                .audio(binding.subject.role)
                .ok_or_else(|| Error::value("source audio missing"))?;
            match (&payload, origin) {
                (AsrResponse::Replay(evidence), ObservationOrigin::Replay { cache_key })
                    if evidence.key == cache_key
                        && evidence.key
                            == replay_key(snapshot, &binding, &method)?
                                .ok_or_else(|| Error::value("unknown model cannot replay"))? => {}
                (AsrResponse::Native(_), ObservationOrigin::Live) => (),
                _ => return Err(Error::value("observation origin mismatch")),
            }
            let doc = worker_document(&payload, &audio.sha256().to_hex())?;
            if doc["schema"] != crate::cloud_asr::ALIGNED_SCHEMA
                || doc["source_sample_rate"].as_u64() != Some(u64::from(audio.clock().rate().hz()))
                || doc["source_frames"].as_i64() != Some(audio.media().frames())
            {
                return Err(Error::value("worker source geometry or schema mismatch"));
            }
            let preparation: crate::observation_windows::ObservationPreparation =
                serde_json::from_value(doc["preparation"].clone())
                    .map_err(|_| Error::value("worker preparation missing or invalid"))?;
            preparation.validate()?;
            if preparation.source_sample_rate != u64::from(audio.clock().rate().hz())
                || preparation.source_frames as i64 != audio.media().frames()
            {
                return Err(Error::value("worker preparation geometry mismatch"));
            }
            crate::conditions::method_projection(&method)?
                .ok_or_else(|| Error::value("invalid cloud ASR method models"))?;
            let ctc = method
                .models
                .get("ctc")
                .ok_or_else(|| Error::value("CTC identity missing from method"))?;
            if doc["identity"]["aligner"]["emission"]["model_file_digest"].as_str()
                != Some(
                    match ctc {
                        ModelIdentity::Known { sha256: value } => value.to_hex(),
                        ModelIdentity::Unknown { .. } => {
                            return Err(Error::value("CTC model identity unknown"))
                        }
                    }
                    .as_str(),
                )
            {
                return Err(Error::value("CTC identity mismatch"));
            }
            for (name, value) in [
                (
                    "g2p",
                    &doc["identity"]["aligner"]["g2p"]["g2p_dictionary_digest"],
                ),
                ("ffmpeg", &doc["identity"]["audio_prep"]["ffmpeg_sha256"]),
            ] {
                let recorded = method
                    .models
                    .get(name)
                    .ok_or_else(|| Error::value(format!("{name} identity missing from method")))?;
                if value.as_str()
                    != Some(
                        match recorded {
                            ModelIdentity::Known { sha256: value } => value.to_hex(),
                            ModelIdentity::Unknown { .. } => {
                                return Err(Error::value("worker model identity unknown"))
                            }
                        }
                        .as_str(),
                    )
                {
                    return Err(Error::value(format!("{name} identity mismatch")));
                }
            }
            let audio_prep = &doc["identity"]["audio_prep"];
            if audio_prep["ffmpeg_sha256"] != preparation.ffmpeg_sha256
                || audio_prep["filter"] != preparation.filter
                || audio_prep["samples_16k"].as_u64() != Some(preparation.samples_16k)
                || audio_prep["window_policy"] != serde_json::to_value(&preparation.window_policy)?
                || audio_prep["prepared_pcm_sha256"] != preparation.prepared_pcm_sha256
                || !audio_prep["input16k_sha256"]
                    .as_str()
                    .is_some_and(crate::digest::is_sha256_hex)
            {
                return Err(Error::value("worker preparation identity mismatch"));
            }
            let expected: Value = serde_json::from_str(
                method
                    .parameters
                    .get(crate::cloud_asr::CONDITION_PARAMETER)
                    .ok_or_else(|| Error::value("ASR conditions missing"))?,
            )
            .map_err(|_| Error::value("invalid ASR conditions"))?;
            if crate::conditions::validate_conditions(&expected)?
                != crate::conditions::conditions_from_worker(&doc["identity"])?
            {
                return Err(Error::value("worker conditions mismatch"));
            }
            provenance = Some(worker_provenance(&doc["identity"])?);
            let units = doc["units"]
                .as_array()
                .ok_or_else(|| Error::value("worker units missing"))?;
            let mut segments = Vec::with_capacity(units.len());
            for unit in units {
                let score = unit["score"]
                    .as_f64()
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| Error::value("ASR unit score missing or invalid"))?;
                let speed = match unit.get("mora_per_s") {
                    Some(Value::Null) => None,
                    Some(speed) => Some(
                        speed
                            .as_f64()
                            .filter(|n| n.is_finite())
                            .ok_or_else(|| Error::value("ASR unit speed invalid"))?,
                    ),
                    None => return Err(Error::value("ASR unit speed missing")),
                };
                let position = otohane_plan::observation::asr_position_from_metrics(score, speed);
                segments.push(AsrSegment {
                    text: text(unit, "text")?,
                    range: range(unit, binding.subject.range)?,

                    position,
                });
            }
            let windows = doc["transcript_windows"]
                .as_array()
                .ok_or_else(|| Error::value("raw transcript windows missing"))?;
            if windows.len() != preparation.windows_16k.len() {
                return Err(Error::value(
                    "transcript windows differ from the preparation",
                ));
            }
            let mut unaligned = Vec::new();
            let mut observed_windows = Vec::new();
            for (index, window) in windows.iter().enumerate() {
                let value = text(window, "text")?;
                let sample = |key| {
                    window[key]
                        .as_u64()
                        .ok_or_else(|| Error::value("invalid 16 kHz transcript window"))
                };
                let (a, b) = (sample("start_sample")?, sample("end_sample")?);
                let ordinal = window["window"]
                    .as_u64()
                    .ok_or_else(|| Error::value("transcript window ordinal missing"))?;
                if ordinal != index as u64 || (a, b) != preparation.windows_16k[index] {
                    return Err(Error::value(
                        "transcript window differs from the preparation",
                    ));
                }
                let (source_start, source_end) = preparation.windows_source[index];
                let start = i64::try_from(source_start)
                    .map_err(|_| Error::value("transcript window overflow"))?;
                let end = i64::try_from(source_end)
                    .map_err(|_| Error::value("transcript window overflow"))?;
                let window =
                    SourceRange::from_values(audio.clock(), start, end).map_err(plan_error)?;
                observed_windows.push(window);
                if !value.trim().is_empty() {
                    unaligned.push(UnalignedText {
                        text: value,
                        window,
                    });
                }
            }
            observed_windows.sort_by_key(|r| r.start().value());
            let mut union: Vec<SourceRange> = Vec::new();
            for window in observed_windows {
                if let Some(last) = union.last_mut() {
                    if window.start().value() <= last.end().value() {
                        *last = SourceRange::from_values(
                            audio.clock(),
                            last.start().value(),
                            last.end().value().max(window.end().value()),
                        )
                        .map_err(plan_error)?;
                        continue;
                    }
                }
                union.push(window);
            }
            let coverage = DisjointSpans::new(audio.clock(), union).map_err(plan_error)?;
            let bounds: Vec<[i64; 2]> = serde_json::from_value(doc["unplaced_ranges"].clone())?;
            let unplaced = bounds
                .into_iter()
                .map(|[start, end]| {
                    SourceRange::from_values(audio.clock(), start, end).map_err(plan_error)
                })
                .collect::<Result<Vec<_>>>()?;
            Attempt::Succeeded {
                method,
                origin,
                payload: ObservationValue::Asr(AsrTranscript {
                    coverage,
                    segments,
                    unaligned,
                    unplaced_ranges: Some(
                        DisjointSpans::new(audio.clock(), unplaced).map_err(plan_error)?,
                    ),
                }),
            }
        }
        Attempt::NotRequested => Attempt::NotRequested,
        Attempt::NotApplicable(reason) => Attempt::NotApplicable(reason),
        Attempt::Failed {
            method,
            kind,
            origin,
            code,
            reason,
        } => Attempt::Failed {
            method,
            kind,
            origin,
            code,
            reason,
        },
    };
    bind(
        snapshot,
        binding,
        ObservationKind::Asr,
        converted,
        provenance,
    )
}

pub struct ReplayEvidence {
    document: Value,
    key: ContentHash,
    source: ContentHash,
}

impl ReplayEvidence {
    pub fn document(&self) -> &Value {
        &self.document
    }
}

pub fn replay_key(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<ContentHash>> {
    scoped_replay_key(
        snapshot,
        binding,
        crate::conditions::method_projection(method)?,
        "otohane.observation-method-cache.v4",
    )
}

fn scoped_replay_key(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method_projection: Option<Value>,
    schema: &str,
) -> Result<Option<ContentHash>> {
    let Some(method_projection) = method_projection else {
        return Ok(None);
    };
    if snapshot.identity() != binding.snapshot_id {
        return Err(Error::value("snapshot mismatch"));
    }
    let audio = snapshot
        .audio(binding.subject.role)
        .ok_or_else(|| Error::value("source audio missing"))?;
    if binding.subject.media_id.as_ref() != Some(audio.media().id())
        || !snapshot
            .bundle()
            .extent()
            .contains(binding.subject.range)
            .map_err(plan_error)?
    {
        return Err(Error::value("source binding mismatch"));
    }
    let identity = serde_json::json!({"schema":schema, "source_sha256":audio.sha256().to_hex(), "source_range":[binding.subject.range.start().value(),binding.subject.range.end().value()], "sample_rate":audio.clock().rate().hz(), "method":method_projection});
    let digest = format!("{:x}", Sha256::digest(serde_json::to_vec(&identity)?));
    Ok(Some(ContentHash::parse_hex(&digest).map_err(plan_error)?))
}

pub fn publish_replay(
    store: &crate::replay::ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    observation: &Observation,
    document: &crate::asr_alignment::AlignedAsrDocument,
) -> Result<Option<ContentHash>> {
    if !observation.can_reuse_cache() {
        return Ok(None);
    }
    if observation.snapshot_id() != snapshot.identity()
        || observation.subject() != &binding.subject
        || observation.method() != Some(method)
        || observation.origin() != Some(ObservationOrigin::Live)
    {
        return Err(Error::value("observation cache binding mismatch"));
    }
    let source = snapshot
        .audio(binding.subject.role)
        .ok_or_else(|| Error::value("source audio missing"))?
        .sha256();
    let reconstructed = asr(
        snapshot,
        binding.clone(),
        Attempt::Succeeded {
            method: method.clone(),
            origin: ObservationOrigin::Live,
            payload: AsrResponse::Native(document),
        },
    )?;
    if &reconstructed != observation {
        return Err(Error::value("cache payload differs from observed data"));
    }
    let key = replay_key(snapshot, binding, method)?
        .ok_or_else(|| Error::value("unknown model cannot cache"))?;
    let document = document.as_value();
    let payload = serde_json::json!({
        "schema":"otohane.bound-observation-replay.v2",
        "key":key.to_hex(),"source_sha256":source.to_hex(),
        "document_sha256":replay_document_sha(document)?,"document":document,
    });
    if let Some(first) = store.publish_or_restore(
        &key.to_hex(),
        &serde_json::to_vec(&payload)?,
        serde_json::json!({"format":"bound-observation"}),
    )? {
        let first = decode_replay(&first, key, source)?;
        let cached = asr(
            snapshot,
            binding.clone(),
            Attempt::Succeeded {
                method: method.clone(),
                origin: ObservationOrigin::Replay { cache_key: key },
                payload: AsrResponse::Replay(&first),
            },
        )?;
        if cached.state() != observation.state() {
            return Err(crate::replay::changed_result());
        }
    }
    Ok(Some(key))
}

pub fn load_replay(
    store: &crate::replay::ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<ReplayEvidence>> {
    let key = match replay_key(snapshot, binding, method)? {
        Some(key) => key,
        None => return Ok(None),
    };
    let Some((bytes, _)) = store.restore(&key.to_hex())? else {
        return Ok(None);
    };
    let source = snapshot
        .audio(binding.subject.role)
        .ok_or_else(|| Error::value("source audio missing"))?
        .sha256();
    let evidence = decode_replay(&bytes, key, source)?;
    Ok(Some(evidence))
}

fn decode_replay(bytes: &[u8], key: ContentHash, source: ContentHash) -> Result<ReplayEvidence> {
    let payload: Value = serde_json::from_slice(bytes)?;
    if payload["key"] != key.to_hex() || payload["source_sha256"] != source.to_hex() {
        return Err(Error::value("replay binding mismatch"));
    }
    let document = payload
        .get("document")
        .filter(|value| {
            value["schema"] == crate::cloud_asr::ALIGNED_SCHEMA
                && value["unplaced_ranges"].is_array()
        })
        .ok_or_else(|| Error::value("replay ASR v2 document or unplaced ranges missing"))?;
    match payload["schema"].as_str() {
        Some("otohane.bound-observation-replay.v2")
            if payload["document_sha256"] == replay_document_sha(document)? => {}
        _ => return Err(Error::value("replay document SHA or schema mismatch")),
    }
    Ok(ReplayEvidence {
        document: document.clone(),
        key,
        source,
    })
}

fn replay_document_sha(document: &Value) -> Result<String> {
    Ok(format!(
        "{:x}",
        Sha256::digest(serde_json::to_vec(document)?)
    ))
}
