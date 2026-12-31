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

use otohane_dsp::loudness::{BlockLoudness, LoudnessMeter};
use otohane_io::audio::{AudioInfo, Pcm24File};
use std::{
    io,
    ops::Range,
    path::{Path, PathBuf},
    sync::Arc,
};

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

pub struct IdentifiedPcm {
    file: Arc<Pcm24File>,
    sha256: ContentHash,
}

pub struct RenderedMix {
    pub pcm: IdentifiedPcm,
    peaks: Peaks,
}

pub struct VoiceWav {
    pub pcm: IdentifiedPcm,
    pub(crate) loudness: Option<BlockLoudness>,
    pub(crate) path: PathBuf,
    pub(crate) wav_sha256: ContentHash,
}

impl RenderedMix {
    pub fn scan(path: &Path, wav_sha256: ContentHash) -> io::Result<Self> {
        let mut peaks = Peaks::default();
        let pcm = IdentifiedPcm::scan(path, wav_sha256, |info, start, data| {
            peaks.consume(start, data, (start + data.len() / 2) as u64 == info.frames)
        })?;
        Ok(Self { pcm, peaks })
    }
}

impl VoiceWav {
    pub fn scan(path: &Path, wav_sha256: ContentHash) -> io::Result<Self> {
        let mut meter = None;
        let pcm = IdentifiedPcm::scan(path, wav_sha256, |_, _, data| {
            let meter = match &mut meter {
                Some(meter) => meter,
                None => meter
                    .insert(LoudnessMeter::new(&[1., 1.], OUTPUT_RATE).map_err(io::Error::other)?),
            };
            meter.consume(data).map_err(io::Error::other)
        })?;
        Ok(Self {
            pcm,
            loudness: meter.and_then(|m| m.finish().ok()),
            path: path.to_owned(),
            wav_sha256,
        })
    }
}

#[derive(Clone, Copy)]
pub(crate) struct StereoVoice<'a>(&'a IdentifiedPcm);

impl StereoVoice<'_> {
    pub(crate) fn len(self) -> usize {
        self.0.len()
    }

    pub(crate) fn stereo(self, range: Range<usize>) -> Result<Vec<[f64; 2]>> {
        Ok(self.0.read(range)?.as_chunks::<2>().0.to_vec())
    }

    pub(crate) fn mono(self, range: Range<usize>) -> Result<Vec<f64>> {
        Ok(self
            .0
            .read(range)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|[left, right]| (left + right) / 2.0)
            .collect())
    }
}

impl IdentifiedPcm {
    fn scan(
        path: &Path,
        expected: ContentHash,
        mut consume_stereo: impl FnMut(AudioInfo, usize, &[f64]) -> io::Result<()>,
    ) -> io::Result<Self> {
        let mut hash = None;
        let file = Pcm24File::scan(path, expected, |info, start, data| {
            let h = hash.get_or_insert_with(|| pcm_hash(info.sample_rate, info.channels as usize));
            update_f64_samples(h, data);
            if info.channels == 2 && info.sample_rate == OUTPUT_RATE {
                consume_stereo(info, start, data)?;
            }
            Ok(())
        })?;
        let hash =
            hash.unwrap_or_else(|| pcm_hash(file.info.sample_rate, file.info.channels as usize));
        Ok(Self {
            file: Arc::new(file),
            sha256: ContentHash::from(<[u8; 32]>::from(hash.finalize())),
        })
    }

    pub(crate) fn file(&self) -> &Arc<Pcm24File> {
        &self.file
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.file.info.sample_rate
    }

    pub(crate) fn channels(&self) -> usize {
        self.file.info.channels as usize
    }

    pub(crate) fn len(&self) -> usize {
        usize::try_from(self.file.info.frames).unwrap_or_default()
    }

    pub(crate) fn valid(&self, ir: &TimelineIr) -> bool {
        self.sample_rate() == ir.clock().rate().hz()
            && usize::try_from(ir.length()).ok() == Some(self.len())
    }

    fn matches_output(&self, ir: &TimelineIr) -> bool {
        self.sample_rate() == OUTPUT_RATE && self.channels() == OUTPUT_CHANNELS && self.valid(ir)
    }

    pub(crate) fn stereo_voice(&self, ir: &TimelineIr) -> Option<StereoVoice<'_>> {
        self.matches_output(ir).then_some(StereoVoice(self))
    }

    pub(crate) fn read(&self, range: Range<usize>) -> Result<Vec<f64>> {
        self.file
            .read(range)
            .map_err(|_| otohane_plan::Error::Invalid("verified PCM range read failed"))
    }

    pub fn sha256(&self) -> ContentHash {
        self.sha256
    }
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
        frames: usize,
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
    mix: &RenderedMix,
    voice: &IdentifiedPcm,
) -> Result<Vec<PhysicalResult>> {
    let peaks = &mix.peaks;
    let mix = &mix.pcm;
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
        mix.saturation(mix_valid.then_some(peaks))?,
        mix.true_peak(mix_valid.then_some(peaks))?,
    ])
}

struct BusCheck<'a> {
    target: MeasurementTarget,
    method: &'a MethodIdentity,
    pcm: &'a IdentifiedPcm,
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
        let (sample_rate, channels, frames) = (pcm.sample_rate(), pcm.channels(), pcm.len());
        let mut findings = Vec::new();
        if !pcm.matches_output(ir) {
            findings.push(finding(&context, "geometry", Severity::Stop, format!(
                "expected {} Hz, {} channels, {} frames{}; observed {sample_rate} Hz, {channels} channels, Some({frames}) frames, Pcm24",
                OUTPUT_RATE, OUTPUT_CHANNELS, ir.length(),
                if final_mix { ", PCM24" } else { "" },
            ))?);
        }
        MeasurementResult::new(
            context,
            MeasurementState::Measured(PhysicalMetric::Geometry {
                sample_rate,
                channels,
                frames,
            }),
            findings,
        )
    }

    fn saturation(&self, peaks: Option<&Peaks>) -> Result<PhysicalResult> {
        let context = self.context("saturation", "CAL-11")?;
        let Some(peaks) = peaks else {
            return unavailable(context, "PCM geometry or finiteness check failed");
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

    fn true_peak(&self, peaks: Option<&Peaks>) -> Result<PhysicalResult> {
        let context = self.context("true_peak", "CAL-12")?;
        let Some(peaks) = peaks else {
            return unavailable(context, "PCM geometry or finiteness check failed");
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
    hash.update(target.ir_hash().as_bytes());
    hash.update(target.pcm_hash().as_bytes());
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

fn pcm_hash(sample_rate: u32, channels: usize) -> Sha256 {
    let mut hash = Sha256::new();
    hash.update(b"otohane.normalized-pcm.v1\0");
    hash.update(sample_rate.to_le_bytes());
    hash.update((channels as u64).to_le_bytes());
    hash.update([0]);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn true_peak_boundaries_and_clipping_match_whole_fir() {
        let mut data = vec![0.; 2 * 104];
        for i in [0, 30, 31, 32, 33, 63, 64, 95, 96, 103] {
            data[2 * i] = POSITIVE_PCM24_LIMIT;
            data[2 * i + 1] = NEGATIVE_PCM24_LIMIT;
        }
        let mut events = Vec::new();
        let expected = otohane_dsp::true_peak::true_peak_8x_with(
            &data,
            2,
            TRUE_PEAK_LIMIT_LINEAR,
            |t, ch, v| add_peak(&mut events, t.div_euclid(8), ch, v),
        )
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
}
