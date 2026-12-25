use crate::cloud_asr::{CONDITION_PARAMETER, CONDITION_SCHEMA};
use crate::{Error, Result};
use otohane_plan::observation::{MethodIdentity, ModelIdentity};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

pub(crate) const CTC_CONDITION_PARAMETER: &str = "ctc_conditions_v1";
const CTC_SCHEMA: &str = "otohane.ctc-emission-conditions.v1";
const PREP: &[&str] = &["filter", "window_policy"];
const ALIGN: &[&str] = &[
    "star_logp",
    "pads_s",
    "min_score",
    "max_mora_per_s",
    "window",
    "ctc",
];
const CTC: &[&str] = &[
    "device",
    "batch_size",
    "precision",
    "dtype",
    "attention_backend",
    "execution_version",
    "batch_policy",
    "normalization_dtype",
    "log_softmax_dtype",
    "emission_dtype",
    "core_frames_16k",
    "context_frames_16k",
    "stride_frames_16k",
    "receptive_field_frames_16k",
    "chunk_ownership",
    "resampler",
    "star_emission",
];
const CTC_OPTIONAL: &[&str] = &[
    "framewise_gap_evidence",
    "tf32",
    "cudnn_benchmark",
    "cudnn_deterministic",
    "cudnn_enabled",
    "cublas_workspace_config",
    "bf16_reduced_precision_reduction",
    "math_sdp_reduced_precision_reduction",
];
const G2P: &[&str] = &["g2p", "g2p_version", "g2p_options"];

fn object<'a>(v: &'a Value, name: &str) -> Result<&'a Map<String, Value>> {
    v.as_object()
        .ok_or_else(|| Error::value(format!("{name} must be an object")))
}
fn keys(obj: &Map<String, Value>, required: &[&str], optional: &[&str], name: &str) -> Result<()> {
    for key in required {
        if !obj.contains_key(*key) {
            return Err(Error::value(format!("{name}.{key} missing")));
        }
    }
    for key in obj.keys() {
        if !required.contains(&key.as_str()) && !optional.contains(&key.as_str()) {
            return Err(Error::value(format!("unclassified {name}.{key}")));
        }
    }
    Ok(())
}
fn select(
    obj: &Map<String, Value>,
    names: &[&str],
    optional: &[&str],
    name: &str,
) -> Result<Value> {
    let mut out = Map::new();
    for key in names {
        out.insert(
            (*key).into(),
            obj.get(*key)
                .ok_or_else(|| Error::value(format!("{name}.{key} missing")))?
                .clone(),
        );
    }
    for key in optional {
        if let Some(value) = obj.get(*key) {
            out.insert((*key).into(), value.clone());
        }
    }
    Ok(Value::Object(out))
}
fn canonicalize(value: &mut Value) {
    match value {
        Value::Object(map) => {
            for v in map.values_mut() {
                canonicalize(v);
            }
            map.sort_keys();
        }
        Value::Array(items) => {
            for v in items {
                canonicalize(v);
            }
        }
        _ => (),
    }
}

fn execution_route(values: &Map<String, Value>, batch: &str, stage: &str) -> Result<()> {
    if !values["device"]
        .as_str()
        .is_some_and(|value| !value.trim().is_empty())
    {
        return Err(Error::value(format!(
            "{stage}.device must be a nonempty string"
        )));
    }
    if !values[batch].as_u64().is_some_and(|size| size > 0) {
        return Err(Error::value(format!(
            "{stage}.{batch} must be a positive integer"
        )));
    }
    Ok(())
}

fn check_emission(emission: &Map<String, Value>) -> Result<()> {
    keys(emission, CTC, CTC_OPTIONAL, "emission")?;
    if emission
        .get("framewise_gap_evidence")
        .is_some_and(|value| !value.is_boolean())
    {
        return Err(Error::value("framewise_gap_evidence must be a boolean"));
    }
    execution_route(emission, "batch_size", "emission")
}

pub fn validate_conditions(value: &Value) -> Result<Value> {
    let root = object(value, "conditions")?;
    if root.get("schema").and_then(Value::as_str) != Some(CONDITION_SCHEMA) {
        return Err(Error::value("unknown condition schema"));
    }
    keys(
        root,
        &["schema", "cloud_asr", "audio_prep", "aligner"],
        &[],
        "conditions",
    )?;
    crate::cloud_asr::validate_descriptor(&root["cloud_asr"])?;
    keys(
        object(&root["audio_prep"], "audio_prep")?,
        PREP,
        &[],
        "audio_prep",
    )?;
    let aligner = object(&root["aligner"], "aligner")?;
    let mut expected = ALIGN.to_vec();
    expected.extend(["emission", "g2p"]);
    keys(aligner, &expected, &[], "aligner")?;
    let emission = object(&aligner["emission"], "emission")?;
    check_emission(emission)?;
    keys(object(&aligner["g2p"], "g2p")?, G2P, &[], "g2p")?;
    let mut result = value.clone();
    canonicalize(&mut result);
    Ok(result)
}

pub fn conditions_from_worker(identity: &Value) -> Result<Value> {
    let root = object(identity, "identity")?;
    keys(
        root,
        &["cloud_asr", "audio_prep", "aligner"],
        &[],
        "identity",
    )?;
    let prep = object(&root["audio_prep"], "audio_prep")?;
    keys(
        prep,
        PREP,
        &[
            "ffmpeg_sha256",
            "input16k_sha256",
            "prepared_pcm_sha256",
            "samples_16k",
        ],
        "audio_prep",
    )?;
    let align = object(&root["aligner"], "aligner")?;
    keys(
        align,
        ALIGN,
        &[
            "emission",
            "emission_sha256",
            "g2p",
            "ctc_threads",
            "torch",
            "numpy",
            "python",
        ],
        "aligner",
    )?;
    let ctc = object(
        align
            .get("emission")
            .ok_or_else(|| Error::value("aligner.emission missing"))?,
        "emission",
    )?;
    let ctc = emission_condition_values(ctc)?;
    let g2p = object(
        align
            .get("g2p")
            .ok_or_else(|| Error::value("aligner.g2p missing"))?,
        "g2p",
    )?;
    keys(g2p, G2P, &["g2p_dictionary_digest"], "g2p")?;
    for (name, value) in [
        ("emission_sha256", align.get("emission_sha256")),
        ("input16k_sha256", prep.get("input16k_sha256")),
        ("prepared_pcm_sha256", prep.get("prepared_pcm_sha256")),
    ] {
        if let Some(value) = value {
            if !value.as_str().is_some_and(crate::digest::is_sha256_hex) {
                return Err(Error::value(format!("invalid output digest {name}")));
            }
        }
    }
    let mut align_conditions = object(&select(align, ALIGN, &[], "aligner")?, "aligner")?.clone();
    align_conditions.insert("emission".into(), ctc);
    align_conditions.insert("g2p".into(), select(g2p, G2P, &[], "g2p")?);
    validate_conditions(
        &json!({"schema":CONDITION_SCHEMA,"cloud_asr":root["cloud_asr"],"audio_prep":select(prep,PREP,&[],"audio_prep")?,"aligner":align_conditions}),
    )
}

fn emission_condition_values(emission: &Map<String, Value>) -> Result<Value> {
    let mut optional = CTC_OPTIONAL.to_vec();
    optional.extend([
        "name",
        "model_file_digest",
        "runtime_os_build",
        "deterministic_algorithms",
        "threads",
        "torch_build_digest",
        "cuda_version",
        "cudnn_version",
        "gpu_name",
        "gpu_capability",
        "gpu_total_memory",
        "cuda_identity",
    ]);
    keys(emission, CTC, &optional, "emission")?;
    select(emission, CTC, CTC_OPTIONAL, "emission")
}

fn validate_ctc_conditions(value: &Value) -> Result<Value> {
    let root = object(value, "CTC conditions")?;
    keys(
        root,
        &["schema", "model_sample_rate", "emission"],
        &[],
        "CTC conditions",
    )?;
    if root["schema"] != CTC_SCHEMA
        || !root["model_sample_rate"]
            .as_u64()
            .is_some_and(|value| value > 0 && value <= u64::from(u32::MAX))
    {
        return Err(Error::value(
            "invalid CTC condition schema or model sample rate",
        ));
    }
    let emission = object(&root["emission"], "emission")?;
    check_emission(emission)?;
    if !emission["stride_frames_16k"]
        .as_u64()
        .is_some_and(|value| value > 0 && value <= u64::from(u32::MAX))
    {
        return Err(Error::value("invalid CTC stride condition"));
    }
    let mut result = value.clone();
    canonicalize(&mut result);
    Ok(result)
}

pub fn ctc_conditions_from_worker(identity: &Value, model_sample_rate: u32) -> Result<Value> {
    let emission = emission_condition_values(object(identity, "emission identity")?)?;
    validate_ctc_conditions(
        &json!({"schema":CTC_SCHEMA,"model_sample_rate":model_sample_rate,"emission":emission}),
    )
}

pub(crate) fn ctc_method_conditions(method: &MethodIdentity) -> Result<Value> {
    let raw = method
        .parameters
        .get(CTC_CONDITION_PARAMETER)
        .ok_or_else(|| Error::value("ctc_conditions_v1 missing"))?;
    validate_ctc_conditions(&serde_json::from_str(raw)?)
}

/// Older recordings use their stored frame winners, including any stored wildcard.
pub(crate) fn framewise_gap_evidence(method: &MethodIdentity) -> Result<bool> {
    if !method.parameters.contains_key(CTC_CONDITION_PARAMETER) {
        return Ok(true);
    }
    let conditions = ctc_method_conditions(method)?;
    Ok(conditions["emission"]["framewise_gap_evidence"]
        .as_bool()
        .unwrap_or(true))
}

pub(crate) fn ctc_method_projection(method: &MethodIdentity) -> Result<Option<Value>> {
    let Some(ModelIdentity::Known { sha256: model }) = method.models.get("ctc") else {
        return Ok(None);
    };
    if method.models.len() != 1 {
        return Err(Error::value(
            "CTC emission key requires exactly one CTC model identity",
        ));
    }
    let params = &method.parameters;
    if params
        .keys()
        .any(|key| ![CTC_CONDITION_PARAMETER, "preprocessing"].contains(&key.as_str()))
    {
        return Err(Error::value("unclassified CTC emission method parameter"));
    }
    let preprocessing = params
        .get("preprocessing")
        .ok_or_else(|| Error::value("CTC preprocessing is missing"))?;
    let implementation = &method.implementation;
    Ok(Some(json!({
        "implementation":{"id":implementation.id().as_str(),"version":implementation.version(),"hash":implementation.hash().to_hex()},
        "model_ctc":model.to_hex(),
        "conditions":ctc_method_conditions(method)?,
        "preprocessing":preprocessing
    })))
}

pub fn method_projection(method: &MethodIdentity) -> Result<Option<Value>> {
    if method.implementation.id().as_str() != crate::cloud_asr::ALIGNED_SCHEMA
        || !method.parameters.contains_key(CONDITION_PARAMETER)
    {
        return Err(Error::value("ASR implementation and conditions mismatch"));
    }
    let Some(models) = method
        .models
        .iter()
        .map(|(name, model)| match model {
            ModelIdentity::Known { sha256 } if sha256.as_bytes() != &[0; 32] => {
                Some((name, sha256.to_hex()))
            }
            _ => None,
        })
        .collect::<Option<BTreeMap<_, _>>>()
    else {
        return Ok(None);
    };
    if models.len() != 3
        || ["ctc", "g2p", "ffmpeg"]
            .iter()
            .any(|name| !models.contains_key(&(*name).to_owned()))
    {
        return Ok(None);
    }
    let params = &method.parameters;
    for key in params.keys() {
        if ![
            CONDITION_PARAMETER,
            "preprocessing",
            "worker_identity",
            "worker_provenance",
        ]
        .contains(&key.as_str())
        {
            return Err(Error::value(format!("unclassified method parameter {key}")));
        }
    }
    let conditions: Value = serde_json::from_str(
        params
            .get(CONDITION_PARAMETER)
            .ok_or_else(|| Error::value("ASR conditions missing"))?,
    )
    .map_err(|_| Error::value("ASR conditions must be JSON"))?;
    let conditions = validate_conditions(&conditions)?;
    if let Some(identity) = params.get("worker_identity") {
        let identity: Value = serde_json::from_str(identity)
            .map_err(|_| Error::value("worker_identity must be JSON"))?;
        if conditions_from_worker(&identity)? != conditions {
            return Err(Error::value("worker identity conditions mismatch"));
        }
    }
    let preprocessing = params
        .get("preprocessing")
        .ok_or_else(|| Error::value("preprocessing missing"))?;
    let implementation = &method.implementation;
    let mut value = json!({"implementation":{"id":implementation.id().as_str(),"version":implementation.version(),"hash":implementation.hash().to_hex()},"conditions":conditions,"preprocessing":preprocessing,"models":models});
    canonicalize(&mut value);
    Ok(Some(value))
}
