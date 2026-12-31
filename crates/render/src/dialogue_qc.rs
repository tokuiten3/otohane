use crate::types::invalid;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use otohane_dsp::dialogue_gap::{
    gap_run, shorten_proposal, LINE_GAP_MIX_WINDOW_SECONDS, LINE_GAP_NO_VOICE_SECONDS,
};
use otohane_plan::{
    decisions::{Id, Severity},
    interval::{DisjointSpans, SourceRange},
    measurement::{
        MeasurementContext, MeasurementContextInput, MeasurementResult, MeasurementState,
        MeasurementTarget, RenderScope,
    },
    se::Playback,
    snapshot::{ContentHash, InputSnapshot},
    time::Source,
    timeline::TimelineIr,
};
use serde::Serialize;

use crate::physical_qc::{finding, method_identity, IdentifiedPcm};

#[derive(Clone)]
pub struct DialoguePair {
    pub previous_id: Id,
    pub previous: SourceRange,
    pub next_id: Id,
    pub next: SourceRange,
}

impl DialoguePair {
    fn key(&self) -> String {
        format!(
            "{}.{}.{}",
            self.previous_id.as_str().len(),
            self.previous_id.as_str(),
            self.next_id.as_str()
        )
    }

    pub fn measurement_id(&self) -> String {
        format!("voice.dialogue-gap.{}", self.key())
    }
}

pub struct DialogueEvidence<'a> {
    pub snapshot_sha256: ContentHash,
    pub pairs: Vec<DialoguePair>,
    pub readings: &'a DisjointSpans<Source>,
    pub coverage: &'a DisjointSpans<Source>,
    pub vocal: &'a DisjointSpans<Source>,
    pub nonlexical: &'a DisjointSpans<Source>,
}

#[derive(Debug, Serialize)]
pub struct DialogueGapMetric {
    pub previous: String,
    pub next: String,
    pub source_gap: (i64, i64),
    pub kept_program: Vec<(i64, i64)>,
    pub longest_without_vocal: (i64, i64),
    pub longest_also_without_se: (i64, i64),
    pub proposed_delete: Option<DeleteCandidate>,
}

#[derive(Debug, Serialize)]
pub struct DeleteCandidate {
    pub source: (i64, i64),
    pub program: (i64, i64),
}

pub const MISSING_EVIDENCE_CHECK: &str = "voice.dialogue-gap";

pub(crate) fn unmeasured_dialogue_gap(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_sha256: ContentHash,
    voice: &IdentifiedPcm<'_>,
) -> io::Result<MeasurementResult<DialogueGapMetric>> {
    let context = crate::types::required_context(
        MISSING_EVIDENCE_CHECK,
        MeasurementTarget::rendered(snapshot, ir, ir_sha256, voice.sha256(), RenderScope::Voice)
            .map_err(invalid)?,
        meter()?,
        BTreeMap::from([("contract".into(), "CAL-07/CAL-08".into())]),
    )
    .map_err(invalid)?;
    MeasurementResult::new(
        context,
        MeasurementState::Unmeasured {
            reason: "解析に台詞間の原音観測がありません。analyze を再実行してください".into(),
        },
        vec![],
    )
    .map_err(invalid)
}

fn meter() -> io::Result<otohane_plan::observation::MethodIdentity> {
    method_identity("dialogue-gap").map_err(invalid)
}

fn clips_in_program(clips: &[(i64, i64, i64)], start: i64, end: i64) -> &[(i64, i64, i64)] {
    let first = clips.partition_point(|&(_, p1, _)| p1 <= start);
    let last = clips.partition_point(|&(p0, _, _)| p0 < end);
    &clips[first..last]
}

pub fn check_dialogue_gaps(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_sha256: ContentHash,
    voice: &IdentifiedPcm<'_>,
    evidence: &DialogueEvidence<'_>,
) -> io::Result<Vec<MeasurementResult<DialogueGapMetric>>> {
    let clock = snapshot.bundle().clock();
    let extent = snapshot.bundle().extent();
    let observed = [
        evidence.coverage,
        evidence.vocal,
        evidence.nonlexical,
        evidence.readings,
    ];
    if evidence.snapshot_sha256 != snapshot.identity()
        || observed.iter().any(|spans| spans.clock() != clock)
    {
        return Err(invalid(
            "dialogue evidence does not belong to the source snapshot",
        ));
    }
    for spans in observed {
        for span in spans.spans() {
            if !extent.contains(*span).map_err(invalid)? {
                return Err(invalid("dialogue observation exceeds source frames"));
            }
        }
    }
    if evidence.pairs.is_empty() {
        return Ok(Vec::new());
    }

    let target =
        MeasurementTarget::rendered(snapshot, ir, ir_sha256, voice.sha256(), RenderScope::Voice)
            .map_err(invalid)?;
    let meter = meter()?;
    let clips: Vec<_> = ir
        .items()
        .iter()
        .filter_map(|item| item.voice())
        .map(|clip| {
            (
                clip.program().start().value(),
                clip.program().end().value(),
                clip.source().start().value(),
            )
        })
        .collect();
    let placement_range = |placement: &otohane_plan::se::SePlacement| {
        (
            placement.program().start().value(),
            placement.program().end().value(),
        )
    };
    let se: Vec<_> = ir.se().iter().map(placement_range).collect();
    let vocal: Vec<_> = evidence
        .vocal
        .union(evidence.nonlexical)
        .map_err(invalid)?
        .spans()
        .iter()
        .map(|span| (span.start().value(), span.end().value()))
        .collect();
    let mut protection =
        crate::types::retained_program_spans(ir, evidence.nonlexical).map_err(invalid)?;
    protection.extend(
        ir.se()
            .iter()
            .filter(|placement| matches!(placement.playback(), Playback::Once))
            .map(placement_range),
    );
    let rate = f64::from(ir.clock().rate().hz());
    let window = (rate * LINE_GAP_MIX_WINDOW_SECONDS).round().max(1.0) as usize;
    let levels = voice_levels(voice, ir, window)?;

    let mut seen = BTreeSet::new();
    evidence
        .pairs
        .iter()
        .map(|pair| {
            if pair.previous_id == pair.next_id
                || !extent.contains(pair.previous).map_err(invalid)?
                || !extent.contains(pair.next).map_err(invalid)?
                || pair.previous.end().value() > pair.next.start().value()
                || !seen.insert((&pair.previous_id, &pair.next_id))
            {
                return Err(invalid("dialogue gap endpoints are invalid"));
            }
            let gap = (pair.previous.end().value(), pair.next.start().value());
            let key = pair.key();
            let context = MeasurementContext::new(MeasurementContextInput {
                id: pair.measurement_id(),
                check_id: "voice.dialogue-gap".into(),
                target: target.clone(),
                method: meter.clone(),
                required: true,
                conditions: BTreeMap::from([
                    ("contract".into(), "CAL-07/CAL-08".into()),
                    ("source_gap".into(), format!("{}..{}", gap.0, gap.1)),
                    ("previous_line".into(), pair.previous_id.as_str().into()),
                    ("next_line".into(), pair.next_id.as_str().into()),
                ]),
            })
            .map_err(invalid)?;
            let previous = ir.map_source_end(pair.previous.end()).map_err(invalid)?;
            let next = ir.map_source_point(pair.next.start()).map_err(invalid)?;
            let pair_clips: Vec<_> = match (previous, next) {
                (Some(previous), Some(next))
                    if gap.0 < gap.1 && previous.value() < next.value() =>
                {
                    clips_in_program(&clips, previous.value(), next.value())
                        .iter()
                        .map(|&(p0, p1, s0)| {
                            let start = p0.max(previous.value());
                            let end = p1.min(next.value());
                            (start, end, s0 + (start - p0))
                        })
                        .collect()
                }
                _ => vec![],
            };
            let first = vocal.partition_point(|&(_, end)| end <= gap.0);
            let last = vocal.partition_point(|&(start, _)| start < gap.1);
            let run = gap_run(&pair_clips, gap, &vocal[first..last], &se);
            let state = if run.program.is_empty() {
                MeasurementState::NotApplicable {
                    reason: "the adopted lines have no kept source gap".into(),
                }
            } else {
                let coverage = run.program.iter().all(|&(start, end)| {
                    clips_in_program(&pair_clips, start, end)
                        .iter()
                        .all(|&(p0, p1, s0)| {
                            SourceRange::from_values(
                                clock,
                                s0 + start.max(p0) - p0,
                                s0 + end.min(p1) - p0,
                            )
                            .and_then(|span| evidence.coverage.contains(span))
                            .unwrap_or(false)
                        })
                });
                if !coverage || levels.is_none() {
                    MeasurementState::Unmeasured {
                        reason: "retained gap needs checked vocal coverage and exact voice PCM"
                            .into(),
                    }
                } else {
                    let length = run.no_voice.1 - run.no_voice.0;
                    let proposed = if length >= (rate * LINE_GAP_NO_VOICE_SECONDS) as i64 {
                        shorten_proposal(
                            &run,
                            &pair_clips,
                            &protection,
                            levels
                                .as_ref()
                                .map(|levels| (window as i64, levels.as_slice())),
                            rate,
                        )
                        .filter(|candidate| {
                            let offset = candidate.source.0 - candidate.program.0;
                            candidate.source.1 - candidate.program.1 == offset
                                && clips_in_program(
                                    &pair_clips,
                                    candidate.program.0,
                                    candidate.program.1,
                                )
                                .iter()
                                .all(|&(p0, _, s0)| s0 - p0 == offset)
                        })
                        .map(|proposal| DeleteCandidate {
                            source: proposal.source,
                            program: proposal.program,
                        })
                    } else {
                        None
                    };
                    MeasurementState::Measured(DialogueGapMetric {
                        previous: pair.previous_id.as_str().into(),
                        next: pair.next_id.as_str().into(),
                        source_gap: gap,
                        kept_program: run.program,
                        longest_without_vocal: run.no_voice,
                        longest_also_without_se: run.silent,
                        proposed_delete: proposed,
                    })
                }
            };
            let mut findings = Vec::new();
            if let MeasurementState::Measured(metric) = &state {
                let span =
                    (metric.longest_without_vocal.1 - metric.longest_without_vocal.0) as f64 / rate;
                if span >= LINE_GAP_NO_VOICE_SECONDS {
                    findings.push(
                        finding(
                            &context,
                            &key,
                            Severity::Review,
                            format!("台詞の間で声の観測がない区間が {span:.3} 秒あります"),
                        )
                        .map_err(invalid)?,
                    );
                }
            }
            MeasurementResult::new(context, state, findings).map_err(invalid)
        })
        .collect()
}

fn voice_levels(
    voice: &IdentifiedPcm<'_>,
    ir: &TimelineIr,
    window: usize,
) -> io::Result<Option<Vec<Option<f64>>>> {
    let channels = voice.channels;
    if !voice.valid(ir) {
        return Ok(None);
    }
    let mut levels = Vec::new();
    let step = window * 128;
    for start in (0..voice.len()).step_by(step) {
        let samples = voice
            .read(start..(start + step).min(voice.len()))
            .map_err(invalid)?;
        levels.extend(samples.chunks_exact(window * channels).map(|block| {
            let energy = block
                .chunks_exact(channels)
                .map(|frame| {
                    (frame
                        .iter()
                        .map(|sample| f64::from(*sample as f32))
                        .sum::<f64>()
                        / channels as f64)
                        .powi(2)
                })
                .sum::<f64>()
                / window as f64;
            (energy > 0.0).then(|| 10.0 * energy.log10())
        }));
    }
    Ok(Some(levels))
}
