use crate::{
    decisions::Id,
    edit::GainReference,
    measurement::{
        FiniteValue, MeasurementResult, MeasurementScope, MeasurementState, RenderScope,
    },
    se::GainDb,
    snapshot::InputSnapshot,
    Error, Result,
};
use std::collections::BTreeSet;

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
        let sample_peak = v.sample_peak_dbfs.value();
        let peak = sample_peak + offset;
        if !peak.is_finite() {
            return Err(Error::Overflow);
        }
        offsets.push((id, offset, sample_peak, peak, audible));
    }
    let winner = offsets
        .iter()
        .filter(|item| item.4)
        .max_by(|a, b| {
            a.3.partial_cmp(&b.3)
                .expect("finite peak")
                .then_with(|| b.0.cmp(&a.0))
        })
        .ok_or(Error::Invalid(
            "no retained audible program regions to derive gain from",
        ))?;
    let ceiling = crate::edit::DEFAULT_PEAK_CEILING_DBFS;
    let requested = ceiling - winner.3;
    if !requested.is_finite() {
        return Err(Error::Overflow);
    }
    let clamped = requested.clamp(-30.0, 30.0);
    let mut common = if clamped != requested {
        floor_tenth(decimal(clamped)?)?
    } else {
        let exact_requested = decimal(ceiling)? - (decimal(winner.2)? + decimal(winner.1)?);
        floor_tenth(exact_requested)?.clamp(-30.0, 30.0)
    };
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
    let ceiling_dec = decimal(ceiling)?;
    let exceeds_ceiling = |candidate_common: f64| -> Result<bool> {
        for (_, offset_db, sample_peak, _, audible) in &offsets {
            if !*audible {
                continue;
            }
            let voice_gain = quantize(candidate_common + *offset_db)?;
            if decimal(*sample_peak)? + decimal(voice_gain)? > ceiling_dec {
                return Ok(true);
            }
        }
        Ok(false)
    };
    while exceeds_ceiling(common)? {
        let next = quantize(common - 0.1)?;
        if next < -30.0 || next >= common {
            return Err(Error::OutOfBounds);
        }
        common = next;
    }
    let mut result = Vec::with_capacity(n);
    for (track_id, offset_db, _, _, _) in offsets {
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

pub fn freeze_gain_reference(
    track_lufs: f64,
    track_peak: f64,
    target_lufs: f64,
    peak_ceiling: f64,
) -> Result<GainReference> {
    let reference = GainReference::new(track_lufs, target_lufs, peak_ceiling)?;
    let _ = reference.track_gain_db(track_lufs, track_peak)?;
    Ok(reference)
}

pub fn plan_with_reference(
    work_id: &Id,
    track_id: &Id,
    measurement: &TrackMeasurement<'_>,
    reference: &GainReference,
) -> Result<GainOutcome> {
    let reference = GainReference::new(
        reference.voice_median_lufs,
        reference.output_lufs,
        reference.peak_ceiling_dbfs,
    )?;
    let mut issues = Vec::new();
    let binding = measurement.snapshot.source_binding();
    let actual_track_id = binding.track_id().clone();
    if &actual_track_id != track_id {
        issues.push(GainInputIssue::UnexpectedTrack {
            track_id: actual_track_id.clone(),
        });
        issues.push(GainInputIssue::MissingTrack {
            track_id: track_id.clone(),
        });
    }
    if binding.work_id() != work_id {
        issues.push(GainInputIssue::WrongWork {
            track_id: actual_track_id.clone(),
            actual_work_id: binding.work_id().clone(),
        });
    }
    let ctx = measurement.measurement.context();
    if ctx.target().snapshot_id() != measurement.snapshot.identity()
        || ctx.target().scope() != &MeasurementScope::Rendered(RenderScope::Voice)
    {
        issues.push(GainInputIssue::TargetMismatch {
            track_id: actual_track_id.clone(),
        });
    }
    if measurement.measurement.blocks_completion()
        && matches!(
            measurement.measurement.state(),
            MeasurementState::Measured(_)
        )
    {
        issues.push(GainInputIssue::StopFinding {
            track_id: actual_track_id.clone(),
        });
    }
    if !measurement.audible {
        issues.push(GainInputIssue::Inaudible {
            track_id: actual_track_id.clone(),
        });
    }
    let measured = match measurement.measurement.state() {
        MeasurementState::Measured(v) => Some(v),
        MeasurementState::Unmeasured { reason } => {
            issues.push(GainInputIssue::Unmeasured {
                track_id: actual_track_id.clone(),
                reason: reason.clone(),
            });
            None
        }
        MeasurementState::NotApplicable { reason } => {
            issues.push(GainInputIssue::NotApplicable {
                track_id: actual_track_id.clone(),
                reason: reason.clone(),
            });
            None
        }
    };
    let Some(measured) = measured.filter(|_| issues.is_empty()) else {
        return Ok(GainOutcome::InvalidInputs { issues });
    };
    let _ = reference.track_gain_db(
        measured.integrated_lufs.value(),
        measured.sample_peak_dbfs.value(),
    )?;
    let common_requested = reference.output_lufs - reference.voice_median_lufs;
    if !common_requested.is_finite() {
        return Err(Error::Overflow);
    }
    let clamped = common_requested.clamp(-30.0, 30.0);
    let common = quantize(clamped)?;
    if !(-30.0..=30.0).contains(&common) {
        return Err(Error::OutOfBounds);
    }
    if clamped != common_requested {
        return Ok(GainOutcome::CommonOutOfRange {
            track_id: track_id.clone(),
            requested_db: common_requested,
            clamped_quantized_db: common,
        });
    }
    let offset_db = quantize(reference.voice_median_lufs - measured.integrated_lufs.value())?;
    let sum = common + offset_db;
    let voice_gain = quantize(sum)?;
    if !(-30.0..=30.0).contains(&sum) {
        return Ok(GainOutcome::VoiceOutOfRange {
            track_id: track_id.clone(),
            gain_db: sum,
        });
    }
    if measured.sample_peak_dbfs.value() + voice_gain > reference.peak_ceiling_dbfs + 1e-6 {
        return Err(Error::Invalid("gain_reference_unreachable"));
    }
    Ok(GainOutcome::Ready(GainPlan {
        median_lufs: reference.voice_median_lufs,
        common_gain: GainDb::new(common)?,
        tracks: vec![TrackGain {
            track_id: track_id.clone(),
            offset_db,
            voice_gain: GainDb::new(voice_gain)?,
        }],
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

fn floor_tenth(value: bigdecimal::BigDecimal) -> Result<f64> {
    use bigdecimal::{RoundingMode, ToPrimitive};
    let floored = value.with_scale_round(1, RoundingMode::Floor);
    if floored.digits() > 28 {
        return Err(Error::Overflow);
    }
    let db = floored.to_f64().ok_or(Error::Overflow)?;
    Ok(if db == 0.0 { 0.0 } else { db })
}

pub fn quantize(value: f64) -> Result<f64> {
    let bits = value.abs().to_bits();
    let exponent = (bits >> 52) as i32 - 1023;
    if exponent < -5 {
        return Ok(0.0);
    }
    if exponent > 45 {
        return rounded_tenth(decimal(value)?);
    }
    let significand = (1 << 52) | (bits & ((1 << 52) - 1));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
        decisions::{BindingInput, SourceBinding},
        edit::DEFAULT_PEAK_CEILING_DBFS,
        interval::{DisjointSpans, SourceRange},
        measurement::{MeasurementContext, MeasurementContextInput, MeasurementTarget},
        observation::{MethodIdentity, MethodIdentityInput},
        snapshot::{AudioIdentity, AudioRole, ContentHash, InputSnapshotInput, VersionedContent},
        time::{Clock, Program, SampleRate, Source},
        timeline::{ClipRequest, ItemRequest, TimelineIr},
    };
    use std::{collections::BTreeMap, sync::Arc};

    fn hash(byte: u8) -> ContentHash {
        ContentHash::from([byte; 32])
    }

    fn parse_id(text: &str) -> Result<Id> {
        Id::parse(text.into()).map_err(|_| Error::Invalid("invalid id"))
    }

    fn measured_track(
        work_id: &str,
        track_id: &str,
        lufs: Option<f64>,
        peak: f64,
    ) -> Result<(InputSnapshot, MeasurementResult<RetainedVoice>)> {
        let rate = SampleRate::new(48_000)?;
        let clock = Clock::<Source>::new(1, rate)?;
        let program = Clock::<Program>::new(2, rate)?;
        let edit = MediaAsset::new(MediaId::new("edit")?, rate, 48_000, Channels::Mono)?;
        let bundle = ChannelBundle::new(clock, edit.clone(), None, None)?;
        let source = SourceBinding::parse(BindingInput {
            work_id: work_id.into(),
            track_id: track_id.into(),
            source_id: "edit".into(),
            sha256: hash(1).to_hex(),
            clock,
            frame_count: 48_000,
        })
        .map_err(|_| Error::Invalid("invalid binding"))?;
        let snapshot = InputSnapshot::new(InputSnapshotInput {
            identity: hash(3),
            source,
            bundle: bundle.clone(),
            audio: vec![AudioIdentity::new(AudioRole::Edit, edit, hash(1), clock)?],
            config: hash(4),
            script: hash(5),
            profile: VersionedContent::new("default".into(), "v1".into(), hash(6))?,
            se_labels: None,
            se_catalog: None,
        })?;
        let empty = DisjointSpans::empty(clock);
        let material = Arc::new(SourceMaterial::new_with_borrowable_deletions(
            bundle,
            empty.clone(),
            empty.clone(),
            empty,
        )?);
        let clip = ClipRequest::new(
            "voice",
            material,
            SourceRange::from_values(clock, 0, 50)?,
            GainDb::unity(),
        )?;
        let ir = TimelineIr::new(program, vec![ItemRequest::Voice(clip)], vec![], vec![])?;
        let method = MethodIdentity::new(MethodIdentityInput {
            implementation: VersionedContent::new("lufs".into(), "v1".into(), hash(7))?,
            parameters: BTreeMap::new(),
            parameters_hash: hash(7),
            models: BTreeMap::new(),
            runtime: VersionedContent::new("runtime".into(), "v1".into(), hash(7))?,
            provider: "synthetic".into(),
        })?;
        let context = MeasurementContext::new(MeasurementContextInput {
            id: format!("voice-gain-{track_id}"),
            check_id: "voice-gain".into(),
            target: MeasurementTarget::rendered(
                &snapshot,
                &ir,
                hash(8),
                hash(9),
                RenderScope::Voice,
            )?,
            method,
            required: true,
            conditions: BTreeMap::new(),
        })?;
        let state = match lufs {
            Some(lufs) => MeasurementState::Measured(RetainedVoice {
                integrated_lufs: FiniteValue::new(lufs)?,
                sample_peak_dbfs: FiniteValue::new(peak)?,
            }),
            None => MeasurementState::Unmeasured {
                reason: "no voice".into(),
            },
        };
        let result = MeasurementResult::new(context, state, vec![])?;
        Ok((snapshot, result))
    }

    #[test]
    fn freeze_gain_reference_validates_peak_ceiling() {
        let frozen = freeze_gain_reference(-25.0, -5.0, -23.0, DEFAULT_PEAK_CEILING_DBFS)
            .expect("valid freeze");
        assert_eq!(frozen.voice_median_lufs, -25.0);
        assert_eq!(frozen.output_lufs, -23.0);
        assert_eq!(frozen.peak_ceiling_dbfs, -1.0);

        let exact = freeze_gain_reference(-25.0, -3.0, -23.0, DEFAULT_PEAK_CEILING_DBFS)
            .expect("exact ceiling");
        assert_eq!(exact.output_lufs, -23.0);

        let unreachable = freeze_gain_reference(-25.0, -2.5, -23.0, DEFAULT_PEAK_CEILING_DBFS);
        assert_eq!(
            unreachable,
            Err(Error::Invalid("gain_reference_unreachable"))
        );

        assert!(freeze_gain_reference(f64::NAN, -5.0, -23.0, -1.0).is_err());
        assert!(freeze_gain_reference(-25.0, -5.0, -23.0, 0.5).is_err());
    }

    #[test]
    fn plan_with_reference_matches_output_and_stops_on_peak_exceeded() {
        let work_id = parse_id("work").expect("work id");
        let tr1_id = parse_id("Tr1").expect("Tr1 id");
        let tr2_id = parse_id("Tr2").expect("Tr2 id");
        let tr3_id = parse_id("Tr3").expect("Tr3 id");

        let reference = freeze_gain_reference(-25.0, -5.0, -23.0, DEFAULT_PEAK_CEILING_DBFS)
            .expect("frozen ref");

        let (snap1, meas1) = measured_track("work", "Tr1", Some(-25.0), -5.0).expect("track 1");
        let out1 = plan_with_reference(
            &work_id,
            &tr1_id,
            &TrackMeasurement {
                snapshot: &snap1,
                measurement: &meas1,
                audible: true,
            },
            &reference,
        )
        .expect("plan 1");
        let GainOutcome::Ready(plan1) = out1 else {
            assert!(matches!(out1, GainOutcome::Ready(_)));
            return;
        };
        assert_eq!(plan1.median_lufs, -25.0);
        assert_eq!(plan1.common_gain.db(), 2.0);
        assert_eq!(plan1.tracks[0].offset_db, 0.0);
        assert_eq!(plan1.tracks[0].voice_gain.db(), 2.0);

        let (snap2, meas2) = measured_track("work", "Tr2", Some(-27.0), -6.0).expect("track 2");
        let out2 = plan_with_reference(
            &work_id,
            &tr2_id,
            &TrackMeasurement {
                snapshot: &snap2,
                measurement: &meas2,
                audible: true,
            },
            &reference,
        )
        .expect("plan 2");
        let GainOutcome::Ready(plan2) = out2 else {
            assert!(matches!(out2, GainOutcome::Ready(_)));
            return;
        };
        assert_eq!(plan2.median_lufs, -25.0);
        assert_eq!(plan2.common_gain.db(), 2.0);
        assert_eq!(plan2.tracks[0].offset_db, 2.0);
        assert_eq!(plan2.tracks[0].voice_gain.db(), 4.0);
        assert_eq!(
            plan1.se_gain(-6.0, 0.0).expect("se gain 1"),
            plan2.se_gain(-6.0, 0.0).expect("se gain 2")
        );

        let (snap3, meas3) = measured_track("work", "Tr3", Some(-27.0), -3.5).expect("track 3");
        let err = plan_with_reference(
            &work_id,
            &tr3_id,
            &TrackMeasurement {
                snapshot: &snap3,
                measurement: &meas3,
                audible: true,
            },
            &reference,
        );
        assert_eq!(err, Err(Error::Invalid("gain_reference_unreachable")));
    }

    #[test]
    fn plan_with_reference_reports_invalid_inputs_and_out_of_range() {
        let work_id = parse_id("work").expect("work id");
        let tr1_id = parse_id("Tr1").expect("Tr1 id");
        let reference = freeze_gain_reference(-25.0, -5.0, -23.0, DEFAULT_PEAK_CEILING_DBFS)
            .expect("frozen ref");

        let (snap_other, meas_other) =
            measured_track("other", "Tr2", None, -5.0).expect("other track");
        let out = plan_with_reference(
            &work_id,
            &tr1_id,
            &TrackMeasurement {
                snapshot: &snap_other,
                measurement: &meas_other,
                audible: false,
            },
            &reference,
        )
        .expect("invalid outcome");
        let GainOutcome::InvalidInputs { issues } = out else {
            assert!(matches!(out, GainOutcome::InvalidInputs { .. }));
            return;
        };
        assert!(issues.contains(&GainInputIssue::MissingTrack {
            track_id: tr1_id.clone()
        }));
        assert!(issues.contains(&GainInputIssue::WrongWork {
            track_id: parse_id("Tr2").expect("Tr2"),
            actual_work_id: parse_id("other").expect("other"),
        }));
        assert!(issues.contains(&GainInputIssue::Inaudible {
            track_id: parse_id("Tr2").expect("Tr2"),
        }));

        let extreme_ref = GainReference::new(-60.0, -20.0, -1.0).expect("extreme ref");
        let (snap_ok, meas_ok) = measured_track("work", "Tr1", Some(-60.0), -50.0).expect("ok");
        let out = plan_with_reference(
            &work_id,
            &tr1_id,
            &TrackMeasurement {
                snapshot: &snap_ok,
                measurement: &meas_ok,
                audible: true,
            },
            &extreme_ref,
        )
        .expect("range outcome");
        assert!(matches!(
            out,
            GainOutcome::CommonOutOfRange {
                requested_db: 40.0,
                clamped_quantized_db: 30.0,
                ..
            }
        ));
    }

    #[test]
    fn plan_with_reference_rejects_quantized_peak_ceiling_overshoot() {
        let work_id = parse_id("work").expect("work id");
        let tr1_id = parse_id("Tr1").expect("Tr1 id");
        let reference =
            GainReference::new(-25.0, -23.04, DEFAULT_PEAK_CEILING_DBFS).expect("valid reference");
        // Unquantized gain is 2.02 dB (-3.02 + 2.02 = -1.00 <= -1.0),
        // but common=2.0 + offset=0.1 => quantized voice_gain=2.1 dB (-3.02 + 2.1 = -0.92 > -1.0).
        let (snap, meas) =
            measured_track("work", "Tr1", Some(-25.06), -3.02).expect("track overshoot");
        let err = plan_with_reference(
            &work_id,
            &tr1_id,
            &TrackMeasurement {
                snapshot: &snap,
                measurement: &meas,
                audible: true,
            },
            &reference,
        );
        assert_eq!(err, Err(Error::Invalid("gain_reference_unreachable")));
    }

    #[test]
    fn normal_plan_floors_ceiling_gain_without_overshooting_peak() {
        let work_id = parse_id("work").expect("work id");
        let tr1_id = parse_id("Tr1").expect("Tr1 id");

        let (snap, meas) = measured_track("work", "Tr1", Some(-24.0), -3.06).expect("track");
        let out = plan(
            &work_id,
            std::slice::from_ref(&tr1_id),
            &[TrackMeasurement {
                snapshot: &snap,
                measurement: &meas,
                audible: true,
            }],
        )
        .expect("plan");
        let GainOutcome::Ready(ready) = out else {
            assert!(matches!(out, GainOutcome::Ready(_)));
            return;
        };
        assert_eq!(ready.common_gain.db(), 2.0);
        assert_eq!(ready.tracks[0].voice_gain.db(), 2.0);
        assert!(-3.06 + ready.tracks[0].voice_gain.db() <= DEFAULT_PEAK_CEILING_DBFS);

        // Negative ceiling-derived gain floors toward -infinity (-0.46 -> -0.5).
        let (snap_hot, meas_hot) =
            measured_track("work", "Tr1", Some(-24.0), -0.54).expect("hot track");
        let out_hot = plan(
            &work_id,
            std::slice::from_ref(&tr1_id),
            &[TrackMeasurement {
                snapshot: &snap_hot,
                measurement: &meas_hot,
                audible: true,
            }],
        )
        .expect("hot plan");
        let GainOutcome::Ready(ready_hot) = out_hot else {
            assert!(matches!(out_hot, GainOutcome::Ready(_)));
            return;
        };
        assert_eq!(ready_hot.common_gain.db(), -0.5);
        assert!(-0.54 + ready_hot.tracks[0].voice_gain.db() <= DEFAULT_PEAK_CEILING_DBFS);

        // Exact decimal boundary (-2.3 + 1.3 = -1.0) is preserved without unnecessary attenuation.
        let (snap_exact, meas_exact) =
            measured_track("work", "Tr1", Some(-24.0), -2.3).expect("exact track");
        let out_exact = plan(
            &work_id,
            &[tr1_id],
            &[TrackMeasurement {
                snapshot: &snap_exact,
                measurement: &meas_exact,
                audible: true,
            }],
        )
        .expect("exact plan");
        let GainOutcome::Ready(ready_exact) = out_exact else {
            assert!(matches!(out_exact, GainOutcome::Ready(_)));
            return;
        };
        assert_eq!(ready_exact.common_gain.db(), 1.3);
        assert_eq!(ready_exact.tracks[0].voice_gain.db(), 1.3);
    }
}
