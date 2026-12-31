use crate::util::{ensure, invalid, InvalidResultExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

use otohane_io::work::PreparedTrack;
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::observation::{AsrPositionEvidence, AsrTranscript, Observation};
use serde::Serialize;

use super::{
    analysis::{finished_dialogue, FinishedDialogue},
    dialogue::{BindingPlace, RecordedDialogue},
    dialogue_gaps::{collect_readings, frame_list, ReadingBasis},
    source_frames as frames,
};

pub(crate) const SCHEMA: &str = "otohane.transcript.v1";
pub(crate) const FILE: &str = "transcript.json";
const METHOD: &str = "otohane.finished-dialogue.v1";
const SOURCE_ROLE: &str = "finished_audio";

#[derive(Clone, Debug, Serialize)]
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

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TranscriptSource {
    pub(crate) role: String,
    pub(crate) sha256: String,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u32,
    pub(crate) frames: i64,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TranscriptScript {
    pub(crate) sha256: String,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TranscriptProvenance {
    pub(crate) method: String,
    pub(crate) snapshot_sha256: String,
    pub(crate) asr_observation_id: String,
    pub(crate) alignment_mode: AlignmentMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) asr_method_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) asr_method_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) g2p_dictionary_sha256: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AlignmentMode {
    CoarseOnly,
    CoarseAndLocal,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BindingStatus {
    Matched,
    Unbound,
    Ambiguous,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct TranscriptRow {
    pub(crate) asr_index: usize,
    pub(crate) text: String,
    pub(crate) frames: [i64; 2],
    pub(crate) line_id: Option<String>,
    pub(crate) binding: BindingStatus,
    pub(crate) confidence: Option<f64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum PositionStatus {
    Positioned,
    Ambiguous,
    Unpositioned,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct ScriptLinePosition {
    pub(crate) line_id: String,
    pub(crate) line_number: usize,
    pub(crate) expected_text: String,
    pub(crate) position_status: PositionStatus,
    pub(crate) readings: Vec<PositionedReading>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PositionedReading {
    pub(crate) frames: [i64; 2],
    pub(crate) basis: ReadingBasis,
    pub(crate) asr_indices: Vec<usize>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UnplacedReason {
    PositionUnverified,
    Unaligned,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct UnplacedText {
    pub(crate) asr_index: Option<usize>,
    pub(crate) text: String,
    pub(crate) window_frames: [i64; 2],
    pub(crate) reason: UnplacedReason,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
    let FinishedDialogue {
        transcript,
        coarse,
        refined,
    } = finished_dialogue(track, audio, asr, local)?;
    let refined = verified_reads(transcript, refined);

    let mut claims: BTreeMap<usize, BTreeMap<&str, bool>> = BTreeMap::new();
    let mut claim = |index: usize, line, verified: bool| {
        *claims.entry(index).or_default().entry(line).or_default() |= verified;
    };
    for (&index, binding) in &coarse.bindings {
        claim(
            index,
            binding.line.as_str(),
            binding.place == BindingPlace::Positioned,
        );
    }
    for (line, groups) in &coarse.occurrences {
        for group in groups {
            for &index in group {
                claim(index, line.as_str(), false);
            }
        }
    }
    for read in &refined {
        if read.retained.is_some() {
            for &index in &read.segments {
                claim(index, read.dialogue_id.as_str(), true);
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
        let (line_id, binding) = match claims.get(&index) {
            Some(lines) if lines.len() > 1 => {
                ambiguous_lines.extend(lines.keys().copied());
                (None, BindingStatus::Ambiguous)
            }
            Some(lines) => match lines.first_key_value() {
                Some((&line, true)) => (Some(line.to_owned()), BindingStatus::Matched),
                _ => (None, BindingStatus::Unbound),
            },
            None => (None, BindingStatus::Unbound),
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
    for read in collect_readings(transcript, &coarse, &refined) {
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
        .dialogue()
        .map(|(line, expected_text)| ScriptLinePosition {
            line_id: line.id.clone(),
            line_number: line.line_number,
            expected_text: expected_text.to_owned(),
            position_status: if ambiguous_lines.contains(line.id.as_str()) {
                PositionStatus::Ambiguous
            } else if readings.contains_key(&line.id) {
                PositionStatus::Positioned
            } else {
                PositionStatus::Unpositioned
            },
            readings: readings.get(&line.id).cloned().unwrap_or_default(),
        })
        .collect::<Vec<_>>();

    let summary = summarize(&rows, &script_lines);
    let source = track.snapshot.source_binding();
    let document = TranscriptDocument {
        schema: SCHEMA.into(),
        source: TranscriptSource {
            role: SOURCE_ROLE.into(),
            sha256: source.sha256().to_hex(),
            sample_rate: source.clock().rate().hz(),
            channels: track.snapshot.bundle().edit().channels().count(),
            frames: source.frame_count(),
        },
        script: TranscriptScript {
            sha256: track.script.sha256.clone(),
        },
        provenance: TranscriptProvenance {
            method: METHOD.into(),
            snapshot_sha256: track.snapshot.identity().to_hex(),
            asr_observation_id: asr.id().as_str().to_owned(),
            alignment_mode: if local.is_some() {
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
    check_readings(&document)?;
    Ok(document)
}

pub(super) fn verified_reads(
    transcript: &AsrTranscript,
    reads: Vec<DialogueRead>,
) -> Vec<DialogueRead> {
    reads
        .into_iter()
        .filter(|read| {
            !read.segments.is_empty()
                && read.segments.iter().all(|&index| {
                    transcript.segments.get(index).is_some_and(|segment| {
                        segment.position == AsrPositionEvidence::ProviderVerified
                    })
                })
        })
        .collect()
}

fn check_readings(document: &TranscriptDocument) -> io::Result<()> {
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
        row_indices.insert(row.asr_index);
        ensure!(
            row.binding != BindingStatus::Matched
                || row
                    .line_id
                    .as_deref()
                    .is_some_and(|line| known.contains(line)),
            "matched transcript row has no known script line"
        );
    }
    let mut cited = BTreeSet::new();
    let mut last_line_number = 0;
    for line in &document.script_lines {
        ensure!(
            line.line_number > last_line_number,
            "script lines are not in original order"
        );
        last_line_number = line.line_number;
        for reading in &line.readings {
            let [start, end] = reading.frames;
            ensure!(
                0 <= start && start < end && end <= document.source.frames,
                "script line reading is outside the source audio"
            );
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

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        check_readings, AlignmentMode, BindingStatus, PositionStatus, TranscriptDocument,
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
    fn transcript_wire_format_includes_null_confidence() {
        let doc: serde_json::Value =
            serde_json::from_slice(&document().to_bytes().unwrap()).unwrap();
        assert_eq!(doc["schema"], SCHEMA);
        assert_eq!(
            doc["rows"][0].get("confidence"),
            Some(&serde_json::Value::Null)
        );
    }

    #[test]
    fn document_supports_non_48000_clocks() {
        let mut document = document();
        document.source.sample_rate = 44_100;
        document.source.frames = 441_000;
        document.coverage_frames = vec![[0, 441_000]];
        document.rows[0].frames = [44_100, 88_200];
        document.script_lines[0].readings[0].frames = [44_100, 88_200];
        check_readings(&document).unwrap();
    }

    #[test]
    fn check_readings_rejects_inconsistent_script_evidence() {
        let rejected = |change: fn(&mut TranscriptDocument)| {
            let mut doc = document();
            change(&mut doc);
            check_readings(&doc).unwrap_err().to_string()
        };
        assert_eq!(
            rejected(|doc| doc.script_lines.push(doc.script_lines[0].clone())),
            "duplicate script line id"
        );
        assert_eq!(
            rejected(|doc| doc.script_lines[0].line_number = 0),
            "script lines are not in original order"
        );
        assert_eq!(
            rejected(|doc| doc.script_lines[0].readings[0].frames = [0, 480_001]),
            "script line reading is outside the source audio"
        );
        assert_eq!(
            rejected(|doc| doc.script_lines[0].readings[0].asr_indices = vec![9]),
            "script line reading cites an ASR index that is not a timed row"
        );
        assert_eq!(
            rejected(|doc| doc.rows[0].line_id = Some("unknown".into())),
            "matched transcript row has no known script line"
        );
        assert_eq!(
            rejected(|doc| doc.script_lines[0].readings.clear()),
            "matched transcript row is not a reading of its script line"
        );
    }
}
