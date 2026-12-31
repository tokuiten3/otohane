use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub const DECISIONS_SCHEMA_VERSION: &str = "otohane.decisions.v1";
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
    pub fn targets(&self, lufs: f64) -> bool {
        (self.output_lufs - lufs).abs() <= 1e-6
    }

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
        let quantized = (gain_db * 10.0).round() / 10.0;
        let quantized = if quantized == 0.0 { 0.0 } else { quantized };
        if !quantized.is_finite() || track_peak_dbfs + quantized > self.peak_ceiling_dbfs + 1e-6 {
            return Err(crate::Error::Invalid("gain_reference_unreachable"));
        }
        Ok(quantized)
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
    #[serde(default)]
    pub next_se_id: u64,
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

impl TrackDecisions {
    pub fn ledger_canonical_bytes(&self) -> crate::Result<Vec<u8>> {
        let canonical = self.ledger.as_ref().map(canonicalize_json_value);
        serde_json::to_vec(&canonical)
            .map_err(|_| crate::Error::Invalid("failed to serialize canonical ledger"))
    }

    pub fn se_overrides_canonical_bytes(&self) -> crate::Result<Vec<u8>> {
        let mut normalized = BTreeMap::new();
        for (key, item) in &self.se_overrides {
            normalized.insert(
                key.as_str(),
                SeOverride {
                    label: item.label.clone(),
                    anchor_id: item.anchor_id.clone(),
                    context_fingerprint: item.context_fingerprint.clone(),
                    gain_db: normalize_optional_finite(item.gain_db)?,
                    pan: normalize_optional_finite(item.pan)?,
                },
            );
        }
        serde_json::to_vec(&normalized)
            .map_err(|_| crate::Error::Invalid("failed to serialize canonical se_overrides"))
    }

    pub fn script_bindings_canonical_bytes(&self) -> crate::Result<Vec<u8>> {
        serde_json::to_vec(&self.script_bindings)
            .map_err(|_| crate::Error::Invalid("failed to serialize canonical script_bindings"))
    }
}

fn normalize_optional_finite(value: Option<f64>) -> crate::Result<Option<f64>> {
    match value {
        Some(v) if !v.is_finite() => Err(crate::Error::Invalid(
            "non-finite numeric value in se_overrides",
        )),
        Some(0.0) => Ok(Some(0.0)),
        other => Ok(other),
    }
}

fn canonicalize_json_value(value: &serde_json::Value) -> serde_json::Value {
    match value {
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
            value.clone()
        }
        serde_json::Value::Number(number) => {
            if number
                .as_f64()
                .is_some_and(|v| v == 0.0 && v.is_sign_negative())
            {
                serde_json::Number::from_f64(0.0)
                    .map_or_else(|| value.clone(), serde_json::Value::Number)
            } else {
                value.clone()
            }
        }
        serde_json::Value::Array(items) => {
            serde_json::Value::Array(items.iter().map(canonicalize_json_value).collect())
        }
        serde_json::Value::Object(map) => {
            let mut entries: Vec<_> = map.iter().collect();
            entries.sort_by_key(|(key, _)| *key);
            let mut ordered = serde_json::Map::with_capacity(entries.len());
            for (key, entry) in entries {
                ordered.insert(key.clone(), canonicalize_json_value(entry));
            }
            serde_json::Value::Object(ordered)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Error;

    #[test]
    fn gain_reference_enforces_peak_ceiling_and_rejects_overflow() {
        let reference =
            GainReference::new(-26.0, -23.0, DEFAULT_PEAK_CEILING_DBFS).expect("valid reference");

        assert_eq!(
            reference
                .track_gain_db(-26.0, -5.0)
                .expect("safe gain below ceiling"),
            3.0
        );
        assert_eq!(
            reference
                .track_gain_db(-26.0, -4.0)
                .expect("exact ceiling boundary"),
            3.0
        );

        let overflow = reference.track_gain_db(-26.0, -3.9);
        assert_eq!(overflow, Err(Error::Invalid("gain_reference_unreachable")));

        let large_overflow = reference.track_gain_db(-30.0, -5.0);
        assert_eq!(
            large_overflow,
            Err(Error::Invalid("gain_reference_unreachable"))
        );

        let quantized_overflow = reference.track_gain_db(-26.06, -4.06);
        assert_eq!(
            quantized_overflow,
            Err(Error::Invalid("gain_reference_unreachable"))
        );

        assert!(reference.track_gain_db(f64::NAN, -5.0).is_err());
        assert!(reference.track_gain_db(-26.0, f64::INFINITY).is_err());
        assert!(GainReference::new(-26.0, -23.0, 0.1).is_err());
        assert!(GainReference::new(f64::NAN, -23.0, -1.0).is_err());
    }

    #[test]
    fn canonicalize_json_value_normalizes_negative_zero() {
        let neg = TrackDecisions {
            ledger: Some(serde_json::json!({ "offset": -0.0, "nested": [-0.0, 0.0] })),
            ..TrackDecisions::default()
        };
        let pos = TrackDecisions {
            ledger: Some(serde_json::json!({ "offset": 0.0, "nested": [0.0, 0.0] })),
            ..TrackDecisions::default()
        };
        assert_eq!(
            neg.ledger_canonical_bytes().expect("neg"),
            pos.ledger_canonical_bytes().expect("pos")
        );
    }

    #[test]
    fn track_decisions_four_sections_produce_independent_canonical_bytes() {
        let base = TrackDecisions {
            schema: DECISIONS_SCHEMA_VERSION.to_owned(),
            ledger: Some(serde_json::json!({
                "segments": [1, 2],
                "allocations": { "b": 2, "a": 1 }
            })),
            se_overrides: BTreeMap::from([(
                "door-1".to_owned(),
                SeOverride {
                    label: "ドア開閉".to_owned(),
                    anchor_id: Some("door-1".to_owned()),
                    context_fingerprint: "fp-1".to_owned(),
                    gain_db: Some(-0.0),
                    pan: Some(-0.25),
                },
            )]),
            script_bindings: ScriptBindings {
                recording_dialogue_sha256: Some("a".repeat(64)),
                line_ids: BTreeMap::from([("L001".to_owned(), "old-1".to_owned())]),
                se_ids: BTreeMap::from([("SE001".to_owned(), "door-1".to_owned())]),
                next_se_id: 2,
            },
            accepted_findings: Vec::new(),
            heard_lines: Vec::new(),
        };

        let base_ledger = base.ledger_canonical_bytes().expect("base ledger");
        let base_se = base.se_overrides_canonical_bytes().expect("base se");
        let base_bindings = base
            .script_bindings_canonical_bytes()
            .expect("base bindings");

        let mut reordered_ledger = base.clone();
        reordered_ledger.ledger = Some(serde_json::json!({
            "allocations": { "a": 1, "b": 2 },
            "segments": [1, 2]
        }));
        assert_eq!(
            reordered_ledger
                .ledger_canonical_bytes()
                .expect("reordered ledger"),
            base_ledger
        );

        let mut with_verdict_and_attestation = base.clone();
        with_verdict_and_attestation
            .accepted_findings
            .push(FindingAcceptance {
                finding_id: "F-1".to_owned(),
                fingerprint: "fp-finding".to_owned(),
                reason: "reviewed".to_owned(),
            });
        with_verdict_and_attestation
            .heard_lines
            .push(HeardLineAttribution {
                line_id: "L001".to_owned(),
                segment_id: "seg-1".to_owned(),
                heard: "おはよう".to_owned(),
                note: "clear".to_owned(),
            });
        assert_eq!(
            with_verdict_and_attestation
                .ledger_canonical_bytes()
                .expect("ledger unaffected"),
            base_ledger
        );
        assert_eq!(
            with_verdict_and_attestation
                .se_overrides_canonical_bytes()
                .expect("se unaffected"),
            base_se
        );
        assert_eq!(
            with_verdict_and_attestation
                .script_bindings_canonical_bytes()
                .expect("bindings unaffected"),
            base_bindings
        );

        let mut se_changed = base.clone();
        if let Some(entry) = se_changed.se_overrides.get_mut("door-1") {
            entry.gain_db = Some(-3.0);
        }
        assert_eq!(
            se_changed.ledger_canonical_bytes().expect("se ledger"),
            base_ledger
        );
        assert_ne!(
            se_changed
                .se_overrides_canonical_bytes()
                .expect("se changed"),
            base_se
        );
        assert_eq!(
            se_changed
                .script_bindings_canonical_bytes()
                .expect("se bindings"),
            base_bindings
        );

        let mut ledger_changed = base.clone();
        ledger_changed.ledger = Some(serde_json::json!({ "segments": [1, 2, 3] }));
        assert_ne!(
            ledger_changed
                .ledger_canonical_bytes()
                .expect("ledger changed"),
            base_ledger
        );
        assert_eq!(
            ledger_changed
                .se_overrides_canonical_bytes()
                .expect("ledger se"),
            base_se
        );
        assert_eq!(
            ledger_changed
                .script_bindings_canonical_bytes()
                .expect("ledger bindings"),
            base_bindings
        );

        let mut bindings_changed = base.clone();
        bindings_changed
            .script_bindings
            .line_ids
            .insert("L002".to_owned(), "old-2".to_owned());
        assert_eq!(
            bindings_changed
                .ledger_canonical_bytes()
                .expect("bindings ledger"),
            base_ledger
        );
        assert_eq!(
            bindings_changed
                .se_overrides_canonical_bytes()
                .expect("bindings se"),
            base_se
        );
        assert_ne!(
            bindings_changed
                .script_bindings_canonical_bytes()
                .expect("bindings changed"),
            base_bindings
        );

        let mut positive_zero = base.clone();
        if let Some(entry) = positive_zero.se_overrides.get_mut("door-1") {
            entry.gain_db = Some(0.0);
        }
        assert_eq!(
            positive_zero
                .se_overrides_canonical_bytes()
                .expect("normalized zero"),
            base_se
        );

        let mut non_finite = base;
        if let Some(entry) = non_finite.se_overrides.get_mut("door-1") {
            entry.gain_db = Some(f64::NAN);
        }
        assert!(non_finite.se_overrides_canonical_bytes().is_err());
    }
}
