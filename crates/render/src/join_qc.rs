use crate::types::RenderMeasurement;
use std::io;

use otohane_dsp::seam_level::{
    join_attenuation, quantile, window_levels, JOIN_CENTER_WINDOW_SECONDS,
    JOIN_SIDE_WINDOW_SECONDS, SEAM_FLOOR_QUANTILE, SEAM_FLOOR_WINDOW_SECONDS,
};
use otohane_io::audio::AudioReader;
use otohane_plan::{
    measurement::{FiniteValue, MeasurementResult, MeasurementState},
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
    timeline::{SeamTransition, TimelineIr},
    Result,
};

use crate::physical_qc::{method_identity, IdentifiedPcm, OUTPUT_RATE};

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JoinAttenuation {
    pub program_frame: i64,
    pub attenuation_db: FiniteValue,
}

struct Join {
    index: usize,
    frame: i64,
    zone: (i64, i64),
    left_source_end: i64,
    right_source_start: i64,
}

pub(crate) struct JoinMeasurement {
    index: usize,
    state: MeasurementState<JoinAttenuation>,
}

pub(crate) struct JoinPlan<'a> {
    report: RenderMeasurement<'a>,
    audio: &'a AudioIdentity,
    joins: Vec<Join>,
    mono: Option<crate::physical_qc::VoiceFrames<'a>>,
    floor: Option<f64>,
}

impl JoinPlan<'_> {
    pub(crate) fn needs_source(&self) -> bool {
        !self.joins.is_empty() && self.mono.is_some()
    }

    pub(crate) fn measure(&self, reader: &mut AudioReader) -> Vec<JoinMeasurement> {
        let Some(mono) = &self.mono else {
            return self.no_source();
        };
        if reader.info().sample_rate != OUTPUT_RATE
            || reader.info().frames as i64 != self.audio.media().frames()
        {
            return self
                .joins
                .iter()
                .map(|join| JoinMeasurement {
                    index: join.index,
                    state: unmeasured(
                        "CAL-21 reference unavailable: join reference geometry differs from rendered voice source",
                    ),
                })
                .collect();
        }
        self.joins
            .iter()
            .map(|join| JoinMeasurement {
                index: join.index,
                state: measure_join(join, mono, self.floor, reader),
            })
            .collect()
    }

    pub(crate) fn no_source(&self) -> Vec<JoinMeasurement> {
        self.joins
            .iter()
            .map(|join| JoinMeasurement {
                index: join.index,
                state: unmeasured("CAL-21 voice or reference geometry does not match the timeline"),
            })
            .collect()
    }

    pub(crate) fn unavailable(&self, error: &io::Error) -> Vec<JoinMeasurement> {
        if self.needs_source() {
            self.joins
                .iter()
                .map(|join| JoinMeasurement {
                    index: join.index,
                    state: unmeasured(&format!("CAL-21 reference unavailable: {error}")),
                })
                .collect()
        } else {
            self.no_source()
        }
    }

    pub(crate) fn bind(
        &self,
        states: Vec<JoinMeasurement>,
    ) -> Result<Vec<MeasurementResult<JoinAttenuation>>> {
        states
            .into_iter()
            .map(|JoinMeasurement { index, state }| {
                let context =
                    self.report
                        .seam(index, "join-attenuation", false, [("contract", "CAL-21")])?;
                MeasurementResult::new(context, state, vec![])
            })
            .collect()
    }
}

pub(crate) fn plan_join_attenuation<'a>(
    snapshot: &'a InputSnapshot,
    ir: &'a TimelineIr,
    ir_sha256: ContentHash,
    voice: &'a IdentifiedPcm<'a>,
    audio: &'a AudioIdentity,
) -> Result<JoinPlan<'a>> {
    let joins: Vec<_> = ir
        .seams()
        .iter()
        .filter_map(|seam| {
            let index = seam.boundary_index;
            let left = ir.items()[index].voice()?;
            let right = ir.items()[index + 1].voice()?;
            if left.source().end() == right.source().start()
                && left.material().bundle().render_voice().id()
                    == right.material().bundle().render_voice().id()
            {
                return None;
            }
            let b = seam.at.value();
            let zone = crate::postreview::cut_defects::seam_bounds(*seam);
            let (frame, left_source_end, right_source_start) = match seam.transition {
                SeamTransition::Crossfade(fade) => (
                    zone.1,
                    fade.left_read.end().value(),
                    fade.right_read.end().value(),
                ),
                _ => (
                    b,
                    left.source().end().value(),
                    right.source().start().value(),
                ),
            };
            Some(Join {
                index,
                frame,
                zone,
                left_source_end,
                right_source_start,
            })
        })
        .collect();
    let method = method_identity("join-attenuation")?;
    let hash = voice.sha256();

    let mono = (!joins.is_empty() && crate::types::render_source_matches(snapshot, audio))
        .then(|| crate::physical_qc::voice_frames(voice, ir))
        .flatten();
    let mut levels = Vec::new();
    if let Some(pcm) = mono {
        let window = (f64::from(OUTPUT_RATE) * SEAM_FLOOR_WINDOW_SECONDS).round() as usize;
        let step = window * 128;
        for start in (0..pcm.len()).step_by(step) {
            let data = read_voice(pcm, start..(start + step).min(pcm.len()))?;
            levels.extend(window_levels(&data, window).map_err(otohane_plan::Error::Invalid)?);
        }
    }
    let floor = quantile(&mut levels, SEAM_FLOOR_QUANTILE);
    Ok(JoinPlan {
        report: RenderMeasurement::new(snapshot, ir, ir_sha256, hash, method)?,
        audio,
        joins,
        mono,
        floor,
    })
}

fn read_voice(voice: &IdentifiedPcm<'_>, range: std::ops::Range<usize>) -> Result<Vec<f64>> {
    Ok(voice
        .read(range)?
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[l, r]| (l + r) / 2.)
        .collect())
}

fn measure_join(
    join: &Join,
    voice: &IdentifiedPcm<'_>,
    floor: Option<f64>,
    source: &mut AudioReader,
) -> MeasurementState<JoinAttenuation> {
    let rate = f64::from(OUTPUT_RATE);
    let span = ((JOIN_SIDE_WINDOW_SECONDS + JOIN_CENTER_WINDOW_SECONDS) * rate).round() as i64;
    let begin = join.zone.0 - span;
    let Some(end) = join.zone.1.checked_add(span) else {
        return unmeasured("CAL-21 window overflows the program clock");
    };
    let left_begin = join.left_source_end - (join.frame - begin);
    let Some(right_end) = join.right_source_start.checked_add(end - join.frame) else {
        return unmeasured("CAL-21 window overflows the source clock");
    };
    if begin < 0
        || left_begin < 0
        || end > voice.len() as i64
        || right_end > source.info().frames as i64
    {
        return unmeasured("CAL-21 needs both outer windows in the program and source");
    }
    let reference = (|| {
        let mut reference = read_mono(source, left_begin, join.left_source_end)?;
        reference.extend(read_mono(source, join.right_source_start, right_end)?);
        Ok::<_, io::Error>(reference)
    })();
    let reference = match reference {
        Ok(reference) => reference,
        Err(error) => return unmeasured(&format!("CAL-21 reference read failed: {error}")),
    };
    let at = (join.frame - begin) as usize;
    let zone = (
        (join.zone.0 - begin) as usize,
        (join.zone.1 - begin) as usize,
    );
    let Ok(data) = read_voice(voice, begin as usize..end as usize) else {
        return unmeasured("CAL-21 voice read failed");
    };
    let attenuation = join_attenuation(&data, &reference, at, zone, rate, floor);
    match attenuation {
        Some(value) => match FiniteValue::new(value) {
            Ok(attenuation_db) => MeasurementState::Measured(JoinAttenuation {
                program_frame: join.frame,
                attenuation_db,
            }),
            Err(_) => unmeasured("CAL-21 attenuation is not finite"),
        },
        None => MeasurementState::NotApplicable {
            reason: "both outer windows must exceed the full-voice floor by 10 dB".into(),
        },
    }
}

fn unmeasured(reason: &str) -> MeasurementState<JoinAttenuation> {
    MeasurementState::Unmeasured {
        reason: reason.into(),
    }
}

pub(crate) fn read_mono(source: &mut AudioReader, start: i64, end: i64) -> io::Result<Vec<f64>> {
    source.seek_frame(start as u64)?;
    let channels = source.info().channels as usize;
    let frames = (end - start) as usize;
    let mut pcm = vec![0.0; frames * channels];
    if source.read_frames(&mut pcm)? != frames {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "short reference read",
        ));
    }
    Ok(pcm
        .chunks_exact(channels)
        .map(|frame| frame.iter().sum::<f64>() / channels as f64)
        .collect())
}
