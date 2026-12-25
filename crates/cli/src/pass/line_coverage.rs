use crate::commands::util::InvalidResultExt;
use otohane_foundation::config::ProjectConfig;
use std::collections::{BTreeMap, BTreeSet};
use std::io;

use otohane_io::{script::LineKind, work::PreparedTrack};
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::{
    observation::{
        AsrPositionEvidence, AsrSegment, Observation, ObservationState, ObservationValue,
    },
    snapshot::AudioRole,
};
use serde::{Deserialize, Serialize};

use super::{
    dialogue::{CoarseAlignment, RecordedDialogue},
    invalid, source_frames,
};

mod ctc;
mod reading;
mod recovery;

use ctc::check_unbound_readings;
pub(super) use reading::ctc_reading_kana_count;
use reading::{compare, concat, difference, reading, Heard, Token};
use recovery::{apply_marker_recoveries, cue_candidates};

pub(crate) const FILE: &str = "line-coverage.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Status {
    Covered,
    Partial,
    Mismatch,
    Uncertain,
    Missing,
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
    pub(super) kind: String,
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
    pub(super) kind: String,
    pub(super) expected_text: String,
    pub(super) text_occurrence: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Row {
    #[serde(flatten)]
    pub(super) line: LineIdentity,
    pub(super) status: Status,
    pub(super) reason: String,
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

impl Document {
    pub(super) fn empty(track: &PreparedTrack) -> io::Result<Self> {
        let snapshot = &track.snapshot;
        let source = snapshot
            .audio(AudioRole::Edit)
            .ok_or_else(|| invalid("収録カバレッジには原音が必要です"))?;
        Ok(Self {
            schema: "otohane.line-coverage.v1".into(),
            g2p_dictionary_sha256: None,
            snapshot_sha256: snapshot.identity().to_hex(),
            script_sha256: snapshot.script().to_hex(),
            source_sha256: source.sha256().to_hex(),
            sample_rate: u64::from(source.clock().rate().hz()),
            cue_candidates: BTreeMap::new(),
            rows: Vec::new(),
        })
    }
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
                row.line.kind == "dialogue"
                    && row.status == Status::Covered
                    && row.reason == "matching_take"
            })
            .map(|row| row.line.line_id)
            .collect();
        Ok(Self {
            matching_lines,
            cue_candidates: document.cue_candidates,
        })
    }
}

pub(super) fn line_text(kind: &LineKind) -> Option<(&'static str, &str)> {
    match kind {
        LineKind::Dialogue(text) => Some(("dialogue", text.as_str())),
        LineKind::Performance(text) => Some(("performance", text.as_str())),
        _ => None,
    }
}

impl Row {
    pub(super) fn new(number: usize, id: &str, kind: &str, text: &str, occurrence: usize) -> Self {
        let line = LineIdentity {
            line_number: number,
            line_id: id.into(),
            kind: kind.into(),
            expected_text: text.into(),
            text_occurrence: occurrence,
        };
        Self {
            line,
            status: Status::Uncertain,
            reason: "performance_unmeasured".into(),
            takes: Vec::new(),
            adopted_source_frames: None,
            final_voice: "unmeasured".into(),
            observations: Vec::new(),
            ctc: None,
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "pass the immutable project alongside the existing analysis inputs"
)]
fn evaluate_take(
    indices: Vec<usize>,
    segments: &[AsrSegment],
    expected: Option<&[Token]>,
    local: Option<&RecordedDialogue>,
    claims: &BTreeMap<usize, BTreeSet<&str>>,
    line_id: &str,
    methods: &mut BTreeMap<usize, &'static str>,
    project_config: &ProjectConfig,
) -> io::Result<(Take, &'static str)> {
    let mut tokens = Vec::new();
    let mut observed_text = String::new();
    let mut unavailable = false;
    let mut verified = true;
    let mut contested = false;
    let mut range = [i64::MAX, i64::MIN];
    for &index in &indices {
        let segment = segments
            .get(index)
            .ok_or_else(|| invalid("coverage binding references an unknown ASR segment"))?;
        contested |= claims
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
            local.and_then(|local| local.segment_words.get(&index)),
            project_config,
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
        (false, false, _) => (Status::Uncertain, "performed_unmeasured"),
        (false, true, Some(expected)) => {
            let (status, e, o) = compare(expected, &tokens);
            difference_found =
                matches!(status, Status::Partial | Status::Mismatch).then(|| difference(&e, &o));
            expected_kana = Some(e);
            observed_kana = Some(o);
            (
                status,
                match status {
                    Status::Covered => "matching_take",
                    Status::Mismatch => "misread_take",
                    Status::Partial => "partial_take",
                    _ => "reading_unavailable",
                },
            )
        }
        _ => (Status::Uncertain, "reading_unavailable"),
    };
    if verified && !contested {
        contested = segments.iter().enumerate().any(|(i, segment)| {
            segment.position == AsrPositionEvidence::ProviderVerified
                && indices.binary_search(&i).is_err()
                && crate::commands::util::overlaps(source_frames(segment.range), range)
        });
    }
    if contested {
        (status, reason) = (Status::Uncertain, "ambiguous_binding");
    } else if !verified {
        (status, reason) = (Status::Uncertain, "position_unverified");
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

pub(super) fn measure(
    track: &PreparedTrack,
    asr: &Observation,
    coarse: &CoarseAlignment,
    local: Option<&RecordedDialogue>,
    refined: &[DialogueRead],
) -> io::Result<Document> {
    let mut document = Document::empty(track)?;
    let snapshot = &track.snapshot;
    let transcript = match asr.state() {
        ObservationState::Observed(ObservationValue::Asr(transcript)) => Some(transcript),
        _ => None,
    };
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
    for (&index, line) in &coarse.lines {
        claims.entry(index).or_default().insert(line.as_str());
        bound_segments.entry(line.as_str()).or_default().push(index);
    }
    let asr_id = asr.id().as_str().to_owned();
    let mut occurrence_counts: BTreeMap<(&'static str, &str), usize> = BTreeMap::new();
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
            "performance" => Heard::Performed,
            _ => match track.script.readings.get(&line.id) {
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
        let mut groups: Vec<Vec<usize>> = coarse
            .occurrences
            .get(&line.id)
            .cloned()
            .unwrap_or_default();
        let covered: BTreeSet<usize> = groups.iter().flatten().copied().collect();
        for &index in bound_segments.get(line.id.as_str()).into_iter().flatten() {
            if !covered.contains(&index) {
                groups.push(vec![index]);
            }
        }
        for group in &mut groups {
            group.sort_unstable();
            group.dedup();
        }
        groups.retain(|group| !group.is_empty());
        groups.sort_by(|a, b| a[0].cmp(&b[0]).then(a.len().cmp(&b.len())));
        groups.dedup();
        let priority = |status| match status {
            Status::Covered => 0,
            Status::Mismatch => 1,
            Status::Partial => 2,
            _ => 3,
        };
        let mut methods = BTreeMap::new();
        row.reason = "no_unique_asr_binding".into();
        for group in groups {
            let (take, reason) = evaluate_take(
                group,
                segments,
                expected.as_deref(),
                local,
                &claims,
                &line.id,
                &mut methods,
                &track.project,
            )?;
            if row.takes.is_empty() || priority(take.status) < priority(row.status) {
                row.status = take.status;
                row.reason = reason.into();
            }
            row.takes.push(take);
        }
        row.observations = methods
            .into_iter()
            .map(|(index, method)| SegmentObservation {
                asr_index: index,
                asr_id: asr_id.clone(),
                binding: if coarse.positions.contains_key(&index) {
                    "coarse"
                } else if coarse.lines.contains_key(&index) {
                    "coarse_unverified"
                } else {
                    "occurrence"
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
        check_unbound_readings(snapshot, transcript, local, &mut rows, &track.project)?;
    }
    document.cue_candidates = cue_candidates(track, &rows, local)?;
    document.g2p_dictionary_sha256 = local.map(|local| local.g2p_dictionary_sha256.to_hex());
    document.rows = rows;
    Ok(document)
}
