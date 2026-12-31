#![cfg(test)]

#[path = "../../plan/tests/support/mod.rs"]
mod plan_fixture;
use otohane_io::analysis;
use otohane_plan::{
    bundle::Channels,
    snapshot::{ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent},
    time::{Clock, SampleRate},
};

const ANALYSIS: &[u8] = include_bytes!("fixtures/analysis.json");

fn repeated(digit: char) -> ContentHash {
    ContentHash::parse_hex(&digit.to_string().repeat(64)).unwrap()
}

fn snapshot(identity: ContentHash) -> InputSnapshot {
    let clock = Clock::new(7, SampleRate::new(48_000).unwrap()).unwrap();
    let raw = plan_fixture::binding("SYNTHETIC", "Tr1", "raw-Tr1", repeated('a'), clock, 624_000);
    InputSnapshot::new(InputSnapshotInput {
        identity,
        config: repeated('b'),
        script: repeated('c'),
        profile: VersionedContent::new("profile-001".into(), "1".into(), repeated('d')).unwrap(),
        ..plan_fixture::bound_input(raw, Channels::Stereo, None)
    })
    .unwrap()
}

#[test]
fn published_analysis_binds_to_the_snapshot_and_preserves_evidence() {
    let snap = snapshot(repeated('1'));
    let archived = analysis::decode(ANALYSIS.to_vec(), &snap).unwrap();
    assert_eq!(archived.bytes.as_slice(), ANALYSIS);
    let checked = &archived.input;
    assert_eq!(&checked.binding, snap.source_binding());
    assert_eq!(archived.input.candidate_edges, [216_000]);
    assert_eq!(
        archived.input.candidate_ranges,
        [[192_000, 240_000], [245_000, 269_000]]
    );
    assert!(archived.input.candidates.iter().any(|candidate| matches!(
        candidate,
        otohane_plan::discovery::CandidateInput { id, start: 280_000, end: 300_000 } if id == "gap-next"
    )));
    let raw = std::str::from_utf8(ANALYSIS).unwrap();
    let changed_reason = raw.replacen("同じ台詞を2回完読", "同じ台詞を二度確認", 1);
    let changed = analysis::decode(changed_reason.into_bytes(), &snap).unwrap();
    assert_ne!(archived.analysis_id, changed.analysis_id);
    let different_snapshot = snapshot(repeated('2'));
    assert_ne!(
        archived.analysis_id,
        analysis::decode(ANALYSIS.to_vec(), &different_snapshot)
            .unwrap()
            .analysis_id
    );
    let candidate_ranges = r#""candidate_ranges": [[192000, 240000], [245000, 269000]]"#;
    for (before, after) in [
        (
            r#""hop_samples": "480""#,
            r#""hop_samples": "480", "hop_samples": "960""#,
        ),
        (r#""hop_samples": "480""#, r#""hop_samples": "0""#),
        (r#""index": 1"#, r#""index": 0"#),
        (
            r#""position_verified": true"#,
            r#""position_verified": false"#,
        ),
        (r#""envelope_id": "env-1""#, r#""envelope_id": "asr-1""#),
        (r#""marker": null"#, r#""legacy_marker": null"#),
        (r#""kind": "take""#, r#""kind": "take", "legacy": true"#),
        (r#""sample_rate": 48000"#, r#""sample_rate": 44100"#),
        (
            r#""candidate_edges": [216000]"#,
            r#""candidate_edges": [216000, 216000]"#,
        ),
        (candidate_ranges, r#""candidate_ranges": [[-1, 240000]]"#),
        (
            candidate_ranges,
            r#""candidate_ranges": [[240000, 240000]]"#,
        ),
        (
            candidate_ranges,
            r#""candidate_ranges": [[192000, 624001]]"#,
        ),
        (
            candidate_ranges,
            r#""candidate_ranges": [[245000, 269000], [192000, 240000]]"#,
        ),
        (
            candidate_ranges,
            r#""candidate_ranges": [[192000, 240000], [192000, 240000]]"#,
        ),
    ] {
        let malformed = if before == r#""position_verified": true"# {
            raw.replace(before, after)
        } else {
            raw.replacen(before, after, 1)
        };
        assert!(
            analysis::decode(malformed.into_bytes(), &snap).is_err(),
            "accepted invalid example: {after}"
        );
    }
}

#[test]
fn analysis_skips_unverified_asr_segments_without_a_nonempty_range() {
    use serde_json::{json, Value};

    let snap = snapshot(repeated('1'));
    let archived = analysis::decode(ANALYSIS.to_vec(), &snap).unwrap();
    let mut document: Value = serde_json::from_slice(ANALYSIS).unwrap();
    let asr_index = document["observations"]
        .as_array()
        .unwrap()
        .iter()
        .position(|item| item["kind"] == "asr")
        .unwrap();
    let asr = &mut document["observations"][asr_index];
    let start = asr["start"].clone();
    let segments = asr["segments"].as_array_mut().unwrap();
    segments.insert(
        0,
        json!({
            "observation_id": "asr-no-position",
            "start": start,
            "end": start,
            "text": "位置が未確定の発話",
            "classification": "speech",
            "position_verified": false,
        }),
    );
    for group in document["candidate_groups"].as_array_mut().unwrap() {
        for side in ["left_asr", "right_asr"] {
            if let Some(index) = group["evidence"][side]["index"].as_u64() {
                group["evidence"][side]["index"] = json!(index + 1);
            }
        }
    }
    let decode = |document: &Value| analysis::decode(serde_json::to_vec(document).unwrap(), &snap);
    let compatible = decode(&document).unwrap();
    assert_eq!(
        compatible.source_asr.as_deref().unwrap().len(),
        archived.source_asr.as_deref().unwrap().len()
    );
    assert_eq!(compatible.dialogue_positions, archived.dialogue_positions);
    assert_eq!(compatible.source_asr.unwrap()[0].asr_index, 1);

    document["observations"][asr_index]["segments"][0]["position_verified"] = json!(true);
    assert!(decode(&document).is_err());
}

#[test]
fn bound_gap_observations_write_and_read_the_analysis_file() {
    use otohane_io::{
        filesystem::publish_file,
        script::{Line, LineKind, Script},
        work::PreparedTrack,
    };
    use otohane_plan::{
        discovery::{CandidateInput, DiscoveryGroupKindInput},
        interval::SourceRange,
        observation::{
            AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
            EnvelopeWindow, Observation, ObservationOrigin, ObservationState, ObservationValue,
        },
    };
    use std::collections::BTreeMap;
    use std::io::Write;

    let snapshot = snapshot(repeated('1'));
    let extent = snapshot.bundle().extent();
    let clock = extent.clock();
    let script = Script {
        compiled: None,
        readings: Default::default(),
        events: Default::default(),
        sha256: snapshot.script().to_hex(),
        lines: vec![Line {
            id: "line-1".into(),
            line_number: 1,
            kind: LineKind::Dialogue("声の観測".into()),
        }],
    };
    let track = PreparedTrack {
        project: Default::default(),
        edit_audio: Default::default(),
        snapshot,
        script,
        processed_sync: None,
        labels: None,
        continuous_se_onset: Default::default(),
        se_gain_adjustments: Default::default(),
        se_label_gain_adjustments: Default::default(),
        se_pan_adjustments: Default::default(),
        build_settings_sha256: repeated('9'),
        config_file_sha256: repeated('0'),
    };
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let spans = |regions: &[(i64, i64)]| plan_fixture::spans(clock, regions);
    let observation = |id: &str, payload, parameters: &[(&str, &str)]| {
        plan_fixture::method::observation(
            &track.snapshot,
            id,
            extent,
            ObservationState::Observed(payload),
            ObservationOrigin::Replay {
                cache_key: repeated('5'),
            },
            parameters,
        )
    };
    let asr = observation(
        "asr",
        ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            coverage: spans(&[(0, 624_000)]),
            segments: [(0, 48_000), (336_000, 624_000)]
                .into_iter()
                .map(|(start, end)| AsrSegment {
                    text: "声".into(),
                    range: range(start, end),
                    position: AsrPositionEvidence::ProviderVerified,
                })
                .collect(),
            unaligned: vec![],
        }),
        &[],
    );
    let audible = spans(&[(0, 48_960), (144_000, 146_400), (335_040, 624_000)]);
    let protected = spans(&[(47_520, 48_960), (335_040, 336_480)]);
    let envelope = |strength| {
        observation(
            "envelope",
            ObservationValue::Envelope(AcousticEnvelope {
                windows: (0..624_000)
                    .step_by(480)
                    .map(|start| {
                        let range = range(start, start + 480);
                        let rms = if audible.intersects(range).unwrap() {
                            strength
                        } else {
                            0.0
                        };
                        EnvelopeWindow {
                            range,
                            channels: vec![ChannelEnvelope { rms, peak: rms }; 2],
                        }
                    })
                    .collect(),
            }),
            &[("window_samples", "480"), ("hop_samples", "480")],
        )
    };
    let recorded = envelope(0.1);
    let generate = |recorded: &Observation| {
        analysis::from_observations(
            &track,
            analysis::AnalysisEvidence {
                asr: &asr,
                envelope: recorded,
                audible: &audible,
                protected: &protected,
                marker: None,
                geometry: Default::default(),
                lines: &BTreeMap::new(),
                gaps: otohane_plan::gap_discovery::build(
                    &track.snapshot,
                    &asr,
                    recorded,
                    &audible,
                    &protected,
                    otohane_plan::gap_discovery::GapOptions {
                        long_wait_s: Some(track.project.analysis.long_wait_s),
                        ..Default::default()
                    },
                )
                .unwrap(),
                refinements: None,
            },
        )
        .unwrap()
    };
    let generated = generate(&recorded);
    let temporary = tempfile::tempdir().unwrap();
    let path = temporary.path().join("analysis.json");
    publish_file(&path, |file| file.write_all(generated.bytes.as_slice())).unwrap();
    let decoded = analysis::decode(std::fs::read(path).unwrap(), &track.snapshot).unwrap();
    assert_eq!(decoded.analysis_id, generated.analysis_id);
    let question = &decoded.input.candidate_groups[0];
    let DiscoveryGroupKindInput::SpanGroup {
        candidate_ids,
        evidence,
    } = &question.kind
    else {
        panic!("the shared gap planner must produce a span group")
    };
    assert_eq!(evidence.asr_id.as_str(), "asr");
    assert_eq!(evidence.envelope_id.as_str(), "envelope");
    assert_eq!(candidate_ids.len(), 3);
    assert!(decoded.input.candidates.iter().any(|candidate| matches!(
        candidate,
        CandidateInput {
            start: 144_000,
            end: 146_400,
            ..
        }
    )));
    let changed = generate(&envelope(0.2));
    assert_ne!(changed.analysis_id, decoded.analysis_id);
}

#[test]
fn recovered_dialogue_positions_bind_without_breaking_legacy_analysis() {
    use otohane_plan::interval::SourceRange;
    use serde_json::{json, Value};

    let snap = snapshot(repeated('1'));
    let legacy = analysis::decode(ANALYSIS.to_vec(), &snap).unwrap();
    assert!(legacy.dialogue_positions.contains_key("d-2"));

    let mut document: Value = serde_json::from_slice(ANALYSIS).unwrap();
    let base = document["observations"][0].clone();
    let mut emissions = base.clone();
    emissions["observation_id"] = json!("ctc-emissions");
    emissions["kind"] = json!("ctc_emissions");
    emissions["method"]["parameters"]["preprocessing"] = json!("mono-16k-v1");
    let mut alignment = base;
    alignment["observation_id"] = json!("ctc-alignment");
    alignment["kind"] = json!("ctc_alignment");
    alignment["method"]["parameters"]["preprocessing"] = json!("mono-16k-v1");
    document["observations"]
        .as_array_mut()
        .unwrap()
        .extend([emissions, alignment]);
    document["recovered_dialogue_positions"] = json!([{
        "dialogue_id": "d-2",
        "kind": "prefix",
        "lexical": [180_000, 220_000],
        "retained": [179_000, 221_000],
        "missing": [180_000, 192_000],
        "original_coarse": [192_000, 240_000],
        "original_asr_indices": [1],
        "emission_id": "ctc-emissions",
        "alignment_id": "ctc-alignment",
        "mean_probability_x10000": 9_000,
        "supported_tokens": 12,
        "total_tokens": 12,
    }]);
    let bytes = serde_json::to_vec(&document).unwrap();
    let clock = snap.bundle().clock();
    let recovered = SourceRange::from_values(clock, 180_000, 220_000).unwrap();
    let bound = analysis::decode(bytes.clone(), &snap).unwrap();
    assert!(bound.dialogue_positions["d-2"].contains(&recovered));
    assert_ne!(bound.analysis_id, legacy.analysis_id);

    for (field, value) in [
        ("lexical", json!([-1, 220_000])),
        ("original_coarse", json!([174_000, 240_000])),
        ("original_coarse", json!([221_000, 241_000])),
        ("original_asr_indices", json!([0])),
        ("original_coarse", Value::Null),
    ] {
        let mut invalid = document.clone();
        invalid["recovered_dialogue_positions"][0][field] = value;
        assert!(analysis::decode(serde_json::to_vec(&invalid).unwrap(), &snap).is_err());
    }

    let observations = document["observations"].as_array_mut().unwrap();
    let record = observations
        .iter_mut()
        .find(|item| item["kind"] == "ctc_emissions")
        .unwrap();
    let start = record["start"].clone();
    let end = record["end"].clone();
    *record = json!({
        "observation_id": "ctc-emissions",
        "kind": "ctc_emissions",
        "state": "not_observed",
        "reason": "model unavailable",
        "start": start,
        "end": end,
    });
    assert!(analysis::decode(serde_json::to_vec(&document).unwrap(), &snap).is_err());
}

#[test]
fn span_scope_binds_an_optional_take_but_not_null() {
    use otohane_plan::discovery::DiscoveryGroupKindInput;
    let snap = snapshot(repeated('1'));
    let mut document: serde_json::Value = serde_json::from_slice(ANALYSIS).unwrap();
    document["candidates"][2]["start"] = 54000.into();
    document["candidates"][2]["end"] = 66000.into();
    let decode =
        |value: &serde_json::Value| analysis::decode(serde_json::to_vec(value).unwrap(), &snap);
    for scope in [None, Some("take-first")] {
        if let Some(id) = scope {
            document["candidate_groups"][1]["take_candidate_id"] = id.into();
        }
        let bound = decode(&document).unwrap();
        assert!(
            matches!(&bound.input.candidate_groups[1].kind,DiscoveryGroupKindInput::Span{take_candidate_id,..} if take_candidate_id.as_deref()==scope)
        );
    }
    document["candidate_groups"][1]["take_candidate_id"] = serde_json::Value::Null;
    assert!(decode(&document).is_err());
}
