use std::collections::BTreeMap;

use otohane_plan::{
    decisions::Severity,
    measurement::{
        Finding, FindingInput, FiniteValue, MeasurementContext, MeasurementResult,
        MeasurementState, MeasurementTarget, RenderScope,
    },
    observation::{MethodIdentity, MethodIdentityInput},
    snapshot::{ContentHash, InputSnapshot, VersionedContent},
    timeline::TimelineIr,
    Result,
};
use sha2::{Digest, Sha256};

pub(crate) const OUTPUT_RATE: u32 = 48_000;
pub(crate) const OUTPUT_CHANNELS: usize = 2;
const PCM24_SCALE: f64 = 8_388_608.0;
const POSITIVE_PCM24_LIMIT: f64 = 8_388_607.0 / PCM24_SCALE;
const NEGATIVE_PCM24_LIMIT: f64 = -1.0;
const PEAK_MERGE_FRAMES: i64 = OUTPUT_RATE as i64 / 10;
const TRUE_PEAK_LIMIT_LINEAR: f64 = 1.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PcmEncoding {
    Pcm24,
    Float,
}

pub struct RenderedPcm<'a> {
    pub sample_rate: u32,
    pub channels: usize,
    pub encoding: PcmEncoding,
    pub samples: &'a [f64],
}

use otohane_dsp::loudness::{BlockLoudness, LoudnessMeter};
use otohane_io::audio::Pcm24File;
use std::{io, ops::Range, path::Path, sync::Arc};

#[derive(Default)]
struct Peaks {
    samples: usize,
    sample_peak: f64,
    clipped: Vec<PeakEvent>,
    linear: [f64; 2],
    events: Vec<PeakEvent>,
    overlap: Vec<f64>,
}

impl Peaks {
    fn consume(&mut self, start: usize, samples: &[f64], last: bool) -> io::Result<()> {
        for (i, &v) in samples.iter().enumerate() {
            self.sample_peak = self.sample_peak.max(v.abs());
            if v == NEGATIVE_PCM24_LIMIT || v == POSITIVE_PCM24_LIMIT {
                self.samples += 1;
                add_peak(&mut self.clipped, (start + i / 2) as i64, i % 2, v.abs());
            }
        }
        let base = start - self.overlap.len() / 2;
        self.overlap.extend_from_slice(samples);
        let peak = otohane_dsp::true_peak::measure(
            &self.overlap,
            2,
            TRUE_PEAK_LIMIT_LINEAR,
            start == 0,
            last,
            |t, ch, v| add_peak(&mut self.events, base as i64 + t.div_euclid(8), ch, v),
        )
        .map_err(io::Error::other)?;
        for (p, v) in self.linear.iter_mut().zip(peak) {
            *p = p.max(v);
        }
        self.overlap.drain(..self.overlap.len().saturating_sub(40));
        Ok(())
    }
}

#[test]
fn true_peak_boundaries_and_clipping_match_whole_fir() {
    let mut data = vec![0.; 2 * 104];
    for i in [0, 30, 31, 32, 33, 63, 64, 95, 96, 103] {
        data[2 * i] = POSITIVE_PCM24_LIMIT;
        data[2 * i + 1] = NEGATIVE_PCM24_LIMIT;
    }
    let mut events = Vec::new();
    let expected =
        otohane_dsp::true_peak::true_peak_8x_with(&data, 2, TRUE_PEAK_LIMIT_LINEAR, |t, ch, v| {
            add_peak(&mut events, t.div_euclid(8), ch, v)
        })
        .unwrap();
    let mut measured = Peaks::default();
    for (i, part) in data.chunks(64).enumerate() {
        measured
            .consume(i * 32, part, i * 64 + part.len() == data.len())
            .unwrap();
    }
    assert_eq!(events, measured.events);
    assert_eq!(expected, measured.linear);
    assert_eq!(measured.samples, 20);
    assert_eq!(measured.clipped.len(), 1);
}

pub struct IdentifiedPcm<'a> {
    pub(crate) sample_rate: u32,
    pub(crate) channels: usize,
    encoding: PcmEncoding,
    samples: Samples<'a>,
    sha256: ContentHash,
    peaks: Option<Peaks>,
    pub(crate) loudness: Option<BlockLoudness>,
}

enum Samples<'a> {
    Slice(&'a [f64]),
    File(Arc<Pcm24File>),
}

pub(crate) type VoiceFrames<'a> = &'a IdentifiedPcm<'a>;

pub(crate) fn voice_frames<'a>(pcm: VoiceFrames<'a>, ir: &TimelineIr) -> Option<VoiceFrames<'a>> {
    (pcm.sample_rate == OUTPUT_RATE && pcm.valid(ir) && pcm.channels == OUTPUT_CHANNELS)
        .then_some(pcm)
}

impl<'a> IdentifiedPcm<'a> {
    pub fn new(pcm: RenderedPcm<'a>) -> Result<Self> {
        let mut hash = pcm_hash(pcm.sample_rate, pcm.channels, pcm.encoding);
        update_f64_samples(&mut hash, pcm.samples);
        Ok(Self {
            sample_rate: pcm.sample_rate,
            channels: pcm.channels,
            encoding: pcm.encoding,
            samples: Samples::Slice(pcm.samples),
            sha256: ContentHash::from(<[u8; 32]>::from(hash.finalize())),
            peaks: None,
            loudness: None,
        })
    }

    pub(crate) fn file(&self) -> Option<&Arc<Pcm24File>> {
        match &self.samples {
            Samples::File(f) => Some(f),
            Samples::Slice(_) => None,
        }
    }

    pub(crate) fn scan(path: &Path, expected: ContentHash, mix: bool) -> io::Result<Self> {
        let mut hash = None;
        let mut peaks = mix.then(Peaks::default);
        let mut meter = None;
        let file = Pcm24File::scan(path, expected, |info, start, data| {
            let h = hash.get_or_insert_with(|| {
                pcm_hash(info.sample_rate, info.channels as usize, PcmEncoding::Pcm24)
            });
            update_f64_samples(h, data);
            if info.channels == 2 && info.sample_rate == OUTPUT_RATE {
                if let Some(p) = &mut peaks {
                    p.consume(start, data, (start + data.len() / 2) as u64 == info.frames)?;
                } else {
                    if meter.is_none() {
                        meter = Some(
                            LoudnessMeter::new(&[1., 1.], OUTPUT_RATE).map_err(io::Error::other)?,
                        );
                    }
                    if let Some(m) = &mut meter {
                        m.consume(data).map_err(io::Error::other)?;
                    }
                }
            }
            Ok(())
        })?;
        let sample_rate = file.info.sample_rate;
        let channels = file.info.channels as usize;
        let encoding = PcmEncoding::Pcm24;
        let hash = hash.unwrap_or_else(|| pcm_hash(sample_rate, channels, encoding));
        Ok(Self {
            sample_rate,
            channels,
            encoding,
            samples: Samples::File(Arc::new(file)),
            sha256: ContentHash::from(<[u8; 32]>::from(hash.finalize())),
            peaks,
            loudness: meter.and_then(|m| m.finish().ok()),
        })
    }

    pub(crate) fn valid(&self, ir: &TimelineIr) -> bool {
        self.sample_rate == ir.clock().rate().hz()
            && self.frames() == usize::try_from(ir.length()).ok()
            && self.channels != 0
            && self.slice().iter().all(|v| v.is_finite())
    }

    fn slice(&self) -> &[f64] {
        match self.samples {
            Samples::Slice(s) => s,
            Samples::File(_) => &[],
        }
    }

    fn frames(&self) -> Option<usize> {
        match &self.samples {
            Samples::File(f) => usize::try_from(f.info.frames).ok(),
            Samples::Slice(s) => (self.channels != 0 && s.len().is_multiple_of(self.channels))
                .then(|| s.len() / self.channels),
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.frames().unwrap_or_default()
    }

    pub(crate) fn read(&self, range: Range<usize>) -> Result<Vec<f64>> {
        match &self.samples {
            Samples::File(f) => f
                .read(range)
                .map_err(|_| otohane_plan::Error::Invalid("verified PCM range read failed")),
            Samples::Slice(s) => {
                Ok(s[range.start * self.channels..range.end * self.channels].to_vec())
            }
        }
    }

    pub(crate) fn stereo(&self, range: Range<usize>) -> Result<Vec<[f64; 2]>> {
        Ok(self.read(range)?.as_chunks::<2>().0.to_vec())
    }

    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
}

pub fn verified_mix_peak_findings(path: &Path, expected: ContentHash) -> io::Result<bool> {
    let mix = IdentifiedPcm::scan(path, expected, true)?;
    if mix.channels != 2 || mix.sample_rate != OUTPUT_RATE {
        return Err(io::Error::other("invalid mix geometry"));
    }
    let p = mix
        .peaks
        .ok_or_else(|| io::Error::other("missing mix peaks"))?;
    Ok(p.samples != 0 || p.linear.iter().any(|&x| x > TRUE_PEAK_LIMIT_LINEAR))
}

#[derive(Debug, Clone, PartialEq)]
pub struct PeakEvent {
    pub start_frame: i64,
    pub end_frame: i64,
    pub peak_frame: i64,
    pub peak_channel: usize,
    pub peak_linear: f64,
    pub samples: usize,
}

impl PeakEvent {
    pub fn peak_db(&self) -> f64 {
        20.0 * self.peak_linear.log10()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum PhysicalMetric {
    Geometry {
        sample_rate: u32,
        channels: usize,
        encoding: PcmEncoding,
        frames: Option<usize>,
        nonfinite_samples: usize,
        invalid_pcm24_samples: usize,
    },
    Saturation {
        samples: usize,
        sample_peak_dbfs: Option<FiniteValue>,
        events: Vec<PeakEvent>,
    },
    TruePeak {
        linear_by_channel: Vec<FiniteValue>,
        events: Vec<PeakEvent>,
    },
}

pub type PhysicalResult = MeasurementResult<PhysicalMetric>;

pub fn check_physical(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_hash: ContentHash,
    mix: &IdentifiedPcm<'_>,
    voice: &IdentifiedPcm<'_>,
) -> Result<Vec<PhysicalResult>> {
    let mix_hash = mix.sha256();
    let voice_hash = voice.sha256();
    let method = method_identity("physical-qc")?;
    let binding = otohane_plan::measurement::RenderBinding::new(snapshot, ir, ir_hash)?;
    let mix = BusCheck {
        target: binding.target(mix_hash, RenderScope::Mix)?,
        method: &method,
        pcm: mix,
        name: "mix",
    };
    let voice = BusCheck {
        target: binding.target(voice_hash, RenderScope::Voice)?,
        method: &method,
        pcm: voice,
        name: "voice",
    };
    let mix_geometry = mix.geometry(ir, true)?;
    let voice_geometry = voice.geometry(ir, false)?;
    let mix_valid = !mix_geometry.blocks_completion();
    Ok(vec![
        mix_geometry,
        voice_geometry,
        mix.saturation(mix_valid)?,
        mix.true_peak(mix_valid)?,
    ])
}

struct BusCheck<'a> {
    target: MeasurementTarget,
    method: &'a MethodIdentity,
    pcm: &'a IdentifiedPcm<'a>,
    name: &'static str,
}

impl BusCheck<'_> {
    fn context(&self, check: &str, contract: &str) -> Result<MeasurementContext> {
        let id = format!("{}.{}", self.name, check);
        let mut conditions = BTreeMap::from([("contract".into(), contract.into())]);
        if contract == "CAL-12" {
            conditions.extend([
                ("meter".into(), "otohane-dsp 8x FIR v1".into()),
                (
                    "coefficients".into(),
                    "161 taps, Kaiser beta=5, phase-normalized".into(),
                ),
                (
                    "boundary".into(),
                    "zero extension with both convolution tails".into(),
                ),
            ]);
        }
        crate::types::required_context(id, self.target.clone(), self.method.clone(), conditions)
    }

    fn geometry(&self, ir: &TimelineIr, final_mix: bool) -> Result<PhysicalResult> {
        let context = self.context("geometry", "CAL-01")?;
        let pcm = self.pcm;
        let frames = pcm.frames();
        let mut nonfinite_samples = 0;
        let mut invalid_pcm24_samples = 0;
        for &value in pcm.slice() {
            if !value.is_finite() {
                nonfinite_samples += 1;
            } else if pcm.encoding == PcmEncoding::Pcm24
                && (!(NEGATIVE_PCM24_LIMIT..=POSITIVE_PCM24_LIMIT).contains(&value)
                    || (value * PCM24_SCALE).fract() != 0.0)
            {
                invalid_pcm24_samples += 1;
            }
        }
        let shape_matches = pcm.sample_rate == OUTPUT_RATE
            && pcm.sample_rate == ir.clock().rate().hz()
            && pcm.channels == OUTPUT_CHANNELS
            && frames == usize::try_from(ir.length()).ok()
            && frames.is_some()
            && (!final_mix || pcm.encoding == PcmEncoding::Pcm24);
        let mut findings = Vec::new();
        if !shape_matches {
            findings.push(finding(&context, "geometry", Severity::Stop, format!(
                "expected {} Hz, {} channels, {} frames{}; observed {} Hz, {} channels, {:?} frames, {:?}",
                OUTPUT_RATE, OUTPUT_CHANNELS, ir.length(),
                if final_mix { ", PCM24" } else { "" },
                pcm.sample_rate, pcm.channels, frames, pcm.encoding,
            ))?);
        }
        if nonfinite_samples != 0 {
            findings.push(finding(
                &context,
                "nonfinite",
                Severity::Stop,
                format!("{} samples are nonfinite", nonfinite_samples),
            )?);
        }
        if invalid_pcm24_samples != 0 {
            findings.push(finding(
                &context,
                "pcm24",
                Severity::Stop,
                format!("{invalid_pcm24_samples} PCM24 samples are off the integer grid or outside the signed range"),
            )?);
        }
        MeasurementResult::new(
            context,
            MeasurementState::Measured(PhysicalMetric::Geometry {
                sample_rate: pcm.sample_rate,
                channels: pcm.channels,
                encoding: pcm.encoding,
                frames,
                nonfinite_samples,
                invalid_pcm24_samples,
            }),
            findings,
        )
    }

    fn saturation(&self, geometry_ok: bool) -> Result<PhysicalResult> {
        let context = self.context("saturation", "CAL-11")?;
        if !geometry_ok {
            return unavailable(context, "PCM geometry or finiteness check failed");
        }
        let mut measured = Peaks::default();
        let peaks = if let Some(p) = &self.pcm.peaks {
            p
        } else {
            measured
                .consume(0, self.pcm.slice(), true)
                .map_err(|_| otohane_plan::Error::Invalid("peak measurement failed"))?;
            &measured
        };
        let (samples, sample_peak, events) =
            (peaks.samples, peaks.sample_peak, peaks.clipped.clone());
        let sample_peak_dbfs = (sample_peak > 0.0)
            .then(|| FiniteValue::new(20.0 * sample_peak.log10()))
            .transpose()?;
        let findings = peak_findings(&context, &events, "PCM24 saturation", "dBFS")?;
        MeasurementResult::new(
            context,
            MeasurementState::Measured(PhysicalMetric::Saturation {
                samples,
                sample_peak_dbfs,
                events,
            }),
            findings,
        )
    }

    fn true_peak(&self, geometry_ok: bool) -> Result<PhysicalResult> {
        let context = self.context("true_peak", "CAL-12")?;
        if !geometry_ok {
            return unavailable(context, "PCM geometry or finiteness check failed");
        }
        let mut measured = Peaks::default();
        let peaks = if let Some(p) = &self.pcm.peaks {
            p
        } else {
            if measured.consume(0, self.pcm.slice(), true).is_err() {
                return unavailable(context, "true peak measurement failed");
            }
            &measured
        };
        let events = peaks.events.clone();
        let peak = peaks.linear;
        let mut values = Vec::new();
        for value in peak {
            let Ok(finite) = FiniteValue::new(value) else {
                return unavailable(context, "true-peak calculation produced a nonfinite value");
            };
            values.push(finite);
        }
        let findings = peak_findings(&context, &events, "true peak exceeds 0 dBTP", "dBTP")?;
        MeasurementResult::new(
            context,
            MeasurementState::Measured(PhysicalMetric::TruePeak {
                linear_by_channel: values,
                events,
            }),
            findings,
        )
    }
}

fn add_peak(events: &mut Vec<PeakEvent>, frame: i64, channel: usize, magnitude: f64) {
    if let Some(event) = events
        .last_mut()
        .filter(|event| frame <= event.end_frame.saturating_add(PEAK_MERGE_FRAMES))
    {
        event.end_frame = frame + 1;
        event.samples += 1;
        if magnitude > event.peak_linear {
            event.peak_linear = magnitude;
            event.peak_frame = frame;
            event.peak_channel = channel;
        }
    } else {
        events.push(PeakEvent {
            start_frame: frame,
            end_frame: frame + 1,
            peak_frame: frame,
            peak_channel: channel,
            peak_linear: magnitude,
            samples: 1,
        });
    }
}

fn peak_findings(
    context: &MeasurementContext,
    events: &[PeakEvent],
    description: &str,
    unit: &str,
) -> Result<Vec<Finding>> {
    events
        .iter()
        .map(|event| {
            finding(
                context,
                &format!("{}-{}", event.start_frame, event.end_frame),
                Severity::Stop,
                format!(
                    "{description} at frames {}..{}, peak {:.9} {unit} at frame {}, channel {}",
                    event.start_frame,
                    event.end_frame,
                    event.peak_db(),
                    event.peak_frame,
                    event.peak_channel,
                ),
            )
        })
        .collect()
}

fn unavailable(context: MeasurementContext, reason: &str) -> Result<PhysicalResult> {
    MeasurementResult::new(
        context,
        MeasurementState::Unmeasured {
            reason: reason.into(),
        },
        vec![],
    )
}

pub(crate) fn finding(
    context: &MeasurementContext,
    suffix: &str,
    severity: Severity,
    reason: String,
) -> Result<Finding> {
    let id = format!("{}.{}", context.check_id().as_str(), suffix);
    finding_with_id(context, id, severity, reason)
}

pub(crate) fn finding_with_id(
    context: &MeasurementContext,
    id: String,
    severity: Severity,
    reason: String,
) -> Result<Finding> {
    let mut hash = Sha256::new();
    hash.update(b"otohane.physical-qc-finding.v1\0");
    let target = context.target();
    hash.update(target.snapshot_id().as_bytes());
    let (ir, pcm) = target.render_hashes().ok_or(otohane_plan::Error::Invalid(
        "physical checks require a rendered target",
    ))?;
    hash.update(ir.as_bytes());
    hash.update(pcm.as_bytes());
    hash.update(context.method().implementation.hash().as_bytes());
    for (key, value) in context.conditions() {
        for field in [key, value] {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
    }
    hash.update((id.len() as u64).to_le_bytes());
    hash.update(id.as_bytes());
    hash.update(reason.as_bytes());
    Finding::new(
        FindingInput {
            id,
            fingerprint: ContentHash::from(<[u8; 32]>::from(hash.finalize())),
            severity,
            reason,
        },
        context,
    )
}

fn pcm_hash(sample_rate: u32, channels: usize, encoding: PcmEncoding) -> Sha256 {
    let mut hash = Sha256::new();
    hash.update(b"otohane.normalized-pcm.v1\0");
    hash.update(sample_rate.to_le_bytes());
    hash.update((channels as u64).to_le_bytes());
    hash.update([match encoding {
        PcmEncoding::Pcm24 => 0,
        PcmEncoding::Float => 1,
    }]);
    hash
}

pub(crate) fn update_f64_samples(hash: &mut Sha256, samples: &[f64]) {
    let mut buffer = [0_u8; 8 * 1024];
    for block in samples.chunks(buffer.len() / 8) {
        for (bytes, sample) in buffer.as_chunks_mut::<8>().0.iter_mut().zip(block) {
            bytes.copy_from_slice(&sample.to_bits().to_le_bytes());
        }
        hash.update(&buffer[..block.len() * 8]);
    }
}

pub(crate) fn method_identity(name: &str) -> Result<MethodIdentity> {
    let implementation = VersionedContent::contract(name, "v1")?;
    let target = format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH);
    MethodIdentity::new(MethodIdentityInput {
        parameters: BTreeMap::new(),
        parameters_hash: implementation.hash(),
        implementation,
        models: BTreeMap::new(),
        runtime: VersionedContent::contract("native", &target)?,
        provider: "otohane-render".into(),
    })
}
