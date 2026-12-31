use super::{worker_provenance, Binding};
use crate::{conditions, replay::ReplayStore, Error, Result};
use otohane_plan::{
    interval::SourceRange,
    observation::{
        CtcEmissions, CtcFrame, MethodIdentity, ModelIdentity, Observation, ObservationOrigin,
        ObservationValue,
    },
    snapshot::{ContentHash, InputSnapshot},
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const EMISSION_SCHEMA: &str = "otohane.phoneme-ctc.v1.emission";

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawEmissions {
    pub schema: String,
    pub labels: Vec<String>,
    pub blank_index: usize,
    #[serde(skip)]
    pub rows: Vec<Vec<f32>>,
    pub matrix_sha256: ContentHash,
    pub model_sha256: ContentHash,
    pub source_sha256: ContentHash,
    pub sample_rate: u32,
    pub source_frames: i64,
    pub stride: u32,
    pub model_sample_rate: u32,
    pub worker_identity: Value,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct ReplayHeader {
    key: ContentHash,
    emission: RawEmissions,
}

pub fn live_ctc_emissions(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    raw: &RawEmissions,
) -> Result<Observation> {
    bind_emission(snapshot, binding, method, ObservationOrigin::Live, raw)
}

fn bind_emission(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    origin: ObservationOrigin,
    raw: &RawEmissions,
) -> Result<Observation> {
    let audio = binding.audio(snapshot)?;
    if raw.schema != EMISSION_SCHEMA
        || raw.sample_rate != audio.clock().rate().hz()
        || raw.source_frames != audio.media().frames()
        || raw.stride == 0
        || raw.model_sample_rate == 0
    {
        return Err(Error::value("emission geometry or schema mismatch"));
    }
    if audio.sha256() != raw.source_sha256 {
        return Err(Error::value("emission source digest mismatch"));
    }
    if method.models.get("ctc")
        != Some(&ModelIdentity::Known {
            sha256: raw.model_sha256,
        })
        || raw.worker_identity["model_file_digest"].as_str()
            != Some(raw.model_sha256.to_hex().as_str())
    {
        return Err(Error::value("emission model mismatch"));
    }
    let actual =
        conditions::ctc_conditions_from_worker(&raw.worker_identity, raw.model_sample_rate)?;
    if actual != conditions::ctc_method_conditions(method)?
        || actual["emission"]["stride_frames_16k"].as_u64() != Some(u64::from(raw.stride))
    {
        return Err(Error::value("CTC worker conditions mismatch"));
    }
    let mut digest = Sha256::new();
    let mut frames = Vec::with_capacity(raw.rows.len());
    for (index, row) in raw.rows.iter().enumerate() {
        if row.len() != raw.labels.len() {
            return Err(Error::value("emission matrix shape mismatch"));
        }
        for value in row {
            digest.update(value.to_le_bytes());
        }
        let start = crate::asr_alignment::source_frame(raw, index, false)?;
        let end = crate::asr_alignment::source_frame(raw, index + 1, false)?;
        frames.push(CtcFrame {
            range: SourceRange::from_values(audio.clock(), start, end)?,
            log_probs: row.iter().copied().map(f64::from).collect(),
        });
    }
    if ContentHash::from(digest) != raw.matrix_sha256 {
        return Err(Error::value("emission matrix digest mismatch"));
    }
    let provenance = worker_provenance(&json!({"aligner":{
        "emission":raw.worker_identity,
        "emission_sha256":raw.matrix_sha256.to_hex()
    }}))?;
    binding.observed(
        snapshot,
        method,
        origin,
        provenance,
        ObservationValue::CtcEmissions(CtcEmissions {
            labels: raw.labels.clone(),
            blank_index: raw.blank_index,
            frames,
        }),
    )
}

pub fn ctc_replay_key(
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<ContentHash>> {
    binding.replay_key(
        snapshot,
        conditions::ctc_method_projection(method)?,
        "otohane.ctc-emission-cache.v1",
    )
}

pub fn publish_ctc_replay(
    store: &ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    observation: &Observation,
    raw: &RawEmissions,
) -> Result<Option<ContentHash>> {
    let Some(method) = observation
        .method()
        .filter(|_| observation.can_reuse_cache())
    else {
        return Ok(None);
    };
    if &live_ctc_emissions(snapshot, binding, method, raw)? != observation {
        return Err(Error::value("CTC cache payload differs from observed data"));
    }
    let key = ctc_replay_key(snapshot, binding, method)?
        .ok_or_else(|| Error::value("unknown model cannot cache"))?;
    let mut payload = serde_json::to_vec(&json!({"key":key.to_hex(),"emission":raw}))?;
    payload.push(b'\n');
    for row in &raw.rows {
        for &value in row {
            payload.extend_from_slice(&value.to_le_bytes());
        }
    }
    if let Some(first) = store.publish_or_restore(
        &key.to_hex(),
        &payload,
        json!({"format":"bound-ctc-emission"}),
    )? {
        let (first, _) = decode_ctc(&first, snapshot, binding, method, key)?;
        if first.state() != observation.state() {
            return Err(crate::replay::changed_result());
        }
    }
    Ok(Some(key))
}

pub fn load_ctc_replay(
    store: &ReplayStore,
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
) -> Result<Option<(Observation, RawEmissions)>> {
    let Some(key) = ctc_replay_key(snapshot, binding, method)? else {
        return Ok(None);
    };
    store
        .restore(&key.to_hex())?
        .map(|payload| decode_ctc(&payload, snapshot, binding, method, key))
        .transpose()
}

fn decode_ctc(
    payload: &[u8],
    snapshot: &InputSnapshot,
    binding: &Binding,
    method: &MethodIdentity,
    key: ContentHash,
) -> Result<(Observation, RawEmissions)> {
    let split = payload
        .iter()
        .position(|&byte| byte == b'\n')
        .ok_or_else(|| Error::value("missing CTC replay header"))?;
    let header: ReplayHeader = serde_json::from_slice(&payload[..split])?;
    if header.key != key {
        return Err(Error::value("CTC replay key mismatch"));
    }
    let mut raw = header.emission;
    let data = &payload[split + 1..];
    let row_bytes = raw
        .labels
        .len()
        .checked_mul(4)
        .filter(|&width| width != 0)
        .ok_or_else(|| Error::value("invalid CTC replay width"))?;
    if data.is_empty() || data.len() > 1024 * 1024 * 1024 || !data.len().is_multiple_of(row_bytes) {
        return Err(Error::value("invalid CTC replay matrix byte count"));
    }
    raw.rows = data
        .chunks_exact(row_bytes)
        .map(|row| {
            row.as_chunks::<4>()
                .0
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect()
        })
        .collect();
    let observation = bind_emission(
        snapshot,
        binding,
        method,
        ObservationOrigin::Replay { cache_key: key },
        &raw,
    )?;
    Ok((observation, raw))
}
