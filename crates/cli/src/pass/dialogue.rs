use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    ops::Range,
    path::{Path, PathBuf},
};

use otohane_io::{observations::observe_edit_envelope, work::PreparedTrack};
use otohane_perception::dialogue::kana::fold_text;
pub(super) use otohane_perception::dialogue::looks_nonverbal;
use otohane_perception::observation::{
    dialogue::{
        analyze_dialogue, DialogueAnalysis, DialogueInput, DialogueMarkers, DialogueOccurrence,
        DialogueRead, MarkerRelation, RestartTarget, RestartWord,
    },
    gaps::analyze_with_gaps,
};
use otohane_plan::{
    gap_discovery::{GapDiscovery, IndependentGapEvidence},
    interval::DisjointSpans,
    observation::{AsrPositionEvidence, AsrTranscript, Observation},
    snapshot::ContentHash,
    time::Source,
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

mod coarse;
mod pickups;
pub(super) use coarse::aligned_positions;
pub(super) use pickups::{discover_tail_pickups, TailPickupDiscovery};

pub(crate) fn tail_pickup_path(project: &Path, analysis_id: ContentHash) -> PathBuf {
    project
        .join("tail-pickups")
        .join(format!("{}.json", analysis_id.to_hex()))
}

pub(crate) const FILE: &str = "dialogue-analysis.json";

pub struct RecordedDialogue {
    pub(crate) emissions: Observation,
    pub(crate) recording_sha256: ContentHash,
    pub(crate) g2p_dictionary_sha256: ContentHash,
    pub(crate) line_romanizations: BTreeMap<String, String>,
    pub(crate) line_phones: BTreeMap<String, Vec<String>>,
    pub(crate) segment_words: BTreeMap<usize, Vec<RecordedWord>>,
    pub(crate) line_words: BTreeMap<String, Vec<RecordedWord>>,
}

impl RecordedDialogue {
    pub(super) fn line_labels(&self, line: &str) -> Option<Vec<&str>> {
        match self.line_phones.get(line) {
            Some(phones) if !phones.is_empty() => Some(phones.iter().map(String::as_str).collect()),
            _ => self.line_romanizations.get(line).map(|text| labels(text)),
        }
    }

    pub(super) fn segment_romanization(&self, segment: usize) -> Option<String> {
        let words = self.segment_words.get(&segment)?;
        Some(
            words
                .iter()
                .map(|word| word.romanization.as_str())
                .collect(),
        )
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RecordedWord {
    pub start: usize,
    pub end: usize,
    pub pronunciation: String,
    pub romanization: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phones: Vec<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum BindingPlace {
    Positioned,
    Unverified,
    Pickup,
}

pub(super) struct LineBinding {
    pub line: String,
    pub place: BindingPlace,
}

#[derive(Default)]
pub(super) struct CoarseAlignment {
    pub bindings: BTreeMap<usize, LineBinding>,
    pub occurrences: BTreeMap<String, Vec<Vec<usize>>>,
}

impl CoarseAlignment {
    pub(super) fn position(&self, segment: usize) -> Option<&str> {
        self.bindings
            .get(&segment)
            .filter(|binding| binding.place == BindingPlace::Positioned)
            .map(|binding| binding.line.as_str())
    }

    pub(super) fn lines(&self) -> BTreeMap<usize, String> {
        self.bindings
            .iter()
            .map(|(&segment, binding)| (segment, binding.line.clone()))
            .collect()
    }
}

pub(super) struct RefinedDialogue {
    pub result: DialogueAnalysis,
    pub gaps: GapDiscovery,
    pub file: Vec<u8>,
}

pub(super) struct ObservationInputs<'a> {
    pub track: &'a PreparedTrack,
    pub asr: &'a Observation,
    pub envelope: &'a Observation,
    pub marker: Option<&'a Observation>,
    pub audible: &'a DisjointSpans<Source>,
    pub protected: &'a DisjointSpans<Source>,
    pub coarse: &'a CoarseAlignment,
    pub recorded: &'a RecordedDialogue,
}

fn with_local_input<T>(
    inputs: &ObservationInputs<'_>,
    analyze: impl FnOnce(DialogueInput<'_>) -> io::Result<T>,
) -> io::Result<T> {
    let ObservationInputs {
        track,
        asr,
        envelope,
        marker,
        audible,
        protected,
        coarse,
        recorded,
    } = *inputs;
    let script: Vec<_> = track
        .script
        .dialogue()
        .map(|(line, text)| (line.id.as_str(), text))
        .collect();
    let ids: BTreeSet<_> = script.iter().map(|&(id, _)| id).collect();
    let line_labels: BTreeMap<_, _> = recorded
        .line_romanizations
        .iter()
        .map(|(line, text)| {
            if !ids.contains(line.as_str()) || text.is_empty() || text.contains(char::is_whitespace)
            {
                return Err(invalid("記録済み G2P の台詞IDまたは読みが不正です"));
            }
            check_phones(recorded.line_phones.get(line).map_or(&[], Vec::as_slice))?;
            Ok((
                line.as_str(),
                recorded.line_labels(line).unwrap_or_default(),
            ))
        })
        .collect::<io::Result<_>>()?;

    let occurrences: Vec<_> = coarse
        .occurrences
        .iter()
        .flat_map(|(line, groups)| {
            let labels = line_labels
                .get(line.as_str())
                .map_or(&[][..], Vec::as_slice);
            groups.iter().map(move |segments| DialogueOccurrence {
                dialogue_id: line,
                segments,
                labels,
            })
        })
        .collect();
    let script_readings: Vec<_> = script
        .iter()
        .map(|&(id, _)| (id, line_labels.get(id).map_or(&[][..], Vec::as_slice)))
        .collect();
    let script_kana_counts: Vec<_> = script
        .iter()
        .map(|&(id, text)| {
            super::line_coverage::ctc_reading_kana_count(
                text,
                recorded.line_words.get(id).map(Vec::as_slice),
                &track.project,
            )
        })
        .collect();
    let pickup_segments: Vec<_> = coarse
        .bindings
        .iter()
        .filter(|(_, binding)| binding.place == BindingPlace::Pickup)
        .map(|(&segment, _)| segment)
        .collect();
    analyze(DialogueInput {
        snapshot: &track.snapshot,
        asr,
        emissions: Some(&recorded.emissions),
        envelope,
        marker,
        audible,
        protected,
        occurrences: &occurrences,
        restart_targets: &[],
        script: &script.iter().map(|&(_, text)| text).collect::<Vec<_>>(),
        script_readings: &script_readings,
        script_kana_counts: &script_kana_counts,
        pickup_segments: &pickup_segments,
    })
}

fn analyze_edits(
    input: DialogueInput<'_>,
    inputs: &ObservationInputs<'_>,
    additional: &[IndependentGapEvidence],
) -> io::Result<(DialogueAnalysis, GapDiscovery)> {
    let ObservationInputs {
        coarse, recorded, ..
    } = *inputs;
    let project = &inputs.track.project;
    let Some(transcript) = input.asr.asr() else {
        return Err(invalid("局所整列には記録済み ASR が必要です"));
    };
    let words: BTreeMap<_, _> = recorded
        .segment_words
        .iter()
        .map(|(&index, words)| {
            let segment = transcript
                .segments
                .get(index)
                .filter(|segment| segment.position == AsrPositionEvidence::ProviderVerified)
                .ok_or_else(|| invalid("記録済み G2P の ASR 区間が不正です"))?;
            let len = segment.text.chars().count();
            let mut end = 0;
            let words = words
                .iter()
                .map(|word| {
                    let span = Range {
                        start: word.start,
                        end: word.end,
                    };
                    if span.start < end
                        || span.is_empty()
                        || span.end > len
                        || word.pronunciation.is_empty()
                        || word.romanization.is_empty()
                        || word.romanization.contains(char::is_whitespace)
                    {
                        return Err(invalid("記録済み G2P の語の範囲または読みが不正です"));
                    }
                    end = span.end;
                    Ok((span, word.pronunciation.as_str(), exact_word_labels(word)?))
                })
                .collect::<io::Result<Vec<_>>>()?;
            Ok((index, words))
        })
        .collect::<io::Result<_>>()?;
    let restart_words: Vec<_> = words
        .iter()
        .map(|(&index, words)| {
            let words = words
                .iter()
                .map(|(text, pronunciation, labels)| RestartWord {
                    text: text.clone(),
                    pronunciation,
                    labels,
                })
                .collect::<Vec<_>>();
            (index, words)
        })
        .collect();
    let restart_targets: Vec<_> = restart_words
        .iter()
        .map(|(segment, words)| RestartTarget {
            segment: *segment,
            words,
        })
        .collect();
    let scripted = scripted_gap_segments(
        transcript,
        coarse,
        recorded,
        input.script_readings,
        input.script,
    );
    analyze_with_gaps(
        DialogueInput {
            restart_targets: &restart_targets,
            ..input
        },
        additional,
        &scripted,
        project,
    )
    .or_invalid()
}

fn scripted_gap_segments(
    transcript: &AsrTranscript,
    coarse: &CoarseAlignment,
    recorded: &RecordedDialogue,
    script_readings: &[(&str, &[&str])],
    script: &[&str],
) -> BTreeSet<usize> {
    let reading = |index| {
        recorded
            .segment_romanization(index)
            .filter(|reading| !reading.is_empty())
    };
    let mut scripted = BTreeSet::new();
    for (index, segment) in transcript.segments.iter().enumerate() {
        if segment.position == AsrPositionEvidence::Unverified {
            if let Some(LineBinding { line, .. }) = coarse.bindings.get(&index) {
                let restarts = transcript.segments.get(index + 1).is_some_and(|next| {
                    let text = fold_text(&segment.text);
                    let prefix: String = text
                        .chars()
                        .take(text.chars().count().saturating_sub(1))
                        .collect();
                    prefix.chars().count() >= 2
                        && segment.range.end().value() <= next.range.start().value()
                        && coarse.position(index + 1) == Some(line)
                        && fold_text(&next.text).contains(&prefix)
                        && script_readings
                            .iter()
                            .zip(script)
                            .any(|((id, _), text)| *id == line && fold_text(text).contains(&prefix))
                });
                if !restarts {
                    scripted.insert(index);
                }
            }
            continue;
        }
        if coarse.bindings.contains_key(&index) {
            continue;
        }
        let Some(previous) = index.checked_sub(1) else {
            continue;
        };
        let (Some(line), Some(next)) = (coarse.position(previous), coarse.position(index + 1))
        else {
            continue;
        };
        if line == next {
            continue;
        }
        let (Some(mut prefix), Some(suffix), Some(expected)) = (
            reading(previous),
            reading(index),
            recorded.line_romanizations.get(line),
        ) else {
            continue;
        };
        prefix.push_str(&suffix);
        if expected.ends_with(&prefix) {
            scripted.insert(index);
        }
    }
    scripted
}

pub(super) fn excerpt_reads(
    track: &PreparedTrack,
    asr: &Observation,
    edit: &std::path::Path,
    coarse: &CoarseAlignment,
    local: &RecordedDialogue,
) -> io::Result<Vec<DialogueRead>> {
    let (envelope, audible) = observe_edit_envelope(&track.snapshot, edit)?;
    let protected = DisjointSpans::empty(audible.clock());
    let inputs = ObservationInputs {
        track,
        asr,
        envelope: &envelope,
        marker: None,
        audible: &audible,
        protected: &protected,
        coarse,
        recorded: local,
    };
    with_local_input(&inputs, |input| {
        Ok(analyze_dialogue(input, &track.project).or_invalid()?.reads)
    })
}

pub(super) fn refine(
    inputs: ObservationInputs<'_>,
    additional: &[IndependentGapEvidence],
    pickups: Option<&TailPickupDiscovery<'_>>,
) -> io::Result<RefinedDialogue> {
    let (mut result, gaps) =
        with_local_input(&inputs, |input| analyze_edits(input, &inputs, additional))?;
    if let Some(pickups) = pickups {
        result.source_ranges.extend(pickups.source_ranges());
        result
            .source_ranges
            .sort_by_key(|part| part.range.start().value());
    }
    let file = evidence_document(inputs.track, inputs.recorded, &result)?;
    Ok(RefinedDialogue { result, gaps, file })
}

fn evidence_document(
    track: &PreparedTrack,
    recorded: &RecordedDialogue,
    result: &DialogueAnalysis,
) -> io::Result<Vec<u8>> {
    use super::source_frames as range;
    let markers =
        match &result.markers {
            DialogueMarkers::Unavailable => Value::Null,
            DialogueMarkers::Observed(markers) => json!(markers.iter().map(|item| json!({
            "at": item.pulse.at.value(), "range": range(item.pulse.range), "channel": item.pulse.channel,
            "relation": match item.relation {
                MarkerRelation::CorroboratedRestart => "corroborated_restart",
                MarkerRelation::PossibleSlate => "possible_slate",
                MarkerRelation::Uncorroborated => "uncorroborated",
                MarkerRelation::Unmeasured => "unmeasured",
            },
            "restart_at": item.restart_at,
        })).collect::<Vec<_>>()),
        };
    serde_json::to_vec_pretty(&json!({
        "schema": "otohane.dialogue-evidence.v2",
        "snapshot_sha256": track.snapshot.identity().to_hex(),
        "recording_sha256": recorded.recording_sha256.to_hex(),
        "g2p_dictionary_sha256": recorded.g2p_dictionary_sha256.to_hex(),
        "marker": markers,
        "ctc_peaks": recorded.emissions.ctc_emissions().and_then(|ctc| {
            otohane_render::cutcheck::ctc_boundary::peaks(ctc, track.snapshot.bundle().extent())
        }),
        "reads": result.reads.iter().map(|read| {
            let mut value = json!({
                "dialogue_id": read.dialogue_id, "asr_indices": read.segments, "coarse": range(read.coarse),
                "lexical": read.lexical.map(range), "retained": read.retained.map(range),
                "alignment_observation_id": read.alignment_index.map(|index| result.alignments[index].id().as_str()),
            });
            if let Some(recovery) = &read.marker_recovery {
                value["marker_recovery"] = json!({
                "kind": recovery.kind,
                "marker_frame": recovery.marker_frame,
                "marker_channel": recovery.marker_channel,
                "search_window": range(recovery.search_window),
                "lexical": range(recovery.recovered_lexical),
                "missing": range(recovery.missing_lexical),
                "original_coarse": recovery.original_coarse.map(range),
                "original_asr_indices": recovery.original_asr_indices,
                "emission_id": recovery.emission_id,
                "alignment_id": recovery.alignment_id,
                "mean_probability_x10000": recovery.mean_probability_x10000,
                "missing_mean_probability_x10000": recovery.missing_mean_probability_x10000,
                "supported_tokens": recovery.supported_tokens,
                "total_tokens": recovery.total_tokens,
                });
            }
            value
        }).collect::<Vec<_>>(),
        "restarts": result.restarts.iter().map(|split| json!({
            "asr_observation_id": split.asr_id.as_str(), "alignment_observation_id": split.alignment_id.as_str(),
            "asr_index": split.segment_index,
            "first": range(split.first_source), "restart": range(split.restart_source),
            "first_text": [split.first_text.start, split.first_text.end],
            "restart_text": [split.restart_text.start, split.restart_text.end],
        })).collect::<Vec<_>>(),
        "source_boundaries": result.source_boundaries.iter().map(|boundary| json!({
            "frame": boundary.frame, "alternatives": boundary.alternatives,
        })).collect::<Vec<_>>(),
        "source_ranges": result.source_ranges.iter().map(|part| json!({
            "asr_index": part.asr_index, "text": part.text.as_ref().map(|text| [text.start, text.end]),
            "range": range(part.range), "lexical": part.lexical.map(range),
            "dialogue_id": part.dialogue_id, "pickup": part.pickup,
        })).collect::<Vec<_>>(),
        "protected": result.protected.spans().iter().copied().map(range).collect::<Vec<_>>(),
    })).or_invalid()
}

fn check_phones(phones: &[String]) -> io::Result<()> {
    let valid = |phone: &String| {
        !phone.is_empty() && !phone.contains(char::is_whitespace) && phone != "-" && phone != "*"
    };
    if phones.iter().all(valid) {
        Ok(())
    } else {
        Err(invalid("記録済み G2P の音素ラベルが不正です"))
    }
}

fn exact_word_labels(word: &RecordedWord) -> io::Result<Vec<&str>> {
    if word.phones.is_empty() {
        return Ok(labels(&word.romanization));
    }
    check_phones(&word.phones)?;
    Ok(word.phones.iter().map(String::as_str).collect())
}

fn labels(text: &str) -> Vec<&str> {
    text.split_inclusive(|_: char| true).collect()
}

#[cfg(test)]
mod recovery_tests {
    use super::*;
    use crate::pass::test_support::DialogueFixture;
    use otohane_io::analysis::MarkerRecoveryKind;

    const FRAMES: i64 = 768_000;
    const MARKER: i64 = 432_000;
    const SEGMENTS: [(i64, i64, &str); 5] = [
        (24_000, 72_000, "まみむ"),
        (84_000, 228_000, "あいうえおかきくけこさし"),
        (240_000, 278_400, "はーいリテイク"),
        (408_000, 504_000, "きくけこさし"),
        (576_000, 672_000, "めもや"),
    ];
    const AUDIBLE: [(i64, i64); 5] = [
        (24_000, 72_000),
        (84_000, 228_000),
        (240_000, 278_400),
        (336_000, 504_000),
        (576_000, 672_000),
    ];

    fn ctc_class(start: i64) -> usize {
        match start {
            84_000..228_000 => 1 + ((start - 84_000) / 12_000) as usize,
            336_000..408_000 => 1 + ((start - 336_000) / 12_000) as usize,
            408_000..504_000 => 7 + ((start - 408_000) / 16_000) as usize,
            _ => 0,
        }
    }

    fn fixture() -> DialogueFixture {
        let mut input = DialogueFixture::new(
            FRAMES,
            &["まみむ", "あいうえおかきくけこさし", "めもや"],
            &SEGMENTS.map(|(start, end, text)| {
                (start, end, AsrPositionEvidence::ProviderVerified, text)
            }),
            &AUDIBLE,
            &[
                "-", "a", "b", "c", "d", "e", "f", "g", "h", "i", "j", "k", "l", "*",
            ],
            ctc_class,
            Some(MARKER),
            &[("L1", &[0]), ("L2", &[1]), ("L2", &[3]), ("L3", &[4])],
        );
        let word = |end, romanization: &str| RecordedWord {
            start: 0,
            end,
            pronunciation: "x".into(),
            romanization: romanization.into(),
            phones: Vec::new(),
        };
        input.local.line_romanizations = [("L1", "mno"), ("L2", "abcdefghijkl"), ("L3", "mno")]
            .map(|(id, reading)| (id.into(), reading.into()))
            .into();
        input.local.segment_words = [
            (1, vec![word(12, "abcdefghijkl")]),
            (3, vec![word(6, "ghijkl")]),
        ]
        .into();
        input
    }

    #[test]
    fn refine_recovers_the_dropped_lead_in_from_whole_line_labels() {
        let fixture = fixture();
        let refined = fixture.refine();
        assert_eq!(
            refined.file,
            fixture.refine().file,
            "replay is byte-identical"
        );

        let recovered: Vec<_> = refined
            .result
            .reads
            .iter()
            .filter(|read| read.marker_recovery.is_some())
            .collect();
        assert_eq!(recovered.len(), 1);
        let read = recovered[0];
        let recovery = read.marker_recovery.as_ref().unwrap();
        assert_eq!(
            (read.dialogue_id.as_str(), read.segments.as_slice()),
            ("L2", &[3][..])
        );
        assert_eq!(recovery.kind, MarkerRecoveryKind::Prefix);
        assert_eq!(recovery.recovered_lexical.start().value(), 336_000);
        let original = recovery.original_coarse.unwrap();
        assert!(recovery.recovered_lexical.end().value() < original.end().value());

        let evidence: Value = serde_json::from_slice(&refined.file).unwrap();
        let reads = evidence["reads"].as_array().unwrap();
        assert_eq!(
            reads
                .iter()
                .filter(|read| read.get("marker_recovery").is_some())
                .count(),
            1,
            "reads without a recovery keep their previous bytes"
        );

        let lexical = recovery.recovered_lexical;
        let artifact = fixture.artifact(refined);
        let bound = otohane_io::analysis::decode(artifact.bytes, &fixture.track.snapshot).unwrap();
        assert!(bound.dialogue_positions["L2"].contains(&lexical));
    }

    #[test]
    fn reading_speed_is_bounded_by_kana_not_ctc_labels() {
        let counts = |fixture: &DialogueFixture| {
            with_local_input(
                &ObservationInputs {
                    track: &fixture.track,
                    asr: &fixture.asr,
                    envelope: &fixture.envelope,
                    marker: None,
                    audible: &fixture.audible,
                    protected: &fixture.protected,
                    coarse: &fixture.coarse,
                    recorded: &fixture.local,
                },
                |input| Ok(input.script_kana_counts.to_vec()),
            )
            .unwrap()
        };
        let mut fixture = fixture();
        assert_eq!(counts(&fixture), [Some(3), Some(12), Some(3)]);
        fixture
            .local
            .line_romanizations
            .insert("L1".into(), "mamimu".into());
        assert_eq!(counts(&fixture)[0], Some(3), "six labels, three kana");
    }
}
