use crate::types::RenderMeasurement;
use std::io;

use otohane_dsp::onset::{source_onset, SourceOnset};
use otohane_io::audio::AudioReader;
use otohane_plan::{
    decisions::Severity,
    measurement::{FiniteValue, MeasurementResult, MeasurementState},
    snapshot::{AudioIdentity, AudioRole, ContentHash, InputSnapshot},
    timeline::TimelineIr,
    Result,
};

use crate::{
    join_qc::read_mono,
    physical_qc::{finding, method_identity, IdentifiedPcm},
};

type OnsetOutcome = std::result::Result<Option<SourceOnset>, io::Error>;

#[derive(Clone, Copy)]
struct OnsetCut {
    seam: usize,
    program_frame: i64,
    source_cut_frame: i64,
}

pub(crate) struct OnsetMeasurement {
    cut: OnsetCut,
    outcome: OnsetOutcome,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OnsetDiagnostic {
    pub program_frame: i64,
    pub source_cut_frame: i64,
    pub floor_db: FiniteValue,
    pub sound_before_cut_frames: Option<usize>,
}

pub(crate) struct OnsetPlan<'a> {
    report: RenderMeasurement<'a>,
    audio: &'a AudioIdentity,
    cuts: Vec<OnsetCut>,
    rate: u32,
    identity_error: Option<String>,
}

impl OnsetPlan<'_> {
    pub(crate) fn needs_source(&self) -> bool {
        !self.cuts.is_empty() && self.identity_error.is_none()
    }

    pub(crate) fn measure(&self, reader: &mut AudioReader) -> Vec<OnsetMeasurement> {
        if let Some(error) = &self.identity_error {
            return self.errors(error);
        }
        let info = reader.info();
        if info.sample_rate != self.rate || info.frames as i64 != self.audio.media().frames() {
            return self.errors("CAL-36 source geometry differs from snapshot");
        }
        self.cuts
            .iter()
            .map(|&cut| OnsetMeasurement {
                cut,
                outcome: source_onset(
                    self.rate,
                    info.frames as usize,
                    cut.source_cut_frame as usize,
                    |start, end| read_mono(reader, start as i64, end as i64),
                ),
            })
            .collect()
    }

    pub(crate) fn no_source(&self) -> Vec<OnsetMeasurement> {
        self.identity_error
            .as_deref()
            .map_or_else(Vec::new, |error| self.errors(error))
    }

    fn errors(&self, reason: &str) -> Vec<OnsetMeasurement> {
        self.cuts
            .iter()
            .map(|&cut| OnsetMeasurement {
                cut,
                outcome: Err(io::Error::other(reason.to_owned())),
            })
            .collect()
    }

    pub(crate) fn unavailable(&self, error: &io::Error) -> Vec<OnsetMeasurement> {
        if self.needs_source() {
            self.errors(&error.to_string())
        } else {
            self.no_source()
        }
    }

    pub(crate) fn bind(
        &self,
        states: Vec<OnsetMeasurement>,
    ) -> Result<Vec<MeasurementResult<OnsetDiagnostic>>> {
        states.into_iter().map(|OnsetMeasurement { cut, outcome }| {
                let OnsetCut { seam, program_frame, source_cut_frame } = cut;
                let conditions = [("contract", "CAL-36"), ("source_role", "edit")];
                let context = self.report.seam(seam, "source-onset", false, conditions)?;
                let mut findings = Vec::new();
                let state = match outcome {
                    Ok(Some(value)) => {
                        if let Some(frames) = value.sound_before_cut_frames {
                            findings.push(finding(
                                &context,
                                &seam.to_string(),
                                Severity::Report,
                                format!("source activity extends {frames} frames before the cut at program frame {program_frame}"),
                            )?);
                        }
                        MeasurementState::Measured(OnsetDiagnostic {
                            program_frame,
                            source_cut_frame,
                            floor_db: FiniteValue::new(value.floor_db)?,
                            sound_before_cut_frames: value.sound_before_cut_frames,
                        })
                    }
                    Ok(None) => MeasurementState::Unmeasured {
                        reason: "CAL-36 requires a measurable source floor and both sides of the cut"
                            .into(),
                    },
                    Err(error) => MeasurementState::Unmeasured {
                        reason: format!("CAL-36: {error}"),
                    },
                };
                MeasurementResult::new(context, state, findings)
            })
            .collect()
    }
}

pub(crate) fn plan_source_onsets<'a>(
    snapshot: &'a InputSnapshot,
    ir: &'a TimelineIr,
    ir_sha256: ContentHash,
    voice: &IdentifiedPcm<'_>,
    audio: &'a AudioIdentity,
) -> Result<OnsetPlan<'a>> {
    let cuts = crate::types::voice_joins_across_silence(ir)
        .filter(|(_, left, right)| left.source().end() != right.source().start())
        .map(|(seam, _, right)| OnsetCut {
            seam,
            program_frame: right.program().start().value(),
            source_cut_frame: right.source().start().value(),
        })
        .collect();
    let rate = ir.clock().rate().hz();
    let method = method_identity("source-onset")?;
    let hash = voice.sha256();

    let geometry_matches =
        snapshot.audio(AudioRole::Edit) == Some(audio) && voice.sample_rate == rate;
    let identity_error = if ir.items().iter().all(|item| item.voice().is_none()) {
        None
    } else if audio.role() != AudioRole::Edit {
        Some("CAL-36 is only established for original edit audio".into())
    } else if !geometry_matches {
        Some("CAL-36 source or PCM does not match the timeline".into())
    } else {
        None
    };
    Ok(OnsetPlan {
        report: RenderMeasurement::new(snapshot, ir, ir_sha256, hash, method)?,
        audio,
        cuts,
        rate,
        identity_error,
    })
}
