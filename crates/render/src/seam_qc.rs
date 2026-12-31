use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use otohane_dsp::seam_level::{
    self, SeamLevels, SEAM_FLOOR_SECONDS, SEAM_FLOOR_STEP_DB, SEAM_LEVEL_STEP_DB,
};
use otohane_plan::{
    decisions::Severity,
    measurement::{Finding, FiniteValue, MeasurementResult, MeasurementState, RenderScope},
    snapshot::{ContentHash, InputSnapshot},
    timeline::{FadeChoice, TimelineIr},
    Result,
};

use crate::build_cache::{sha256_json, BuildCache, CacheKind};
use crate::physical_qc::{
    finding, method_identity, IdentifiedPcm, StereoVoice, OUTPUT_CHANNELS, OUTPUT_RATE,
};
use crate::types::RenderMeasurement;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct CachedSeamMeasurement {
    seam: usize,
    program_frame: i64,
    levels: SeamLevels,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeamStep {
    pub program_frame: i64,
    pub before_db: FiniteValue,
    pub after_db: FiniteValue,
    pub step_db: FiniteValue,
}

pub fn check_voice_seams_with_identity(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_hash: ContentHash,
    voice: &IdentifiedPcm,
    voice_identity_sha256: Option<&str>,
) -> Result<Vec<MeasurementResult<SeamStep>>> {
    let hash = voice.sha256();
    let method = method_identity("voice-seam-level")?;
    let pcm = voice.stereo_voice(ir);
    let positions = crate::types::voice_joins_across_silence(ir)
        .filter(|(_, left, right)| {
            left.material().bundle().edit().id() != right.material().bundle().edit().id()
                || left.source().end() != right.source().start()
        })
        .map(|(index, _, right)| (index, right.program().start().value()));
    let identity = voice_identity_sha256
        .map(str::to_owned)
        .unwrap_or_else(|| ir_hash.to_hex());

    let cache_key = sha256_json(&key_document(
        hash,
        &identity,
        otohane_foundation::product_code::current(),
    ))
    .map_err(|_| otohane_plan::Error::Invalid("voice seam cache key"))?;
    let cache = BuildCache::from_env();
    let cached: BTreeMap<_, _> = cache
        .as_ref()
        .and_then(|c| {
            c.load::<Vec<CachedSeamMeasurement>>(CacheKind::VoiceQc, &cache_key, SCHEMA)
                .ok()
        })
        .into_iter()
        .flat_map(|hit| hit.value)
        .map(|m| ((m.seam, m.program_frame), m.levels))
        .collect();
    let report = RenderMeasurement::new(snapshot, ir, ir_hash, hash, method)?;
    let mut fresh = Vec::new();
    let mut out = Vec::new();
    for (seam, frame) in positions {
        let cached_levels = cached.get(&(seam, frame)).copied();
        let levels = if cached_levels.is_some() {
            cached_levels
        } else {
            pcm.map(|pcm| measure_at(pcm, frame as usize))
                .transpose()?
                .flatten()
                .inspect(|levels| {
                    fresh.push(CachedSeamMeasurement {
                        seam,
                        program_frame: frame,
                        levels: *levels,
                    });
                })
        };
        for metric in [StepKind::Level, StepKind::Floor] {
            let (check, cal, threshold) = metric.contract();
            let context = report.seam(
                seam,
                check,
                true,
                [
                    ("contract", cal),
                    (
                        "rounding",
                        "round1 on the signed difference before comparison",
                    ),
                ],
            )?;
            let mut findings = Vec::new();
            let state = match levels {
                None => MeasurementState::Unmeasured {
                    reason: "voice PCM geometry or numeric measurement is invalid".into(),
                },
                Some(levels) => match metric.values(levels) {
                    (Some(before), Some(after), Some(step)) => {
                        if step.abs() > threshold {
                            findings.push(finding(
                                &context,
                                &seam.to_string(),
                                Severity::Review,
                                format!(
                                    "{check} changes by {step:+.1} dB at program frame {frame}"
                                ),
                            )?);
                        }
                        MeasurementState::Measured(SeamStep {
                            program_frame: frame,
                            before_db: FiniteValue::new(before)?,
                            after_db: FiniteValue::new(after)?,
                            step_db: FiniteValue::new(step)?,
                        })
                    }
                    _ => MeasurementState::NotApplicable {
                        reason: "the signal does not meet both measurement window conditions"
                            .into(),
                    },
                },
            };
            out.push(MeasurementResult::new(context, state, findings)?);
        }
    }
    if let (Some(cache), false) = (&cache, fresh.is_empty()) {
        let _ = cache.store(
            CacheKind::VoiceQc,
            &cache_key,
            SCHEMA,
            &hash.to_hex(),
            &fresh,
            &[],
        );
    }
    Ok(out)
}

fn measure_at(pcm: StereoVoice<'_>, frame: usize) -> Result<Option<SeamLevels>> {
    let span = (f64::from(OUTPUT_RATE) * SEAM_FLOOR_SECONDS).round() as usize;
    let start = frame.saturating_sub(span);
    let data = pcm.mono(start..frame.saturating_add(span).min(pcm.len()))?;
    let (before, after) = data.split_at(frame - start);
    Ok(seam_level::measure(before, after, f64::from(OUTPUT_RATE)))
}

pub const FADE_CHECK: &str = "voice.seam.fade-choice";
pub const COVERED_BY: &str = "review_covered_by";
pub const COVERED_BY_FINGERPRINT: &str = "review_covered_by_fingerprint";

pub(crate) fn check_fade_choices(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_hash: ContentHash,
    voice: &IdentifiedPcm,
    covers: &BTreeMap<usize, &Finding>,
) -> Result<Vec<MeasurementResult<FadeChoice>>> {
    let reviewed = ir
        .seams()
        .iter()
        .filter_map(|seam| {
            seam.choice
                .filter(|choice| choice.review_required)
                .map(|choice| (seam, choice))
        })
        .collect::<Vec<_>>();
    if reviewed.is_empty() {
        return Ok(vec![]);
    }
    let hash = voice.sha256();
    let method = method_identity("fade-choice-review")?;
    let report = RenderMeasurement::new(snapshot, ir, ir_hash, hash, method)?;
    reviewed
        .into_iter()
        .map(|(seam, choice)| {
            let index = seam.boundary_index;
            let cover = covers
                .get(&index)
                .map(|cover| (cover.id().as_str(), cover.fingerprint().to_hex()));
            let covered_by = cover.iter().flat_map(|(id, fingerprint)| {
                [
                    (COVERED_BY, *id),
                    (COVERED_BY_FINGERPRINT, fingerprint.as_str()),
                ]
            });
            let context = report.context(
                RenderScope::Seam(index),
                format!("voice.seam.{index}.fade-choice"),
                FADE_CHECK,
                false,
                [("contract", "CAL-10")].into_iter().chain(covered_by),
            )?;
            let fallback = choice
                .fallback
                .ok_or(otohane_plan::Error::Invalid("fade review has no reason"))?;
            let review = finding(
                &context,
                &index.to_string(),
                if cover.is_some() {
                    Severity::Report
                } else {
                    Severity::Review
                },
                format!("{} at program frame {}", fallback.reason(), seam.at.value()),
            )?;
            MeasurementResult::new(context, MeasurementState::Measured(choice), vec![review])
        })
        .collect()
}

#[derive(Clone, Copy)]
enum StepKind {
    Level,
    Floor,
}

impl StepKind {
    fn contract(self) -> (&'static str, &'static str, f64) {
        match self {
            Self::Level => ("level-step", "CAL-19", SEAM_LEVEL_STEP_DB),
            Self::Floor => ("floor-step", "CAL-20", SEAM_FLOOR_STEP_DB),
        }
    }

    fn values(self, levels: SeamLevels) -> (Option<f64>, Option<f64>, Option<f64>) {
        match self {
            Self::Level => (
                levels.level_before_db,
                levels.level_after_db,
                levels.level_step_db(),
            ),
            Self::Floor => (
                levels.floor_before_db,
                levels.floor_after_db,
                levels.floor_step_db(),
            ),
        }
    }
}

#[cfg(test)]
mod tests;

const SCHEMA: &str = "otohane.voice-seam-measurements.v1";
fn key_document(
    hash: otohane_plan::snapshot::ContentHash,
    identity: &str,
    product_code: &str,
) -> serde_json::Value {
    serde_json::json!({
        "schema":SCHEMA,
        "voice_pcm_sha256":hash.to_hex(),
        "voice_identity_sha256":identity,
        "sample_rate":OUTPUT_RATE,
        "channels":OUTPUT_CHANNELS,
        "product_code":product_code,
    })
}
#[test]
fn cache_identity_is_stable() {
    assert_eq!(
        sha256_json(&key_document(
            otohane_plan::snapshot::ContentHash::of(b"pcm"),
            "timeline",
            "product"
        ))
        .unwrap(),
        "c41023170f6c9c619a5c41ac552e28b11c2e8ae7cb60bdb8cb50d2311800e9c1"
    );
}
