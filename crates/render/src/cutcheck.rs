use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_io::audio::AudioReader;
use otohane_plan::{
    decisions::Severity,
    measurement::{MeasurementContext, MeasurementResult, MeasurementTarget, RenderScope},
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
    timeline::TimelineIr,
    Result,
};
use otohane_render::{
    postreview::cut_defects::{
        edited_seams, join_contains_click, measure_cut_defects, seam_bounds,
    },
    AlignmentMetrics,
};

use crate::physical_qc::{finding, method_identity, IdentifiedPcm, OUTPUT_CHANNELS, OUTPUT_RATE};

pub mod ctc_boundary;
#[cfg(test)]
mod defects;
pub mod script;
pub mod script_review;
#[cfg(test)]
mod tests;

pub(crate) struct CutPlan<'ir, 'voice, 'samples> {
    ir: &'ir TimelineIr,
    context: MeasurementContext,
    voice: &'voice IdentifiedPcm<'samples>,
    source: &'ir AudioIdentity,
    geometry_ok: bool,
}

impl CutPlan<'_, '_, '_> {
    pub(crate) fn needs_source(&self) -> bool {
        self.geometry_ok
    }

    /// Cache hits skip the alignment but must still prove the current source
    /// matches the snapshot.
    pub(crate) fn verify_source_geometry(&self, reader: &AudioReader) -> io::Result<()> {
        if !self.geometry_ok {
            return Err(io::Error::other(
                "voice or source geometry differs from the timeline",
            ));
        }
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
        Ok(())
    }

    pub(crate) fn measure(&self, reader: &mut AudioReader) -> io::Result<AlignmentMetrics> {
        self.verify_source_geometry(reader)?;
        let info = reader.info();
        let mut source = Reduced::new(info.frames as usize, |range, mono| {
            read_source(reader, info.channels as usize, range, mono)
        });
        let mut voice = Reduced::new(self.voice.len(), |range, mono| {
            let data = self.voice.read(range).map_err(io::Error::other)?;
            mono.extend(
                data.as_chunks::<2>()
                    .0
                    .iter()
                    .map(crate::postreview::cut_defects::downmix),
            );
            Ok(())
        });
        let result = measure_cut_defects(&mut voice, &mut source, self.voice, self.ir);
        crate::build_timing::record_elapsed(
            crate::build_timing::TimingStage::CutcheckSourceResample,
            source.elapsed.as_nanos() as u64,
        );
        result.map_err(io::Error::other)
    }

    pub(crate) fn no_source(&self) -> io::Result<AlignmentMetrics> {
        Err(io::Error::other(
            "voice or source geometry differs from the timeline",
        ))
    }

    pub(crate) fn unavailable(&self, error: &io::Error) -> io::Result<AlignmentMetrics> {
        if self.needs_source() {
            Err(io::Error::other(error.to_string()))
        } else {
            self.no_source()
        }
    }

    pub(crate) fn bind(
        &self,
        measured: io::Result<AlignmentMetrics>,
    ) -> Result<MeasurementResult<AlignmentMetrics>> {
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

pub(crate) fn plan_cut_defects<'ir, 'voice, 'samples>(
    snapshot: &'ir InputSnapshot,
    ir: &'ir TimelineIr,
    timeline_sha256: ContentHash,
    voice: &'voice IdentifiedPcm<'samples>,
    source: &'ir AudioIdentity,
) -> Result<CutPlan<'ir, 'voice, 'samples>> {
    let pcm_id = voice.sha256();

    let method = method_identity("source-aligned-cutcheck")?;
    let target =
        MeasurementTarget::rendered(snapshot, ir, timeline_sha256, pcm_id, RenderScope::Voice)?;
    let context = crate::types::required_context(
        "voice.cutcheck.alignment",
        target,
        method,
        BTreeMap::from([("contract".into(), "CAL-15/CAL-16/CAL-17".into())]),
    )?;
    let geometry_ok = voice.channels == OUTPUT_CHANNELS
        && voice.sample_rate == OUTPUT_RATE
        && voice.valid(ir)
        && crate::types::render_source_matches(snapshot, source);
    Ok(CutPlan {
        ir,
        context,
        voice,
        source,
        geometry_ok,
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
            let converted = otohane_dsp::ncc::resample_mono8(&self.mono);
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
