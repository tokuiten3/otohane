use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DECISIONS_SCHEMA_VERSION: &str = "otohane.decisions.v1";
pub const GAIN_REFERENCE_SCHEMA_VERSION: &str = "otohane.gain-reference.v1";
pub const DEFAULT_PEAK_CEILING_DBFS: f64 = -1.0;

#[derive(Clone, Copy, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct GainReference {
    pub schema: GainReferenceSchema,
    pub voice_median_lufs: f64,
    pub output_lufs: f64,
    pub peak_ceiling_dbfs: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub enum GainReferenceSchema {
    #[default]
    #[serde(rename = "otohane.gain-reference.v1")]
    V1,
}

impl GainReference {
    pub fn new(
        voice_median_lufs: f64,
        output_lufs: f64,
        peak_ceiling_dbfs: f64,
    ) -> crate::Result<Self> {
        if !voice_median_lufs.is_finite()
            || !output_lufs.is_finite()
            || !peak_ceiling_dbfs.is_finite()
            || peak_ceiling_dbfs > 0.0
        {
            return Err(crate::Error::Invalid("invalid gain reference values"));
        }
        Ok(Self {
            schema: GainReferenceSchema::V1,
            voice_median_lufs,
            output_lufs,
            peak_ceiling_dbfs,
        })
    }

    pub fn track_gain_db(&self, track_lufs: f64, track_peak_dbfs: f64) -> crate::Result<f64> {
        if !track_lufs.is_finite() || !track_peak_dbfs.is_finite() {
            return Err(crate::Error::Invalid("non-finite track loudness or peak"));
        }
        let gain_db = self.output_lufs - track_lufs;
        if track_peak_dbfs + gain_db > self.peak_ceiling_dbfs + 1e-6 {
            return Err(crate::Error::Invalid("gain_reference_unreachable"));
        }
        Ok((gain_db * 10.0).round() / 10.0)
    }
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SeOverride {
    pub label: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    pub context_fingerprint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gain_db: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct ScriptBindings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recording_dialogue_sha256: Option<String>,
    pub line_ids: BTreeMap<String, String>,
    pub se_ids: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct FindingAcceptance {
    pub finding_id: String,
    pub fingerprint: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct HeardLineAttribution {
    pub line_id: String,
    pub segment_id: String,
    pub heard: String,
    pub note: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TrackDecisions {
    pub schema: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ledger: Option<serde_json::Value>,
    #[serde(default)]
    pub se_overrides: BTreeMap<String, SeOverride>,
    #[serde(default)]
    pub script_bindings: ScriptBindings,
    #[serde(default)]
    pub accepted_findings: Vec<FindingAcceptance>,
    #[serde(default)]
    pub heard_lines: Vec<HeardLineAttribution>,
}

impl Default for TrackDecisions {
    fn default() -> Self {
        Self {
            schema: DECISIONS_SCHEMA_VERSION.to_owned(),
            ledger: None,
            se_overrides: BTreeMap::new(),
            script_bindings: ScriptBindings::default(),
            accepted_findings: Vec::new(),
            heard_lines: Vec::new(),
        }
    }
}
