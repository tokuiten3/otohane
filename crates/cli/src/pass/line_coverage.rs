use crate::util::{invalid, InvalidResultExt};
use otohane_foundation::config::ProjectConfig;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use otohane_io::{analysis::MarkerRecoveryKind, script::LineKind, work::PreparedTrack};
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::{
    observation::{AsrPositionEvidence, AsrSegment, Observation},
    snapshot::AudioRole,
};
use serde::{Deserialize, Serialize};

use super::{
    dialogue::{BindingPlace, CoarseAlignment, LineBinding, RecordedDialogue},
    source_frames,
};

mod ctc;
mod reading;
mod recovery;

use ctc::check_unbound_readings;
pub(super) use reading::ctc_reading_kana_count;
use reading::{compare, concat, difference, reading, Heard, Token};
use recovery::{apply_marker_recoveries, cue_candidates};

pub(crate) const FILE: &str = "line-coverage.json";
pub(super) const SCHEMA: &str = "otohane.line-coverage.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Covered,
    Partial,
    Mismatch,
    Uncertain,
    Missing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reason {
    PerformanceUnmeasured,
    PerformedUnmeasured,
    ReadingUnavailable,
    NoUniqueAsrBinding,
    MatchingTake,
    PartialTake,
    MisreadTake,
    AmbiguousBinding,
    PositionUnverified,
    MarkerCtcRecovered,
    CtcReadingFound,
    CtcReadingTooLong,
    CtcReadingTooShort,
    CtcReadingLengthUnavailable,
    AsrWindowInconclusive,
    AsrUnboundCtcNoMatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum SpokenKind {
    Dialogue,
    Performance,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Fragment {
    pub(super) text: String,
    pub(super) start: usize,
    pub(super) end: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Difference {
    pub(super) expected: Fragment,
    pub(super) observed: Fragment,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Take {
    pub(super) asr_indices: Vec<usize>,
    pub(super) source_frames: Option<[i64; 2]>,
    pub(super) observed_text: String,
    pub(super) expected_kana: Option<String>,
    pub(super) observed_kana: Option<String>,
    pub(super) status: Status,
    pub(super) difference: Option<Difference>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) marker_recovery: Option<MarkerRecoveryCoverage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) asr_status: Option<Status>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct MarkerRecoveryCoverage {
    pub(super) kind: MarkerRecoveryKind,
    pub(super) emission_id: String,
    pub(super) alignment_id: String,
    pub(super) marker_frame: i64,
    pub(super) lexical_source_frames: [i64; 2],
    pub(super) missing_source_frames: [i64; 2],
    pub(super) original_asr_source_frames: Option<[i64; 2]>,
    pub(super) mean_probability_x10000: u32,
    pub(super) missing_mean_probability_x10000: u32,
    pub(super) supported_tokens: usize,
    pub(super) total_tokens: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct SegmentObservation {
    pub(super) asr_index: usize,
    pub(super) asr_id: String,
    pub(super) binding: String,
    pub(super) position: String,
    pub(super) reading: String,
    pub(super) ctc: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct CtcEvidence {
    pub(super) emission_id: String,
    pub(super) window_source_frames: [i64; 2],
    pub(super) matched_source_frames: Option<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) rejected_source_frames: Option<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) mean_probability: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) supported_tokens: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) total_tokens: Option<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct LineIdentity {
    pub(super) line_number: usize,
    pub(super) line_id: String,
    pub(super) kind: SpokenKind,
    pub(super) expected_text: String,
    pub(super) text_occurrence: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Row {
    #[serde(flatten)]
    pub(super) line: LineIdentity,
    pub(super) status: Status,
    pub(super) reason: Reason,
    pub(super) takes: Vec<Take>,
    pub(super) adopted_source_frames: Option<[i64; 2]>,
    pub(super) final_voice: String,
    pub(super) observations: Vec<SegmentObservation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) ctc: Option<CtcEvidence>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Document {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) cue_candidates: BTreeMap<String, Vec<i64>>,
    pub(super) schema: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) g2p_dictionary_sha256: Option<String>,
    pub(super) snapshot_sha256: String,
    pub(super) script_sha256: String,
    pub(super) source_sha256: String,
    pub(super) sample_rate: u64,
    pub(super) rows: Vec<Row>,
}

#[derive(Default)]
pub(crate) struct LineCoverageEvidence {
    pub matching_lines: BTreeSet<String>,
    pub cue_candidates: BTreeMap<String, Vec<i64>>,
}

impl LineCoverageEvidence {
    pub(crate) fn decode(bytes: &[u8]) -> io::Result<Self> {
        let document: Document = serde_json::from_slice(bytes).or_invalid()?;
        let matching_lines = document
            .rows
            .into_iter()
            .filter(|row| {
                row.line.kind == SpokenKind::Dialogue
                    && row.status == Status::Covered
                    && row.reason == Reason::MatchingTake
            })
            .map(|row| row.line.line_id)
            .collect();
        Ok(Self {
            matching_lines,
            cue_candidates: document.cue_candidates,
        })
    }
}

pub(super) fn line_text(kind: &LineKind) -> Option<(SpokenKind, &str)> {
    match kind {
        LineKind::Dialogue(text) => Some((SpokenKind::Dialogue, text.as_str())),
        LineKind::Performance(text) => Some((SpokenKind::Performance, text.as_str())),
        _ => None,
    }
}

impl Row {
    pub(super) fn new(
        number: usize,
        id: &str,
        kind: SpokenKind,
        text: &str,
        occurrence: usize,
    ) -> Self {
        let line = LineIdentity {
            line_number: number,
            line_id: id.into(),
            kind,
            expected_text: text.into(),
            text_occurrence: occurrence,
        };
        Self {
            line,
            status: Status::Uncertain,
            reason: Reason::PerformanceUnmeasured,
            takes: Vec::new(),
            adopted_source_frames: None,
            final_voice: "unmeasured".into(),
            observations: Vec::new(),
            ctc: None,
        }
    }
}

struct TakeReader<'a> {
    segments: &'a [AsrSegment],
    claims: BTreeMap<usize, BTreeSet<&'a str>>,
    local: Option<&'a RecordedDialogue>,
    project: &'a ProjectConfig,
}

impl TakeReader<'_> {
    fn evaluate(
        &self,
        indices: Vec<usize>,
        line_id: &str,
        expected: Option<&[Token]>,
        methods: &mut BTreeMap<usize, &'static str>,
    ) -> io::Result<(Take, Reason)> {
        let mut tokens = Vec::new();
        let mut observed_text = String::new();
        let mut unavailable = false;
        let mut verified = true;
        let mut contested = false;
        let mut range = [i64::MAX, i64::MIN];
        for &index in &indices {
            let segment = self
                .segments
                .get(index)
                .ok_or_else(|| invalid("coverage binding references an unknown ASR segment"))?;
            contested |= self
                .claims
                .get(&index)
                .is_some_and(|ids| ids.iter().any(|&id| id != line_id));
            verified &= segment.position == AsrPositionEvidence::ProviderVerified;
            range = [
                range[0].min(segment.range.start().value()),
                range[1].max(segment.range.end().value()),
            ];
            observed_text.push_str(&segment.text);
            let (heard, method) = reading(
                &segment.text,
                self.local.and_then(|local| local.segment_words.get(&index)),
                self.project,
            );
            methods.entry(index).or_insert(method);
            match heard {
                Heard::Tokens(found) => tokens.extend(found),
                Heard::Performed => (),
                Heard::Unavailable => unavailable = true,
            }
        }
        let mut observed_kana = (!tokens.is_empty()).then(|| concat(&tokens));
        let mut expected_kana = expected.map(concat);
        let mut difference_found = None;
        let (mut status, mut reason) = match (unavailable, observed_kana.is_some(), expected) {
            (false, false, _) => (Status::Uncertain, Reason::PerformedUnmeasured),
            (false, true, Some(expected)) => {
                let (status, e, o) = compare(expected, &tokens);
                difference_found = matches!(status, Status::Partial | Status::Mismatch)
                    .then(|| difference(&e, &o));
                expected_kana = Some(e);
                observed_kana = Some(o);
                (
                    status,
                    match status {
                        Status::Covered => Reason::MatchingTake,
                        Status::Mismatch => Reason::MisreadTake,
                        Status::Partial => Reason::PartialTake,
                        _ => Reason::ReadingUnavailable,
                    },
                )
            }
            _ => (Status::Uncertain, Reason::ReadingUnavailable),
        };
        if verified && !contested {
            contested = self.segments.iter().enumerate().any(|(i, segment)| {
                segment.position == AsrPositionEvidence::ProviderVerified
                    && indices.binary_search(&i).is_err()
                    && crate::util::overlaps(source_frames(segment.range), range)
            });
        }
        if contested {
            (status, reason) = (Status::Uncertain, Reason::AmbiguousBinding);
        } else if !verified {
            (status, reason) = (Status::Uncertain, Reason::PositionUnverified);
        }
        let take = Take {
            asr_indices: indices,
            source_frames: (verified && !contested).then_some(range),
            observed_text,
            expected_kana,
            observed_kana,
            status,
            difference: difference_found,
            marker_recovery: None,
            asr_status: None,
        };
        Ok((take, reason))
    }
}

fn take_groups(coarse: &CoarseAlignment, line_id: &str, bound: &[usize]) -> Vec<Vec<usize>> {
    let mut groups = coarse.occurrences.get(line_id).cloned().unwrap_or_default();
    let covered: BTreeSet<usize> = groups.iter().flatten().copied().collect();
    groups.extend(
        bound
            .iter()
            .filter(|index| !covered.contains(index))
            .map(|&index| vec![index]),
    );
    for group in &mut groups {
        group.sort_unstable();
        group.dedup();
    }
    groups.retain(|group| !group.is_empty());
    groups.sort_by(|a, b| a[0].cmp(&b[0]).then(a.len().cmp(&b.len())));
    groups.dedup();
    groups
}

pub(super) fn measure(
    track: &PreparedTrack,
    asr: &Observation,
    coarse: &CoarseAlignment,
    local: Option<&RecordedDialogue>,
    refined: &[DialogueRead],
) -> io::Result<Document> {
    let snapshot = &track.snapshot;
    let source = snapshot
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("収録カバレッジには原音が必要です"))?;
    let transcript = asr.asr();
    let segments: &[AsrSegment] = transcript.map(|t| t.segments.as_slice()).unwrap_or(&[]);
    let mut claims: BTreeMap<usize, BTreeSet<&str>> = BTreeMap::new();
    for (line, groups) in &coarse.occurrences {
        for group in groups {
            for &index in group {
                claims.entry(index).or_default().insert(line.as_str());
            }
        }
    }
    let mut bound_segments: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
    for (&index, LineBinding { line, .. }) in &coarse.bindings {
        claims.entry(index).or_default().insert(line.as_str());
        bound_segments.entry(line.as_str()).or_default().push(index);
    }
    let takes = TakeReader {
        segments,
        claims,
        local,
        project: &track.project,
    };
    let asr_id = asr.id().as_str().to_owned();
    let mut occurrence_counts: BTreeMap<(SpokenKind, &str), usize> = BTreeMap::new();
    let mut expected_by_line: BTreeMap<&str, Option<String>> = BTreeMap::new();
    let mut rows = Vec::new();
    for line in &track.script.lines {
        let Some((kind, text)) = line_text(&line.kind) else {
            continue;
        };
        let count = occurrence_counts.entry((kind, text)).or_default();
        *count += 1;
        let mut row = Row::new(line.line_number, &line.id, kind, text, *count);
        let expected = match kind {
            SpokenKind::Performance => Heard::Performed,
            SpokenKind::Dialogue => match track.script.readings.get(&line.id) {
                Some((kana, map)) if map.is_empty() => reading(kana, None, &track.project).0,
                _ => {
                    reading(
                        text,
                        local.and_then(|local| local.line_words.get(&line.id)),
                        &track.project,
                    )
                    .0
                }
            },
        };
        let expected = match expected {
            Heard::Performed => {
                rows.push(row);
                continue;
            }
            Heard::Tokens(tokens) => Some(tokens),
            Heard::Unavailable => None,
        };
        expected_by_line.insert(&line.id, expected.as_deref().map(concat));
        let priority = |status| match status {
            Status::Covered => 0,
            Status::Mismatch => 1,
            Status::Partial => 2,
            _ => 3,
        };
        let mut methods = BTreeMap::new();
        row.reason = Reason::NoUniqueAsrBinding;
        let bound = bound_segments
            .get(line.id.as_str())
            .map_or(&[][..], Vec::as_slice);
        for group in take_groups(coarse, &line.id, bound) {
            let (take, reason) =
                takes.evaluate(group, &line.id, expected.as_deref(), &mut methods)?;
            if row.takes.is_empty() || priority(take.status) < priority(row.status) {
                row.status = take.status;
                row.reason = reason;
            }
            row.takes.push(take);
        }
        row.observations = methods
            .into_iter()
            .map(|(index, method)| SegmentObservation {
                asr_index: index,
                asr_id: asr_id.clone(),
                binding: match coarse.bindings.get(&index).map(|binding| binding.place) {
                    Some(BindingPlace::Positioned) => "coarse",
                    Some(BindingPlace::Unverified | BindingPlace::Pickup) => "coarse_unverified",
                    None => "occurrence",
                }
                .into(),
                position: if segments[index].position == AsrPositionEvidence::ProviderVerified {
                    "provider_verified"
                } else {
                    "unverified"
                }
                .into(),
                reading: method.into(),
                ctc: "not_measured".into(),
            })
            .collect();
        rows.push(row);
    }
    apply_marker_recoveries(&mut rows, refined, &expected_by_line);
    if let (Some(transcript), Some(local)) = (transcript, local) {
        check_unbound_readings(track, transcript, local, &mut rows)?;
    }
    Ok(Document {
        cue_candidates: cue_candidates(track, &rows, local)?,
        schema: SCHEMA.into(),
        g2p_dictionary_sha256: local.map(|local| local.g2p_dictionary_sha256.to_hex()),
        snapshot_sha256: snapshot.identity().to_hex(),
        script_sha256: snapshot.script().to_hex(),
        source_sha256: source.sha256().to_hex(),
        sample_rate: u64::from(source.clock().rate().hz()),
        rows,
    })
}
