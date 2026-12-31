use super::*;
use crate::{
    measurement::required_context,
    qc_support::{hash, snapshot, timeline},
};
use otohane_io::analysis::SourceAsrSegment;
use otohane_plan::measurement::MeasurementTarget;
use serde_json::json;

#[test]
fn final_asr_fixed_responses_review_omission_repeat_insertion_and_substitution() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    std::fs::write(&path, "あおいそら\nしろいくもだよ").unwrap();
    let script = Script::load(&path).unwrap();
    let snap = snapshot(3, 144000);
    let context = required_context(
        "voice.cutcheck.alignment",
        MeasurementTarget::rendered(
            &snap,
            &timeline(0, None),
            hash(8),
            hash(9),
            RenderScope::Voice,
        )
        .unwrap(),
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
        assert_eq!(result.context().target().pcm_hash(), hash(9));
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
