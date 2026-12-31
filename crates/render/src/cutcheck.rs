use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use crate::{
    build_cache::{sha256_json, BuildCache, CacheKind},
    build_timing::{self, TimingStage},
    invalid,
    postreview::cut_defects::{
        edited_seams, join_contains_click, measure_cut_defects, seam_bounds,
    },
    AlignmentMetrics,
};
use otohane_io::audio::AudioReader;
use otohane_plan::{
    decisions::Severity,
    measurement::{MeasurementContext, MeasurementResult, MeasurementTarget, RenderScope},
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
    timeline::TimelineIr,
    Result,
};

use crate::physical_qc::{finding, method_identity, IdentifiedPcm, StereoVoice, OUTPUT_RATE};

pub mod ctc_boundary;
#[cfg(test)]
mod defects;
pub mod script;
pub mod script_review;
#[cfg(test)]
mod tests;

pub(crate) struct CutPlan<'ir, 'voice> {
    ir: &'ir TimelineIr,
    context: MeasurementContext,
    voice: Option<StereoVoice<'voice>>,
    source: &'ir AudioIdentity,
    cache: Option<BuildCache>,
    cache_key: String,
    cached: Option<AlignmentMetrics>,
}

pub const ALIGNMENT_CHECK: &str = "voice.cutcheck.alignment";
const CACHE_SCHEMA: &str = "otohane.voice-cutcheck-measurements.v1";
const GEOMETRY_MISMATCH: &str = "voice or source geometry differs from the timeline";

impl CutPlan<'_, '_> {
    pub(crate) fn needs_source(&self) -> bool {
        self.voice.is_some()
    }

    fn verified_voice(&self, reader: &AudioReader) -> io::Result<StereoVoice<'_>> {
        let Some(voice) = self.voice else {
            return Err(io::Error::other(GEOMETRY_MISMATCH));
        };
        let info = reader.info();
        if info.frames != self.source.media().frames() as u64
            || info.frames < 24_000
            || info.sample_rate != OUTPUT_RATE
            || !(1..=2).contains(&info.channels)
        {
            return Err(io::Error::other(
                "raw PCM geometry differs from the input snapshot",
            ));
        }
        Ok(voice)
    }

    pub(crate) fn measure(&self, reader: &mut AudioReader) -> io::Result<AlignmentMetrics> {
        match &self.cached {
            Some(metrics) => self.verified_voice(reader).map(|_| metrics.clone()),
            None => build_timing::measure(TimingStage::CutcheckAlignment, || self.align(reader)),
        }
    }

    fn align(&self, reader: &mut AudioReader) -> io::Result<AlignmentMetrics> {
        let pcm = self.verified_voice(reader)?;
        let info = reader.info();
        let mut source = Reduced::new(info.frames as usize, |range, mono| {
            read_source(reader, info.channels as usize, range, mono)
        });
        let mut voice = Reduced::new(pcm.len(), |range, mono| {
            let data = pcm.stereo(range).map_err(io::Error::other)?;
            mono.extend(data.iter().map(crate::postreview::cut_defects::downmix));
            Ok(())
        });
        let result = measure_cut_defects(&mut voice, &mut source, pcm, self.ir);
        build_timing::record_elapsed(
            TimingStage::CutcheckSourceResample,
            source.elapsed.as_nanos() as u64,
        );
        result.map_err(io::Error::other)
    }

    pub(crate) fn unmeasured(
        &self,
        source_error: Option<&io::Error>,
    ) -> io::Result<AlignmentMetrics> {
        Err(io::Error::other(match source_error {
            Some(error) if self.needs_source() => error.to_string(),
            _ => GEOMETRY_MISMATCH.into(),
        }))
    }

    pub(crate) fn bind(
        &self,
        measured: io::Result<AlignmentMetrics>,
    ) -> Result<MeasurementResult<AlignmentMetrics>> {
        if let (Some(cache), None, Ok(metrics)) = (&self.cache, &self.cached, &measured) {
            let _ = cache.store(
                CacheKind::VoiceQc,
                &self.cache_key,
                CACHE_SCHEMA,
                &self.context.target().pcm_hash().to_hex(),
                metrics,
                &[],
            );
        }
        crate::types::bind_measurement(
            self.context.clone(),
            measured.map_err(|e| format!("cutcheck source alignment: {e}")),
            |context, measurement| {
                let mut findings = Vec::new();
                let rate = f64::from(OUTPUT_RATE);
                for duplicate in &measurement.m2 {
                    let suffix = format!(
                        "duplicate-{}-{}",
                        duplicate.seg_pair[0], duplicate.seg_pair[1]
                    );
                    findings.push(finding(
                        context,
                        &suffix,
                        Severity::Report,
                        format!(
                            "source material repeats for {:.3} seconds",
                            duplicate.overlap_s
                        ),
                    )?);
                }
                let cuts: Vec<_> = edited_seams(self.ir).collect();
                let mut seen = BTreeSet::new();
                for click in &measurement.m5 {
                    let at = (click.click_at * rate).round() as i64;
                    let edited = cuts.iter().find(|&&seam| {
                        let (start, end) = seam_bounds(seam);
                        join_contains_click(start, end, at, rate)
                    });
                    let (suffix, severity) =
                        if let Some(seam) = edited {
                            (format!("seam-{}", seam.boundary_index), Severity::Review)
                        } else if self.ir.items().iter().filter_map(|item| item.voice()).any(
                            |clip| {
                                clip.program().start().value() <= at
                                    && at < clip.program().end().value()
                            },
                        ) {
                            (format!("body-{at}"), Severity::Report)
                        } else {
                            (format!("outside-voice-{at}"), Severity::Report)
                        };
                    if seen.insert(suffix.clone()) {
                        findings.push(finding(
                            context,
                            &suffix,
                            severity,
                            format!(
                                "click at program frame {at}: {:.1}x, {:.1} dB, floor {:.1} dB",
                                click.click, click.level_db, click.floor_db
                            ),
                        )?);
                    }
                }
                Ok(findings)
            },
        )
    }
}

pub(crate) fn plan_cut_defects<'ir, 'voice>(
    snapshot: &'ir InputSnapshot,
    ir: &'ir TimelineIr,
    timeline_sha256: ContentHash,
    voice: &'voice IdentifiedPcm,
    source: &'ir AudioIdentity,
    voice_identity_sha256: Option<&str>,
) -> io::Result<CutPlan<'ir, 'voice>> {
    let pcm_id = voice.sha256();

    let method = method_identity("source-aligned-cutcheck").map_err(invalid)?;
    let target =
        MeasurementTarget::rendered(snapshot, ir, timeline_sha256, pcm_id, RenderScope::Voice)
            .map_err(invalid)?;
    let context = crate::types::required_context(
        ALIGNMENT_CHECK,
        target,
        method,
        BTreeMap::from([("contract".into(), "CAL-15/CAL-16/CAL-17".into())]),
    )
    .map_err(invalid)?;
    let voice = voice
        .stereo_voice(ir)
        .filter(|_| crate::types::render_source_matches(snapshot, source));
    let cache_key = sha256_json(&serde_json::json!({
        "schema":CACHE_SCHEMA,
        "voice_pcm_sha256":pcm_id.to_hex(),
        "source_media_sha256":source.sha256().to_hex(),
        "source_media_id":source.media().id().as_str(),
        "voice_identity_sha256":voice_identity_sha256
            .map_or_else(|| timeline_sha256.to_hex(), str::to_owned),
        "product_code":otohane_foundation::product_code::current(),
    }))?;
    let cache = BuildCache::from_env();
    let cached = cache.as_ref().and_then(|cache| {
        cache
            .load(CacheKind::VoiceQc, &cache_key, CACHE_SCHEMA)
            .ok()
            .map(|hit| hit.value)
    });
    Ok(CutPlan {
        ir,
        context,
        voice,
        source,
        cache,
        cache_key,
        cached,
    })
}

use std::ops::Range;

fn read_source(
    reader: &mut AudioReader,
    channels: usize,
    range: Range<usize>,
    mono: &mut Vec<f64>,
) -> io::Result<()> {
    let mut pcm = vec![0.; range.len() * channels];
    reader.seek_frame(range.start as u64)?;
    if reader.read_frames(&mut pcm)? != range.len() {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short cutcheck source read",
        ));
    }
    mono.extend(pcm.chunks_exact(channels).map(|frame| {
        if let [left, right] = *frame {
            crate::postreview::cut_defects::downmix(&[left, right])
        } else {
            f64::from(frame[0] as f32)
        }
    }));
    Ok(())
}

const PAGE: usize = 16384;
const CACHE: usize = 64 * PAGE;
const DECIMATION: usize = 6;
const FIR_RADIUS: usize = 60;

struct Reduced<F> {
    frames: usize,
    read_pcm: F,
    base: usize,
    data: Vec<f64>,
    mono: Vec<f64>,
    elapsed: std::time::Duration,
}

impl<F: FnMut(Range<usize>, &mut Vec<f64>) -> io::Result<()>> Reduced<F> {
    fn new(frames: usize, read_pcm: F) -> Self {
        Self {
            frames,
            read_pcm,
            base: 0,
            data: Vec::with_capacity(CACHE),
            mono: Vec::new(),
            elapsed: std::time::Duration::ZERO,
        }
    }

    fn extend(&mut self, end: usize) -> io::Result<()> {
        while self.base + self.data.len() < end {
            if self.data.len() + PAGE > CACHE {
                let drop = PAGE * 4;
                self.data.drain(..drop);
                self.base += drop;
            }
            let center = (self.base + self.data.len()) * DECIMATION;
            let first = center.saturating_sub(FIR_RADIUS);
            let stop = (center + PAGE * DECIMATION).min(self.frames);
            let last = stop.saturating_add(FIR_RADIUS).min(self.frames);
            self.mono.clear();
            (self.read_pcm)(first..last, &mut self.mono)?;
            let converted = otohane_dsp::resample::resample_mono8(&self.mono);
            let i = (center - first) / DECIMATION;
            let block = &converted[i..i + (stop - center).div_ceil(DECIMATION)];
            if !block.iter().all(|x| x.is_finite()) {
                return Err(io::Error::other("nonfinite resampled PCM"));
            }
            self.data.extend_from_slice(block);
        }
        Ok(())
    }
}

impl<F: FnMut(Range<usize>, &mut Vec<f64>) -> io::Result<()>> otohane_dsp::ncc::Signal
    for Reduced<F>
{
    fn sample_count(&self) -> usize {
        self.frames.div_ceil(DECIMATION)
    }
    fn read(&mut self, r: Range<usize>) -> Option<&[f64]> {
        if r.start > r.end || r.end > self.sample_count() || r.len() > CACHE - 5 * PAGE {
            return None;
        }
        if r.start < self.base || r.start > self.base + self.data.len() {
            self.base = r.start / PAGE * PAGE;
            self.data.clear();
        }
        if r.end > self.base + self.data.len() {
            let start = std::time::Instant::now();
            self.extend(r.end).ok()?;
            self.elapsed += start.elapsed();
        }
        self.data.get(r.start - self.base..r.end - self.base)
    }
}
