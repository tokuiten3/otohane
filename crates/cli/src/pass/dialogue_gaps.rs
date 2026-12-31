use super::source_frames as frames;
use crate::util::{invalid, InvalidResultExt};
use std::{collections::BTreeSet, io};

use otohane_io::work::PreparedTrack;
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::{
    decisions::Id,
    interval::{DisjointSpans, SourceRange},
    observation::AsrTranscript,
    snapshot::InputSnapshot,
    time::{Clock, Source},
    timeline::TimelineIr,
};
use otohane_render::dialogue_qc::{DialogueEvidence, DialoguePair};
use serde::{Deserialize, Serialize};

use super::dialogue::{looks_nonverbal, CoarseAlignment};

pub(crate) const FILE: &str = "dialogue-gap-inputs.json";
const SCHEMA: &str = "otohane.dialogue-gap-inputs.v1";

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Reading {
    pub dialogue_id: String,
    pub range: [i64; 2],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReadingBasis {
    CoarseAsr,
    RetainedRead,
}

pub(super) struct ReadingEvidence {
    pub(super) dialogue_id: String,
    pub(super) range: [i64; 2],
    pub(super) basis: ReadingBasis,
    pub(super) asr_indices: Vec<usize>,
}

pub(super) fn collect_readings(
    asr: &AsrTranscript,
    coarse: &CoarseAlignment,
    refined: &[DialogueRead],
) -> Vec<ReadingEvidence> {
    let refined_segments = refined
        .iter()
        .filter(|read| read.retained.is_some() || read.marker_recovery.is_some())
        .flat_map(|read| read.segments.iter().copied())
        .collect::<BTreeSet<_>>();
    let mut readings = Vec::new();
    for (index, segment) in asr.segments.iter().enumerate() {
        if let Some(line) = coarse.position(index) {
            if !refined_segments.contains(&index) {
                readings.push(ReadingEvidence {
                    dialogue_id: line.to_owned(),
                    range: frames(segment.range),
                    basis: ReadingBasis::CoarseAsr,
                    asr_indices: vec![index],
                });
            }
        }
    }
    readings.extend(refined.iter().filter_map(|read| {
        let range = read.retained.or_else(|| {
            read.marker_recovery
                .as_ref()
                .map(|recovery| recovery.recovered_lexical)
        })?;
        Some(ReadingEvidence {
            dialogue_id: read.dialogue_id.clone(),
            range: frames(range),
            basis: ReadingBasis::RetainedRead,
            asr_indices: read.segments.clone(),
        })
    }));
    readings
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Receipt {
    schema: String,
    pub snapshot_sha256: String,
    pub readings: Vec<Reading>,
    coverage: Vec<[i64; 2]>,
    pub vocal: Vec<[i64; 2]>,
    pub nonlexical: Vec<[i64; 2]>,
}

pub(super) struct Checked {
    snapshot_sha256: otohane_plan::snapshot::ContentHash,
    readings: Vec<(Id, SourceRange)>,
    reading_spans: DisjointSpans<Source>,
    coverage: DisjointSpans<Source>,
    vocal: DisjointSpans<Source>,
    nonlexical: DisjointSpans<Source>,
}

impl Receipt {
    pub(super) fn from_asr(
        track: &PreparedTrack,
        asr: &AsrTranscript,
        coarse: &CoarseAlignment,
        refined: &[DialogueRead],
    ) -> io::Result<Self> {
        let snapshot = &track.snapshot;
        let clock = snapshot.source_binding().clock();
        let rate = i64::from(clock.rate().hz());
        let reading_evidence = collect_readings(asr, coarse, refined);
        let readings = reading_evidence
            .into_iter()
            .map(|evidence| Reading {
                dialogue_id: evidence.dialogue_id,
                range: evidence.range,
            })
            .collect::<Vec<_>>();
        let mut vocal = Vec::new();
        let mut nonlexical = Vec::new();
        for (index, segment) in asr.segments.iter().enumerate() {
            let unbound = coarse.position(index).is_none();
            if unbound && looks_nonverbal(&segment.text, segment.range.len(), rate, &track.project)
            {
                nonlexical.push(segment.range);
            } else {
                vocal.push(segment.range);
            }
        }
        for read in refined {
            if read.marker_recovery.is_some() {
                if let Some(lexical) = read.lexical {
                    vocal.push(lexical);
                }
            }
        }
        Ok(Self {
            schema: SCHEMA.into(),
            snapshot_sha256: snapshot.identity().to_hex(),
            readings,
            coverage: frame_list(&asr.coverage),
            vocal: frame_list(&merge_source_spans(clock, vocal)?),
            nonlexical: frame_list(&merge_source_spans(clock, nonlexical)?),
        })
    }

    pub(super) fn bind(self, snapshot: &InputSnapshot) -> io::Result<Checked> {
        if self.schema != SCHEMA || self.snapshot_sha256 != snapshot.identity().to_hex() {
            return Err(invalid(
                "dialogue gap evidence belongs to a different analysis snapshot",
            ));
        }
        let extent = snapshot.bundle().extent();
        let clock = extent.clock();
        let parse =
            |row| super::bound_range(extent, row, "dialogue gap observation exceeds the source");
        let spans =
            |rows| super::bound_spans(extent, rows, "dialogue gap observation exceeds the source");
        let readings = self
            .readings
            .into_iter()
            .map(|reading| {
                Ok((
                    Id::parse(reading.dialogue_id).map_err(invalid)?,
                    parse(reading.range)?,
                ))
            })
            .collect::<io::Result<Vec<_>>>()?;
        Ok(Checked {
            snapshot_sha256: snapshot.identity(),
            reading_spans: merge_source_spans(
                clock,
                readings.iter().map(|(_, range)| *range).collect(),
            )?,
            readings,
            coverage: spans(self.coverage)?,
            vocal: spans(self.vocal)?,
            nonlexical: spans(self.nonlexical)?,
        })
    }
}

impl Checked {
    pub(super) fn reading_ranges(&self) -> impl Iterator<Item = SourceRange> + '_ {
        self.readings.iter().map(|(_, range)| *range)
    }

    pub(super) fn vocal_ranges(&self) -> &[SourceRange] {
        self.vocal.spans()
    }

    pub(super) fn evidence(&self, ir: &TimelineIr) -> io::Result<DialogueEvidence<'_>> {
        Ok(DialogueEvidence {
            snapshot_sha256: self.snapshot_sha256,
            pairs: self.pairs(ir)?,
            readings: &self.reading_spans,
            coverage: &self.coverage,
            vocal: &self.vocal,
            nonlexical: &self.nonlexical,
        })
    }

    fn pairs(&self, ir: &TimelineIr) -> io::Result<Vec<DialoguePair>> {
        let clock = self.coverage.clock();
        let retained = merge_source_spans(
            clock,
            ir.items()
                .iter()
                .filter_map(|item| item.voice().map(|clip| clip.source()))
                .collect(),
        )?;
        let retained = retained.spans();
        let mut bounds = Vec::new();
        for (line, range) in &self.readings {
            let first_clip =
                retained.partition_point(|span| span.end().value() <= range.start().value());
            let mut kept = None;
            let mut kept_frames = 0_i64;
            for source in retained[first_clip..]
                .iter()
                .take_while(|source| source.start().value() < range.end().value())
            {
                if let Some(clip) = range.intersection(*source).or_invalid()? {
                    let start = kept.map_or(clip.start(), SourceRange::start);
                    kept = Some(SourceRange::new(start, clip.end()).or_invalid()?);
                    kept_frames += clip.len();
                }
            }
            if i128::from(kept_frames) * 2 >= i128::from(range.len()) {
                let retained_range = kept.expect("a retained reading is nonempty");
                let id = Id::parse(format!(
                    "{}:{}..{}",
                    line.as_str(),
                    range.start().value(),
                    range.end().value()
                ))
                .map_err(invalid)?;
                bounds.push((retained_range, id));
            }
        }
        bounds.sort_by(|(a, aid), (b, bid)| {
            (a.start().value(), a.end().value(), aid).cmp(&(
                b.start().value(),
                b.end().value(),
                bid,
            ))
        });
        let mut pairs = Vec::new();
        let mut previous: Option<(SourceRange, Id)> = None;
        for (next, next_id) in bounds {
            if let Some((left, left_id)) = &previous {
                if left.end().value() < next.start().value() {
                    pairs.push(DialoguePair {
                        previous_id: left_id.clone(),
                        previous: *left,
                        next_id: next_id.clone(),
                        next,
                    });
                }
                if left.end().value() >= next.end().value() {
                    continue;
                }
            }
            previous = Some((next, next_id));
        }
        Ok(pairs)
    }
}

pub(super) fn frame_list(spans: &DisjointSpans<Source>) -> Vec<[i64; 2]> {
    spans.spans().iter().copied().map(frames).collect()
}

pub(super) fn merge_source_spans(
    clock: Clock<Source>,
    spans: Vec<SourceRange>,
) -> io::Result<DisjointSpans<Source>> {
    DisjointSpans::covering(clock, spans).or_invalid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::dialogue::{BindingPlace, LineBinding};
    use otohane_io::analysis::MarkerRecoveryKind;
    use otohane_perception::observation::dialogue::MarkerRecoveryEvidence;
    use otohane_plan::{
        observation::{AsrPositionEvidence, AsrSegment},
        time::SampleRate,
    };

    #[test]
    fn a_recovered_read_replaces_its_asr_tail_as_the_reading() {
        let clock = Clock::<Source>::new(1, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let segment = |start, end| AsrSegment {
            text: "x".into(),
            range: range(start, end),

            position: AsrPositionEvidence::ProviderVerified,
        };
        let asr = AsrTranscript {
            coverage: DisjointSpans::new(clock, vec![range(0, 600_000)]).unwrap(),
            segments: vec![segment(84_000, 228_000), segment(408_000, 508_800)],
            unaligned: Vec::new(),
            unplaced_ranges: None,
        };
        let coarse = CoarseAlignment {
            bindings: [0, 1]
                .map(|index| {
                    let binding = LineBinding {
                        line: "L2".into(),
                        place: BindingPlace::Positioned,
                    };
                    (index, binding)
                })
                .into(),
            ..Default::default()
        };
        let lexical = range(336_000, 504_000);
        let evidence = MarkerRecoveryEvidence {
            kind: MarkerRecoveryKind::Prefix,
            marker_frame: 432_000,
            marker_channel: 0,
            search_window: range(278_400, 508_800),
            recovered_lexical: lexical,
            missing_lexical: range(336_000, 408_000),
            original_coarse: Some(range(408_000, 508_800)),
            original_asr_indices: vec![1],
            emission_id: "ctc-emissions".into(),
            alignment_id: "marker-ctc-L2-432000-278400".into(),
            total_tokens: 12,
            supported_tokens: 12,
            mean_probability_x10000: 9_900,
            missing_total_tokens: 6,
            missing_supported_tokens: 6,
            missing_mean_probability_x10000: 9_900,
        };
        let mut read = DialogueRead::ctc_recovered(
            "L2".into(),
            vec![1],
            range(336_000, 508_800),
            lexical,
            range(331_200, 513_600),
            Some(0),
            evidence,
        );
        let mut mixed = asr.clone();
        mixed.segments[0].position = AsrPositionEvidence::Unverified;
        for (segments, count) in [(vec![1], 1), (vec![0, 1], 0), (vec![2], 0), (vec![], 0)] {
            let mut candidate = read.clone();
            candidate.segments = segments;
            assert_eq!(
                crate::pass::transcript::verified_reads(&mixed, vec![candidate]).len(),
                count
            );
        }
        let ranges = |refined: &[DialogueRead]| -> Vec<_> {
            collect_readings(&asr, &coarse, refined)
                .into_iter()
                .map(|reading| (reading.range, reading.basis))
                .collect()
        };
        assert_eq!(
            ranges(std::slice::from_ref(&read)),
            [
                ([84_000, 228_000], ReadingBasis::CoarseAsr),
                ([331_200, 513_600], ReadingBasis::RetainedRead),
            ]
        );
        read.retained = None;
        assert_eq!(
            ranges(&[read]),
            [
                ([84_000, 228_000], ReadingBasis::CoarseAsr),
                ([336_000, 504_000], ReadingBasis::RetainedRead),
            ]
        );
    }
}
