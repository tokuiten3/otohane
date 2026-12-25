use crate::{
    decisions::Id,
    measurement::{
        FiniteValue, MeasurementResult, MeasurementScope, MeasurementState, RenderScope,
    },
    se::GainDb,
    snapshot::InputSnapshot,
    Error, Result,
};
use std::collections::BTreeSet;

pub const VOCABULARY_REFERENCE_LUFS: f64 = -34.46;

pub fn common_from_mix_peak(measured_peak: f64, measurement_gain_db: f64) -> Result<f64> {
    if !measured_peak.is_finite()
        || measured_peak <= 0.
        || measured_peak >= 1. - 1. / 8_388_608.
        || !measurement_gain_db.is_finite()
    {
        return Err(Error::Invalid("silent or clipped mix peak measurement"));
    }
    let db = (-1. - 20. * measured_peak.log10() + measurement_gain_db) * 10.;
    let gain = db.floor() / 10.;
    if !(-30.0..=30.0).contains(&gain) {
        return Err(Error::OutOfBounds);
    }
    Ok(gain)
}

pub fn vocabulary_word_gain(
    vocabulary_gain_db: f64,
    voice_median_lufs: f64,
    reference_lufs: f64,
) -> Result<f64> {
    let word_db = vocabulary_gain_db + (voice_median_lufs - reference_lufs);
    if !word_db.is_finite() {
        return Err(Error::Invalid("nonfinite SE vocabulary gain"));
    }
    Ok(word_db)
}

#[derive(Debug, Clone, PartialEq)]
pub struct RetainedVoice {
    pub integrated_lufs: FiniteValue,
    pub sample_peak_dbfs: FiniteValue,
}
#[derive(Debug, Clone)]
pub struct TrackMeasurement<'a> {
    pub snapshot: &'a InputSnapshot,
    pub measurement: &'a MeasurementResult<RetainedVoice>,
    pub audible: bool,
}
#[derive(Debug, Clone, PartialEq)]
pub struct TrackGain {
    pub track_id: Id,
    pub offset_db: f64,
    pub voice_gain: GainDb,
}
#[derive(Debug, Clone, PartialEq)]
pub struct GainPlan {
    pub median_lufs: f64,
    pub common_gain: GainDb,
    pub tracks: Vec<TrackGain>,
}
#[derive(Debug, Clone, PartialEq)]
pub enum GainOutcome {
    Ready(GainPlan),
    InvalidInputs {
        issues: Vec<GainInputIssue>,
    },
    CommonOutOfRange {
        track_id: Id,
        requested_db: f64,
        clamped_quantized_db: f64,
    },
    VoiceOutOfRange {
        track_id: Id,
        gain_db: f64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GainInputIssue {
    NoExpectedTracks,
    DuplicateExpectedTrack { track_id: Id },
    MissingTrack { track_id: Id },
    DuplicateMeasurement { track_id: Id },
    UnexpectedTrack { track_id: Id },
    WrongWork { track_id: Id, actual_work_id: Id },
    TargetMismatch { track_id: Id },
    StopFinding { track_id: Id },
    Unmeasured { track_id: Id, reason: String },
    NotApplicable { track_id: Id, reason: String },
    Inaudible { track_id: Id },
}

pub fn plan(
    work_id: &Id,
    expected_track_ids: &[Id],
    tracks: &[TrackMeasurement<'_>],
) -> Result<GainOutcome> {
    let mut issues = Vec::new();
    let mut expected = BTreeSet::new();
    if expected_track_ids.is_empty() {
        issues.push(GainInputIssue::NoExpectedTracks);
    }
    for track_id in expected_track_ids {
        if !expected.insert(track_id.clone()) {
            issues.push(GainInputIssue::DuplicateExpectedTrack {
                track_id: track_id.clone(),
            });
        }
    }
    let mut ids = BTreeSet::new();
    let mut present = BTreeSet::new();
    let mut values = Vec::with_capacity(tracks.len());
    for t in tracks {
        let binding = t.snapshot.source_binding();
        let track_id = binding.track_id().clone();
        if !ids.insert(track_id.clone()) {
            issues.push(GainInputIssue::DuplicateMeasurement {
                track_id: track_id.clone(),
            });
        }
        if !expected.contains(&track_id) {
            issues.push(GainInputIssue::UnexpectedTrack {
                track_id: track_id.clone(),
            });
        }
        if binding.work_id() != work_id {
            issues.push(GainInputIssue::WrongWork {
                track_id: track_id.clone(),
                actual_work_id: binding.work_id().clone(),
            });
        } else {
            present.insert(track_id.clone());
        }
        let ctx = t.measurement.context();
        if ctx.target().snapshot_id() != t.snapshot.identity()
            || ctx.target().scope() != &MeasurementScope::Rendered(RenderScope::Voice)
        {
            issues.push(GainInputIssue::TargetMismatch {
                track_id: track_id.clone(),
            });
        }
        if t.measurement.blocks_completion()
            && matches!(t.measurement.state(), MeasurementState::Measured(_))
        {
            issues.push(GainInputIssue::StopFinding {
                track_id: track_id.clone(),
            });
        }
        if !t.audible {
            issues.push(GainInputIssue::Inaudible {
                track_id: track_id.clone(),
            });
        }
        match t.measurement.state() {
            MeasurementState::Measured(v) => values.push((track_id, v, t.audible)),
            MeasurementState::Unmeasured { reason } => issues.push(GainInputIssue::Unmeasured {
                track_id,
                reason: reason.clone(),
            }),
            MeasurementState::NotApplicable { reason } => {
                issues.push(GainInputIssue::NotApplicable {
                    track_id,
                    reason: reason.clone(),
                })
            }
        }
    }
    for track_id in &expected {
        if !present.contains(track_id) {
            issues.push(GainInputIssue::MissingTrack {
                track_id: track_id.clone(),
            });
        }
    }
    if !issues.is_empty() {
        return Ok(GainOutcome::InvalidInputs { issues });
    }
    let mut levels: Vec<_> = values
        .iter()
        .map(|(_, v, _)| v.integrated_lufs.value())
        .collect();
    levels.sort_by(f64::total_cmp);
    let n = levels.len();
    let median = if n % 2 == 1 {
        0.0 + levels[n / 2]
    } else {
        (0.0 + levels[n / 2 - 1] + levels[n / 2]) / 2.0
    };
    if !median.is_finite() {
        return Err(Error::Overflow);
    }
    let mut offsets = Vec::with_capacity(n);
    for (id, v, audible) in values {
        let offset = quantize(median - v.integrated_lufs.value())?;
        let peak = v.sample_peak_dbfs.value() + offset;
        if !peak.is_finite() {
            return Err(Error::Overflow);
        }
        offsets.push((id, offset, peak, audible));
    }
    let winner = offsets
        .iter()
        .filter(|item| item.3)
        .max_by(|a, b| {
            a.2.partial_cmp(&b.2)
                .expect("finite peak")
                .then_with(|| b.0.cmp(&a.0))
        })
        .ok_or(Error::Invalid(
            "no retained audible program regions to derive gain from",
        ))?;
    let requested = -1.0 - winner.2;
    if !requested.is_finite() {
        return Err(Error::Overflow);
    }
    let clamped = requested.clamp(-30.0, 30.0);
    let common = quantize(clamped)?;
    if !(-30.0..=30.0).contains(&common) {
        return Err(Error::OutOfBounds);
    }
    if clamped != requested {
        return Ok(GainOutcome::CommonOutOfRange {
            track_id: winner.0.clone(),
            requested_db: requested,
            clamped_quantized_db: common,
        });
    }
    let mut result = Vec::with_capacity(n);
    for (track_id, offset_db, _, _) in offsets {
        let sum = common + offset_db;
        let voice_gain = quantize(sum)?;
        if !(-30.0..=30.0).contains(&sum) {
            return Ok(GainOutcome::VoiceOutOfRange {
                track_id,
                gain_db: sum,
            });
        }
        result.push(TrackGain {
            track_id,
            offset_db,
            voice_gain: GainDb::new(voice_gain)?,
        });
    }
    Ok(GainOutcome::Ready(GainPlan {
        median_lufs: median,
        common_gain: GainDb::new(common)?,
        tracks: result,
    }))
}

#[derive(Debug, Clone, PartialEq)]
pub struct SeGainLayers {
    pub net: GainDb,
    pub region: GainDb,
}
#[derive(Debug, Clone, PartialEq)]
pub struct SeTrackGains {
    pub fader: GainDb,
    pub placements: Vec<SeGainLayers>,
}

impl GainPlan {
    pub fn se_gain(&self, word_db: f64, layer_db: f64) -> Result<GainDb> {
        se_mix_gain(self.common_gain.db(), word_db, layer_db)
    }
}

pub fn se_mix_gain(common_db: f64, word_db: f64, layer_db: f64) -> Result<GainDb> {
    if !word_db.is_finite() || !layer_db.is_finite() {
        return Err(Error::Invalid("nonfinite SE gain"));
    }
    let instruction = if layer_db != 0.0 {
        word_db + layer_db
    } else {
        word_db
    };
    GainDb::new(decimal_sum(common_db, instruction)?)
}

pub fn split_net_gains(gains: &[GainDb]) -> Result<SeTrackGains> {
    if gains.is_empty() {
        return Ok(SeTrackGains {
            fader: GainDb::unity(),
            placements: vec![],
        });
    }
    let min = gains
        .iter()
        .map(|g| g.db())
        .reduce(f64::min)
        .expect("nonempty");
    let max = gains
        .iter()
        .map(|g| g.db())
        .reduce(f64::max)
        .expect("nonempty");
    let max_track_db = 40.0 * (127.0_f64 / 90.0).log10();
    let lower = (max - 30.0).max(-144.0);
    let upper = (min + 30.0).min(max_track_db);
    if lower > upper + 1e-9 {
        return Err(Error::Invalid("se_track_gain_unresolved"));
    }
    let preferred = lower.max(0.0_f64.min(upper));
    let fader = if representable_fader(preferred) {
        preferred
    } else {
        let first = ((lower - 1e-9) * 10.0).ceil() as i32;
        let last = ((upper + 1e-9) * 10.0).floor() as i32;
        (first..=last)
            .rev()
            .map(|tenths| f64::from(tenths) / 10.0)
            .find(|&db| representable_fader(db))
            .ok_or(Error::Invalid("se_track_gain_unresolved"))?
    };
    let mut result = Vec::with_capacity(gains.len());
    for &net in gains {
        let region = quantize(net.db() - fader)?;
        if !(-30.0..=30.0).contains(&region) {
            return Err(Error::OutOfBounds);
        }
        result.push(SeGainLayers {
            net,
            region: GainDb::new(region)?,
        });
    }
    Ok(SeTrackGains {
        fader: GainDb::new(fader)?,
        placements: result,
    })
}

fn representable_fader(db: f64) -> bool {
    let unity = f64::from(90_u32 << 24);
    let q24 = (unity * 10_f64.powf(db / 40.0)).round_ties_even();
    (1.0..=f64::from(127_u32 << 24)).contains(&q24)
        && (40.0 * (q24 / unity).log10() - db).abs() <= 1e-6
}

fn decimal(value: f64) -> Result<bigdecimal::BigDecimal> {
    if !value.is_finite() {
        return Err(Error::Invalid("nonfinite gain calculation"));
    }
    value.to_string().parse().map_err(|_| Error::Overflow)
}

fn rounded_tenth(value: bigdecimal::BigDecimal) -> Result<f64> {
    use bigdecimal::{RoundingMode, ToPrimitive};
    let rounded = value.with_scale_round(1, RoundingMode::HalfUp);
    if rounded.digits() > 28 {
        return Err(Error::Overflow);
    }
    rounded.to_f64().ok_or(Error::Overflow)
}

pub(crate) fn quantize(value: f64) -> Result<f64> {
    let bits = value.abs().to_bits();
    let exponent = (bits >> 52) as i32 - 1023;
    if exponent < -5 {
        return Ok(0.0);
    }
    // At larger magnitudes one binary ULP can cover multiple hundredths.
    if exponent > 45 {
        return rounded_tenth(decimal(value)?);
    }
    let significand = (1 << 52) | (bits & ((1 << 52) - 1));
    // A decimal half-tenth belongs to this float when it lies inside its
    // rounding interval. Its upper endpoint is open for an odd significand.
    let upper_twentieths = ((2 * significand + 1) * 10 - (significand & 1)) >> (52 - exponent);
    let tenths = upper_twentieths.div_ceil(2);
    Ok(if tenths == 0 {
        0.0
    } else {
        (tenths as f64 / 10.0).copysign(value)
    })
}

fn decimal_sum(a: f64, b: f64) -> Result<f64> {
    use std::num::NonZeroU64;
    let sum = decimal(a)? + decimal(b)?;
    rounded_tenth(sum.with_precision_round(
        const { NonZeroU64::new(28).expect("nonzero constant") },
        bigdecimal::RoundingMode::HalfEven,
    ))
}
