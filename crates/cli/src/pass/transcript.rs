use crate::commands::util::{ensure, InvalidResultExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

use otohane_io::{script::LineKind, work::PreparedTrack};
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::{
    bundle::Channels,
    observation::{
        AsrPositionEvidence, AsrTranscript, Observation, ObservationState, ObservationValue,
    },
};
use serde::{Deserialize, Serialize};

use super::{
    analysis::finished_dialogue_evidence,
    dialogue::RecordedDialogue,
    dialogue_gaps::{collect_readings, frame_list, ReadingBasis},
    invalid, source_frames as frames,
};

pub(crate) const SCHEMA: &str = "otohane.transcript.v1";
pub(crate) const FILE: &str = "transcript.json";
const METHOD: &str = "otohane.finished-dialogue.v1";
const SOURCE_ROLE: &str = "finished_audio";

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptDocument {
    pub(crate) schema: String,
    pub(crate) source: TranscriptSource,
    pub(crate) script: TranscriptScript,
    pub(crate) provenance: TranscriptProvenance,
    pub(crate) coverage_frames: Vec<[i64; 2]>,
    pub(crate) unplaced_ranges: Option<Vec<[i64; 2]>>,
    pub(crate) rows: Vec<TranscriptRow>,
    pub(crate) script_lines: Vec<ScriptLinePosition>,
    pub(crate) unplaced: Vec<UnplacedText>,
    pub(crate) summary: TranscriptSummary,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptSource {
    pub(crate) role: String,
    pub(crate) sha256: String,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u32,
    pub(crate) frames: i64,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptScript {
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptProvenance {
    pub(crate) method: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) asr_observation_id: String,
    pub(crate) alignment_mode: AlignmentMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) asr_method_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) asr_method_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) g2p_dictionary_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AlignmentMode {
    CoarseOnly,
    CoarseAndLocal,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BindingStatus {
    Matched,
    Unbound,
    Ambiguous,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptRow {
    pub(crate) asr_index: usize,
    pub(crate) text: String,
    pub(crate) frames: [i64; 2],
    pub(crate) line_id: Option<String>,
    pub(crate) binding: BindingStatus,
    pub(crate) confidence: Option<f64>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PositionStatus {
    Positioned,
    Ambiguous,
    Unpositioned,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ScriptLinePosition {
    pub(crate) line_id: String,
    pub(crate) line_number: usize,
    pub(crate) expected_text: String,
    pub(crate) position_status: PositionStatus,
    pub(crate) readings: Vec<PositionedReading>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PositionedReading {
    pub(crate) frames: [i64; 2],
    pub(crate) basis: ReadingBasis,
    pub(crate) asr_indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnplacedReason {
    PositionUnverified,
    Unaligned,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct UnplacedText {
    pub(crate) asr_index: Option<usize>,
    pub(crate) text: String,
    pub(crate) window_frames: [i64; 2],
    pub(crate) reason: UnplacedReason,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TranscriptSummary {
    pub(crate) timed_rows: usize,
    pub(crate) matched_rows: usize,
    pub(crate) unbound_rows: usize,
    pub(crate) ambiguous_rows: usize,
    pub(crate) positioned_script_lines: usize,
    pub(crate) unpositioned_script_lines: usize,
}

fn summarize(rows: &[TranscriptRow], lines: &[ScriptLinePosition]) -> TranscriptSummary {
    let count = |binding| rows.iter().filter(|row| row.binding == binding).count();
    let positioned = lines
        .iter()
        .filter(|line| line.position_status == PositionStatus::Positioned)
        .count();
    TranscriptSummary {
        timed_rows: rows.len(),
        matched_rows: count(BindingStatus::Matched),
        unbound_rows: count(BindingStatus::Unbound),
        ambiguous_rows: count(BindingStatus::Ambiguous),
        positioned_script_lines: positioned,
        unpositioned_script_lines: lines.len() - positioned,
    }
}

impl TranscriptDocument {
    pub(crate) fn to_bytes(&self) -> io::Result<Vec<u8>> {
        serde_json::to_vec_pretty(self).or_invalid()
    }
}

pub(crate) fn build(
    track: &PreparedTrack,
    audio: &Path,
    asr: &Observation,
    local: Option<&RecordedDialogue>,
) -> io::Result<TranscriptDocument> {
    if asr.snapshot_id() != track.snapshot.identity()
        || track.script.sha256 != track.snapshot.script().to_hex()
    {
        return Err(invalid(
            "finished transcript needs ASR and script from the same snapshot",
        ));
    }
    let evidence = finished_dialogue_evidence(track, audio, asr, local)?;
    let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
        return Err(invalid("finished transcript needs an ASR observation"));
    };
    // A retained read may span a retake fragment whose ASR position was not
    // verified.  Such a read would publish frames over speech that this file
    // keeps untimed, so it neither confirms a binding nor becomes a reading;
    // its verified segments fall back to their coarse positions.
    let refined = verified_reads(transcript, evidence.refined);

    let mut confirmed: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    let mut candidates: BTreeMap<usize, BTreeSet<String>> = BTreeMap::new();
    let mut claim = |index: usize, line: &str, verified: bool| {
        candidates.entry(index).or_default().insert(line.to_owned());
        if verified {
            confirmed.entry(index).or_default().insert(line.to_owned());
        }
    };
    for (&index, line) in &evidence.coarse.positions {
        claim(index, line, true);
    }
    for (&index, line) in &evidence.coarse.lines {
        claim(index, line, false);
    }
    for (line, groups) in &evidence.coarse.occurrences {
        for group in groups {
            for &index in group {
                claim(index, line, false);
            }
        }
    }
    for read in &refined {
        if read.retained.is_some() {
            for &index in &read.segments {
                claim(index, &read.dialogue_id, true);
            }
        }
    }

    let mut rows = Vec::new();
    let mut unplaced = Vec::new();
    let mut ambiguous_lines = BTreeSet::new();
    for (index, segment) in transcript.segments.iter().enumerate() {
        if segment.position != AsrPositionEvidence::ProviderVerified {
            unplaced.push(UnplacedText {
                asr_index: Some(index),
                text: segment.text.clone(),
                window_frames: frames(segment.range),
                reason: UnplacedReason::PositionUnverified,
            });
            continue;
        }
        let verified = confirmed.get(&index);
        let options = candidates.get(&index);
        let conflict = verified.is_some_and(|lines| lines.len() > 1)
            || options.is_some_and(|lines| lines.len() > 1);
        let (line_id, binding) = if conflict {
            if let Some(lines) = options {
                ambiguous_lines.extend(lines.iter().cloned());
            }
            (None, BindingStatus::Ambiguous)
        } else {
            match verified.and_then(|lines| lines.iter().next()) {
                Some(line) => (Some(line.clone()), BindingStatus::Matched),
                None => (None, BindingStatus::Unbound),
            }
        };
        rows.push(TranscriptRow {
            asr_index: index,
            text: segment.text.clone(),
            frames: frames(segment.range),
            line_id,
            binding,
            confidence: None,
        });
    }
    for item in &transcript.unaligned {
        unplaced.push(UnplacedText {
            asr_index: None,
            text: item.text.clone(),
            window_frames: frames(item.window),
            reason: UnplacedReason::Unaligned,
        });
    }
    rows.sort_by_key(|row| (row.frames, row.asr_index));
    unplaced.sort_by_key(|item| (item.window_frames[0], item.window_frames[1], item.asr_index));

    let mut readings = BTreeMap::<String, Vec<PositionedReading>>::new();
    for read in collect_readings(transcript, &evidence.coarse.positions, &refined) {
        readings
            .entry(read.dialogue_id)
            .or_default()
            .push(PositionedReading {
                frames: read.range,
                basis: read.basis,
                asr_indices: read.asr_indices,
            });
    }
    let script_lines = track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(expected_text) => Some(ScriptLinePosition {
                line_id: line.id.clone(),
                line_number: line.line_number,
                expected_text: expected_text.clone(),
                position_status: if ambiguous_lines.contains(&line.id) {
                    PositionStatus::Ambiguous
                } else if readings.contains_key(&line.id) {
                    PositionStatus::Positioned
                } else {
                    PositionStatus::Unpositioned
                },
                readings: readings.get(&line.id).cloned().unwrap_or_default(),
            }),
            _ => None,
        })
        .collect::<Vec<_>>();

    let summary = summarize(&rows, &script_lines);
    let source = track.snapshot.source_binding();
    let document = TranscriptDocument {
        schema: SCHEMA.into(),
        source: TranscriptSource {
            role: SOURCE_ROLE.into(),
            sha256: source.sha256().to_owned(),
            sample_rate: source.clock().rate().hz(),
            channels: match track.snapshot.bundle().edit().channels() {
                Channels::Mono => 1,
                Channels::Stereo => 2,
            },
            frames: source.frame_count(),
        },
        script: TranscriptScript {
            sha256: track.script.sha256.clone(),
        },
        provenance: TranscriptProvenance {
            method: METHOD.into(),
            snapshot_sha256: track.snapshot.identity().to_hex(),
            asr_observation_id: asr.id().as_str().to_owned(),
            alignment_mode: if evidence.local_available {
                AlignmentMode::CoarseAndLocal
            } else {
                AlignmentMode::CoarseOnly
            },
            asr_method_id: asr
                .method()
                .map(|method| method.implementation.id().as_str().to_owned()),
            asr_method_sha256: asr
                .method()
                .map(|method| method.implementation.hash().to_hex()),
            g2p_dictionary_sha256: local.map(|local| local.g2p_dictionary_sha256.to_hex()),
        },
        coverage_frames: frame_list(&transcript.coverage),
        unplaced_ranges: transcript.unplaced_ranges.as_ref().map(frame_list),
        rows,
        script_lines,
        unplaced,
        summary,
    };
    validate(&document)?;
    Ok(document)
}

fn verified_reads(transcript: &AsrTranscript, reads: Vec<DialogueRead>) -> Vec<DialogueRead> {
    let positions: Vec<_> = transcript
        .segments
        .iter()
        .map(|segment| segment.position)
        .collect();
    reads
        .into_iter()
        .filter(|read| segments_verified(&positions, &read.segments))
        .collect()
}

fn segments_verified(positions: &[AsrPositionEvidence], segments: &[usize]) -> bool {
    !segments.is_empty()
        && segments
            .iter()
            .all(|&index| positions.get(index) == Some(&AsrPositionEvidence::ProviderVerified))
}

pub(crate) fn validate(document: &TranscriptDocument) -> io::Result<()> {
    ensure!(
        document.schema == SCHEMA
            && document.source.role == SOURCE_ROLE
            && document.provenance.method == METHOD,
        "unsupported finished transcript"
    );
    ensure!(
        document.source.sample_rate > 0,
        "transcript sample rate is zero"
    );
    let provenance = &document.provenance;
    let hashes = [
        Some(&document.source.sha256),
        Some(&document.script.sha256),
        Some(&provenance.snapshot_sha256),
        provenance.asr_method_sha256.as_ref(),
        provenance.g2p_dictionary_sha256.as_ref(),
    ];
    ensure!(
        document.source.channels > 0
            && document.source.frames > 0
            && hashes.into_iter().flatten().all(|sha| is_sha256(sha)),
        "transcript source identity is invalid"
    );
    let extent = document.source.frames;
    validate_ranges(&document.coverage_frames, extent, "coverage")?;
    if let Some(ranges) = &document.unplaced_ranges {
        validate_ranges(ranges, extent, "unplaced range")?;
    }
    let known: BTreeSet<_> = document
        .script_lines
        .iter()
        .map(|line| line.line_id.as_str())
        .collect();
    ensure!(
        known.len() == document.script_lines.len(),
        "duplicate script line id"
    );
    let mut row_indices = BTreeSet::new();
    for row in &document.rows {
        ensure!(
            row_indices.insert(row.asr_index),
            "duplicate ASR index in transcript rows"
        );
        valid_range(row.frames, extent, "transcript row")?;
        ensure!(
            row.confidence
                .is_none_or(|value| (0.0..=1.0).contains(&value)),
            "transcript confidence is outside 0..=1"
        );
        match (row.binding, &row.line_id) {
            (BindingStatus::Matched, Some(line)) if known.contains(line.as_str()) => {}
            (BindingStatus::Matched, _) => {
                return Err(invalid("matched transcript row has no known script line"));
            }
            (BindingStatus::Unbound | BindingStatus::Ambiguous, Some(_)) => {
                return Err(invalid("unmatched transcript row names a script line"));
            }
            (BindingStatus::Unbound | BindingStatus::Ambiguous, None) => {}
        }
    }
    ensure!(
        document
            .rows
            .iter()
            .map(|row| (row.frames, row.asr_index))
            .is_sorted(),
        "transcript rows are not in speech order"
    );
    let mut cited = BTreeSet::new();
    let mut last_line_number = 0;
    for line in &document.script_lines {
        ensure!(
            line.line_number > last_line_number,
            "script lines are not in original order"
        );
        last_line_number = line.line_number;
        match (line.position_status, line.readings.is_empty()) {
            (PositionStatus::Positioned, true) => {
                return Err(invalid("positioned script line has no reading"));
            }
            (PositionStatus::Unpositioned, false) => {
                return Err(invalid("unpositioned script line has a reading"));
            }
            _ => {}
        }
        for reading in &line.readings {
            valid_range(reading.frames, extent, "script line reading")?;
            ensure!(
                !reading.asr_indices.is_empty()
                    && reading
                        .asr_indices
                        .iter()
                        .all(|index| row_indices.contains(index)),
                "script line reading cites an ASR index that is not a timed row"
            );
            cited.extend(
                reading
                    .asr_indices
                    .iter()
                    .map(|&index| (line.line_id.as_str(), index)),
            );
        }
    }
    if document.rows.iter().any(|row| {
        row.binding == BindingStatus::Matched
            && row
                .line_id
                .as_deref()
                .is_some_and(|line| !cited.contains(&(line, row.asr_index)))
    }) {
        return Err(invalid(
            "matched transcript row is not a reading of its script line",
        ));
    }
    let mut unplaced_indices = BTreeSet::new();
    for item in &document.unplaced {
        valid_range(item.window_frames, extent, "unplaced text window")?;
        match (item.reason, item.asr_index) {
            (UnplacedReason::PositionUnverified, Some(index)) => {
                ensure!(
                    !row_indices.contains(&index) && unplaced_indices.insert(index),
                    "unplaced text cites a timed or duplicate ASR row"
                );
            }
            (UnplacedReason::Unaligned, None) => {}
            _ => {
                return Err(invalid("unplaced text reason does not match its ASR index"));
            }
        }
    }
    if document.summary != summarize(&document.rows, &document.script_lines) {
        return Err(invalid("transcript summary does not match its rows"));
    }
    Ok(())
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_range([start, end]: [i64; 2], extent: i64, label: &str) -> io::Result<()> {
    ensure!(
        0 <= start && start < end && end <= extent,
        format!("{label} is outside the source audio")
    );
    Ok(())
}

fn validate_ranges(ranges: &[[i64; 2]], extent: i64, label: &str) -> io::Result<()> {
    let mut previous_end = 0;
    for range in ranges {
        valid_range(*range, extent, label)?;
        if range[0] < previous_end {
            return Err(invalid(format!("{label} frames overlap")));
        }
        previous_end = range[1];
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        validate, AlignmentMode, BindingStatus, PositionStatus, TranscriptDocument,
        TranscriptProvenance, TranscriptScript, TranscriptSource, UnplacedReason, SCHEMA,
    };

    fn document() -> TranscriptDocument {
        TranscriptDocument {
            schema: SCHEMA.into(),
            source: TranscriptSource {
                role: "finished_audio".into(),
                sha256: "a".repeat(64),
                sample_rate: 48_000,
                channels: 2,
                frames: 480_000,
            },
            script: TranscriptScript {
                sha256: "b".repeat(64),
            },
            provenance: TranscriptProvenance {
                method: "otohane.finished-dialogue.v1".into(),
                snapshot_sha256: "c".repeat(64),
                asr_observation_id: "cloud-asr".into(),
                alignment_mode: AlignmentMode::CoarseOnly,
                asr_method_id: None,
                asr_method_sha256: None,
                g2p_dictionary_sha256: None,
            },
            coverage_frames: vec![[0, 480_000]],
            unplaced_ranges: None,
            rows: vec![super::TranscriptRow {
                asr_index: 0,
                text: "おはよう".into(),
                frames: [48_000, 96_000],
                line_id: Some("line-a".into()),
                binding: BindingStatus::Matched,
                confidence: None,
            }],
            script_lines: vec![super::ScriptLinePosition {
                line_id: "line-a".into(),
                line_number: 1,
                expected_text: "おはよう。".into(),
                position_status: PositionStatus::Positioned,
                readings: vec![super::PositionedReading {
                    frames: [48_000, 96_000],
                    basis: super::ReadingBasis::CoarseAsr,
                    asr_indices: vec![0],
                }],
            }],
            unplaced: vec![super::UnplacedText {
                asr_index: None,
                text: "うーん".into(),
                window_frames: [96_000, 144_000],
                reason: UnplacedReason::Unaligned,
            }],
            summary: super::TranscriptSummary {
                timed_rows: 1,
                matched_rows: 1,
                unbound_rows: 0,
                ambiguous_rows: 0,
                positioned_script_lines: 1,
                unpositioned_script_lines: 0,
            },
        }
    }

    #[test]
    fn valid_document_round_trips_without_extra_fields() {
        let document = document();
        let bytes = document.to_bytes().unwrap();
        let decoded: TranscriptDocument = serde_json::from_slice(&bytes).unwrap();
        validate(&decoded).unwrap();
        assert_eq!(decoded.to_bytes().unwrap(), bytes);
        assert!(String::from_utf8(bytes)
            .unwrap()
            .contains("otohane.transcript.v1"));
    }

    #[test]
    fn document_supports_non_48000_clocks() {
        let mut document = document();
        document.source.sample_rate = 44_100;
        document.source.frames = 441_000;
        document.coverage_frames = vec![[0, 441_000]];
        document.rows[0].frames = [44_100, 88_200];
        document.script_lines[0].readings[0].frames = [44_100, 88_200];
        validate(&document).unwrap();
    }

    #[test]
    fn only_fully_verified_reads_become_timed_readings() {
        use otohane_plan::observation::AsrPositionEvidence::{ProviderVerified, Unverified};
        let positions = [ProviderVerified, Unverified, ProviderVerified];
        assert!(super::segments_verified(&positions, &[0, 2]));
        assert!(!super::segments_verified(&positions, &[0, 1]));
        assert!(!super::segments_verified(&positions, &[3]));
        assert!(!super::segments_verified(&positions, &[]));
    }

    #[test]
    fn validate_enforces_bindings_status_and_unplaced_contracts() {
        let rejected = |change: &dyn Fn(&mut TranscriptDocument)| {
            let mut document = document();
            change(&mut document);
            validate(&document).is_err()
        };
        assert!(rejected(&|document| {
            document.unplaced.push(super::UnplacedText {
                asr_index: Some(5),
                text: "あ".into(),
                window_frames: [200_000, 240_000],
                reason: UnplacedReason::PositionUnverified,
            });
            document.script_lines[0].readings[0].asr_indices = vec![0, 5];
        }));
        assert!(rejected(&|document| {
            document.rows[0].binding = BindingStatus::Unbound;
            document.summary.matched_rows = 0;
            document.summary.unbound_rows = 1;
        }));
        assert!(rejected(&|document| {
            document.rows[0].line_id = Some("line-z".into());
        }));
        assert!(rejected(&|document| {
            document.unplaced[0].reason = UnplacedReason::PositionUnverified;
        }));
        assert!(rejected(&|document| {
            document.unplaced[0].asr_index = Some(7);
        }));
        assert!(rejected(&|document| {
            document.summary.matched_rows = 0;
            document.summary.unbound_rows = 1;
        }));
        assert!(rejected(&|document| {
            document.source.sha256 = "A".repeat(64);
        }));
        assert!(rejected(&|document| {
            document.script_lines[0].readings.clear();
        }));
        assert!(rejected(&|document| {
            document.script_lines[0].position_status = PositionStatus::Unpositioned;
            document.summary.positioned_script_lines = 0;
            document.summary.unpositioned_script_lines = 1;
        }));
        assert!(rejected(&|document| {
            document.script_lines[0].position_status = PositionStatus::Ambiguous;
            document.script_lines[0].readings.clear();
            document.summary.positioned_script_lines = 0;
            document.summary.unpositioned_script_lines = 1;
        }));
        let mut ambiguous = document();
        ambiguous.script_lines[0].position_status = PositionStatus::Ambiguous;
        ambiguous.summary.positioned_script_lines = 0;
        ambiguous.summary.unpositioned_script_lines = 1;
        validate(&ambiguous).unwrap();
    }

    #[test]
    fn validate_rejects_out_of_bounds_and_inconsistent_rows() {
        let mut invalid_range = document();
        invalid_range.rows[0].frames = [0, 480_001];
        assert!(validate(&invalid_range).is_err());
        let mut unbound = document();
        unbound.rows[0].line_id = None;
        assert!(validate(&unbound).is_err());
        let mut wrong_summary = document();
        wrong_summary.summary.matched_rows = 0;
        assert!(validate(&wrong_summary).is_err());
        let mut unknown_index = document();
        unknown_index.script_lines[0].readings[0].asr_indices = vec![9];
        assert!(validate(&unknown_index).is_err());
    }
}
