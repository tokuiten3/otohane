use super::{ctc_boundary, script::*};
use crate::{
    physical_qc::method_identity,
    qc_support::{hash, snapshot, timeline},
    types::required_context,
    AlignmentMetrics, TakeBaseline,
};
use otohane_io::{analysis::SourceAsrSegment, script::Script};
use otohane_plan::{
    decisions::Severity,
    interval::SourceRange,
    measurement::{MeasurementResult, MeasurementState, MeasurementTarget, RenderScope},
    observation::{CtcEmissions, CtcFrame},
};
use serde_json::json;
use std::{collections::BTreeMap, path::Path};

fn target() -> MeasurementTarget {
    MeasurementTarget::rendered(
        &snapshot(3, 144000),
        &timeline(0, None),
        hash(8),
        hash(9),
        RenderScope::Voice,
    )
    .unwrap()
}

#[test]
fn source_ctc_detects_mid_phone_head_and_tail_but_not_touching() {
    let snapshot = snapshot(3, 144000);
    let range = |s, e| SourceRange::from_values(snapshot.bundle().clock(), s, e).unwrap();
    let ctc = CtcEmissions {
        labels: vec!["-".into(), "k".into()],
        blank_index: 0,
        frames: (0..150)
            .map(|i| CtcFrame {
                range: range(i * 960, i * 960 + 960),
                log_probs: if matches!(i, 1 | 2 | 4) {
                    vec![-9., -0.01]
                } else {
                    vec![-0.01, -9.]
                },
            })
            .collect(),
    };
    let peaks = ctc_boundary::peaks(&ctc, snapshot.bundle().extent()).unwrap();
    let check = |head, tail| {
        ctc_boundary::measure(
            &target(),
            hash(1),
            snapshot.bundle().extent(),
            [Some(range(head, tail))],
            Some(&peaks),
        )
        .unwrap()
    };
    let result = check(1920, 4000);
    assert_eq!(result.findings().len(), 2);
    assert!(result
        .findings()
        .iter()
        .all(|f| f.severity() == Severity::Review));
    assert!(check(960, 4800).findings().is_empty());
    let inspect = |clips| {
        ctc_boundary::measure(
            &target(),
            hash(1),
            snapshot.bundle().extent(),
            clips,
            Some(&peaks),
        )
        .unwrap()
    };
    let left = Some(range(0, 1920));
    let right = Some(range(1920, 144000));
    assert!(inspect([left, right]).findings().is_empty());
    assert_eq!(inspect([right, left]).findings().len(), 1);
}

#[test]
fn source_ctc_without_full_coverage_is_unmeasured() {
    let snapshot = snapshot(3, 144000);
    let extent = snapshot.bundle().extent();
    let range = |s, e| SourceRange::from_values(snapshot.bundle().clock(), s, e).unwrap();
    let emissions = |indices: Vec<i64>| CtcEmissions {
        labels: vec!["-".into(), "k".into()],
        blank_index: 0,
        frames: indices
            .into_iter()
            .map(|i| CtcFrame {
                range: range(i * 960, i * 960 + 960),
                log_probs: vec![-0.01, -9.],
            })
            .collect(),
    };
    for complete in [(0..150).collect(), (0..149).collect()] {
        assert!(ctc_boundary::peaks(&emissions(complete), extent).is_some());
    }
    for partial in [
        vec![],
        (0..148).collect(),
        (1..150).collect(),
        (0..150).filter(|&i| i != 75).collect(),
    ] {
        let peaks = ctc_boundary::peaks(&emissions(partial), extent);
        assert!(peaks.is_none());
        let result = ctc_boundary::measure(
            &target(),
            hash(1),
            extent,
            [Some(range(1920, 4000))],
            peaks.as_deref(),
        )
        .unwrap();
        assert!(result.context().required());
        assert!(matches!(
            result.state(),
            MeasurementState::Unmeasured { .. }
        ));
    }
}

#[test]
fn final_asr_fixed_responses_review_omission_repeat_insertion_and_substitution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    std::fs::write(&path, "あおいそら\nしろいくもだよ").unwrap();
    let script = Script::load(&path).unwrap();
    let snap = snapshot(3, 144000);
    let context = required_context(
        "voice.cutcheck.alignment",
        target(),
        method_identity("synthetic").unwrap(),
        BTreeMap::new(),
    )
    .unwrap();
    let alignment = MeasurementResult::<AlignmentMetrics>::new(
        context,
        MeasurementState::Unmeasured {
            reason: "independent".into(),
        },
        vec![],
    )
    .unwrap();
    let source = [SourceAsrSegment {
        asr_index: 0,
        id: "one".into(),
        range: snap.bundle().extent(),
        text: "あおいそらしろいくもだよ".into(),
        dialogue_id: None,
        raw_dialogue_id: None,
        position_verified: true,
    }];
    for (text, kind) in [
        ("あおいそら", "omission"),
        ("かおいそらしろいくもだね", "multiple"),
        ("あおいそらあおいそらしろいくもだよ", "repetition"),
        ("あおいそらさかなしろいくもだよ", "insertion"),
        ("あおいそらあかいはな", "substitution"),
        ("あおいそらしろいくもだよ", ""),
    ] {
        let provider = json!({"provider":"openai","model":"gpt-transcribe"});
        let runtime = CloudScriptMatch {
            provider: provider.clone(),
            transcribe: Box::new(move |path, sha, rate, frames, saved| {
                assert!(saved.is_none());
                assert_eq!(path, Path::new("voice.wav"));
                assert_eq!((rate, frames), (48000, 144000));
                Ok(
                    json!({"blob_sha256":sha.to_hex(),"document":{"cloud_asr":provider,"windows":[{"start_sample":0,"text":text}]}}),
                )
            }),
        };
        let takes = BTreeMap::from([(
            2,
            TakeBaseline {
                answer_id: "chosen".into(),
                spans: vec![[0.02, 2.98]],
            },
        )]);
        let result = check_script_match(
            &snap,
            3.,
            &alignment,
            Some(ScriptMatchInputs {
                script: &script,
                evidence: ScriptMatchEvidence::Cloud(&runtime, None),
                takes: &takes,
                source: Some(&source),
            }),
            ScriptMatchAudio {
                voice: Path::new("voice.wav"),
                voice_wav_sha256: hash(7),
                voice_rate: 48000,
                voice_frames: 144000,
            },
        )
        .unwrap();
        let MeasurementState::Measured(m) = result.state() else {
            panic!("{:?}", result.state())
        };
        assert_eq!(m.provider, "openai");
        assert_eq!(result.context().target().pcm_hash(), Some(hash(9)));
        if kind == "omission" {
            assert!(m
                .items
                .iter()
                .any(|item| item.line == 2 && item.raw_s == 1.0));
        }
        if kind == "multiple" {
            assert_eq!(m.discrepancies.len(), 2);
            assert_ne!(result.findings()[0].id(), result.findings()[1].id());
        } else if kind.is_empty() {
            assert!(result.findings().is_empty());
        } else {
            assert!(
                result
                    .findings()
                    .iter()
                    .any(|f| f.severity() == Severity::Review && f.reason().contains(kind)),
                "{kind}: {:?}",
                result.findings()
            );
        }
    }

    let audio = || ScriptMatchAudio {
        voice: Path::new("voice.wav"),
        voice_wav_sha256: hash(7),
        voice_rate: 48000,
        voice_frames: 144000,
    };
    let takes = BTreeMap::new();
    let provider = json!({"provider":"openai","model":"gpt-transcribe"});
    let valid = json!({"blob_sha256":hash(7).to_hex(),"document":{"cloud_asr":provider,"windows":[{"start_sample":0,"text":"あおいそら"}]}});
    let mut other_audio = valid.clone();
    other_audio["blob_sha256"] = json!(hash(6).to_hex());
    let mut other_provider = valid.clone();
    other_provider["document"]["cloud_asr"]["model"] = json!("other");
    let mut no_windows = valid.clone();
    no_windows["document"]["windows"] = json!(null);
    for (response, source) in [
        (None, Some(&source[..])),
        (Some(other_audio), Some(&source[..])),
        (Some(other_provider), Some(&source[..])),
        (Some(no_windows), Some(&source[..])),
        (Some(valid), None),
    ] {
        let runtime = CloudScriptMatch {
            provider: provider.clone(),
            transcribe: Box::new(move |_, _, _, _, _| {
                response
                    .clone()
                    .ok_or_else(|| std::io::Error::other("ASR failed"))
            }),
        };
        let input = ScriptMatchInputs {
            script: &script,
            evidence: ScriptMatchEvidence::Cloud(&runtime, None),
            takes: &takes,
            source,
        };
        let result = check_script_match(&snap, 3., &alignment, Some(input), audio()).unwrap();
        assert!(result.context().required());
        assert!(matches!(
            result.state(),
            MeasurementState::Unmeasured { .. }
        ));
    }
    let off = check_script_match(&snap, 3., &alignment, None, audio()).unwrap();
    assert!(!off.context().required());
    assert_eq!(
        off.context().conditions()["contract"],
        "recorded-script-match.v1"
    );
    assert!(matches!(
        off.state(),
        MeasurementState::NotApplicable { reason } if reason == OFF
    ));
}
