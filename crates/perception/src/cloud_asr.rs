use crate::{Error, Result};
use otohane_foundation::config::{
    machine::{gemini_accepts_thinking_level, valid_asr_model_name},
    AsrProviderKind,
};
use otohane_foundation::digest::is_sha256_hex;
use serde_json::Value;
use std::net::IpAddr;

mod client;
mod key;
pub mod windows;
pub use client::Client;
pub(crate) use key::read_key;

pub const EXTERNAL_RESPONSE_SCHEMA: &str = "otohane.asr-response.v1";
pub const TRANSCRIPT_SCHEMA: &str = "otohane.cloud-asr-transcript.v1";
pub const ALIGNED_SCHEMA: &str = "otohane.cloud-asr-ctc.v1";
pub const EXECUTION_CONTRACT: &str = "otohane.perception-cloud-asr.v1";
pub const CONDITION_PARAMETER: &str = "cloud_asr_conditions_v1";
pub const CONDITION_SCHEMA: &str = "otohane.cloud-asr-conditions.v1";

fn unprompted(value: &Value) -> bool {
    value["prompt_sha256"].is_null() && value["thinking_level"].is_null()
}

fn valid_base_url(value: &str) -> bool {
    reqwest::Url::parse(value).is_ok_and(|url| {
        let loopback = url.host_str().is_some_and(|host| {
            host == "localhost"
                || host
                    .trim_matches(['[', ']'])
                    .parse::<IpAddr>()
                    .is_ok_and(|address| address.is_loopback())
        });
        url.has_host()
            && (url.scheme() == "https" || (url.scheme() == "http" && loopback))
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none()
    })
}

pub(crate) fn validate_descriptor(value: &Value) -> Result<()> {
    if value["provider"] == "external"
        && value["model"] == EXTERNAL_RESPONSE_SCHEMA
        && value["language"] == "ja"
        && value["transcript_sha256"]
            .as_str()
            .is_some_and(is_sha256_hex)
        && value.as_object().is_some_and(|obj| obj.len() == 4)
    {
        return Ok(());
    }
    const FIELDS: [&str; 6] = [
        "provider",
        "model",
        "base_url",
        "language",
        "prompt_sha256",
        "thinking_level",
    ];
    let valid = value.as_object().is_some_and(|obj| {
        obj.len() == FIELDS.len() && FIELDS.iter().all(|key| obj.contains_key(*key))
    }) && value["language"] == "ja"
        && match (value["provider"].as_str(), value["model"].as_str()) {
            (Some("openai"), Some(model)) => {
                valid_asr_model_name(AsrProviderKind::Openai, model)
                    && value["base_url"].is_null()
                    && unprompted(value)
            }
            (Some("openai-compatible"), Some(model)) => {
                valid_asr_model_name(AsrProviderKind::OpenaiCompatible, model)
                    && value["base_url"].as_str().is_some_and(valid_base_url)
                    && unprompted(value)
            }
            (Some("gemini"), Some(model)) => {
                valid_asr_model_name(AsrProviderKind::Gemini, model)
                    && value["base_url"].is_null()
                    && value["prompt_sha256"].as_str().is_some_and(is_sha256_hex)
                    && if gemini_accepts_thinking_level(model) {
                        matches!(
                            value["thinking_level"].as_str(),
                            Some("minimal" | "low" | "medium" | "high")
                        )
                    } else {
                        value["thinking_level"].is_null()
                    }
            }
            _ => false,
        };
    if !valid {
        return Err(Error::value("invalid cloud ASR descriptor"));
    }
    Ok(())
}
