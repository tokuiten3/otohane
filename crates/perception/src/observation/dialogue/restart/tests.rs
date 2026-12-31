#[path = "../../../../../plan/tests/support/mod.rs"]
mod support;

use super::{propose, WordTimingInput};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    observation::{
        AsrPositionEvidence, AsrSegment, AsrTranscript, CtcAlignment, CtcToken, Observation,
        ObservationOrigin, ObservationState, ObservationValue,
    },
    snapshot::InputSnapshot,
};
use support::{hash, method, source};

#[test]
fn restart_split_uses_the_same_ctc_and_acoustic_bounds_for_all_acquisitions() {
    let clock = source();
    let snapshot = InputSnapshot::new(support::source_input(clock, 480_000, false)).unwrap();
    let range = |start, end| SourceRange::from_values(clock, start * 48, end * 48).unwrap();
    let segment = range(1000, 9000);
    let asr_value = ObservationValue::Asr(AsrTranscript {
        unplaced_ranges: None,
        coverage: DisjointSpans::new(clock, vec![segment]).unwrap(),
        segments: vec![AsrSegment {
            position: AsrPositionEvidence::ProviderVerified,
            text: "これからの、これからの二十年".into(),
            range: segment,
        }],
        unaligned: vec![],
    });
    let observation = |id: &str, mode: &str, origin, value| {
        method::observation(
            &snapshot,
            id,
            segment,
            ObservationState::Observed(value),
            origin,
            &[("preprocessing", "synthetic"), ("fixture_origin", mode)],
        )
    };
    let tails = |pause: i64| {
        [
            ((0..4), 1100, 1500, "コレカラ"),
            ((4..5), 1500, 1600, "ノ"),
            ((6..10), 1600 + pause, 2000 + pause, "コレカラ"),
            ((10..11), 2000 + pause, 2100 + pause, "ノ"),
            ((11..14), 2100 + pause, 2600 + pause, "ニジューネン"),
        ]
        .map(|(text, a, b, pronunciation)| WordTimingInput {
            text,
            source: Some(range(a, b)),
            pronunciation,
        })
    };
    let alignment_value = |words: &[WordTimingInput<'_>]| {
        ObservationValue::CtcAlignment(CtcAlignment {
            tokens: words
                .iter()
                .map(|word| CtcToken {
                    label: word.pronunciation.into(),
                    range: word.source.unwrap(),
                    log_probability: -0.1,
                })
                .collect(),
        })
    };
    let script = ["これからの二十年にわたる長い計画"];
    let scripted_twice = ["これからの、これからの二十年にわたる長い計画"];
    let empty = DisjointSpans::empty(clock);
    let protected = DisjointSpans::new(clock, vec![range(2200, 2340)]).unwrap();
    let mut baseline = None;
    for (mode, origin) in [
        ("server", ObservationOrigin::Live),
        ("local", ObservationOrigin::Live),
        ("replay", ObservationOrigin::Replay { cache_key: hash(9) }),
    ] {
        let words = tails(800);
        let asr = observation("asr", mode, origin, asr_value.clone());
        let ctc = observation("ctc", mode, origin, alignment_value(&words));
        let candidate_for = |ctc: &Observation,
                             words: &[WordTimingInput<'_>],
                             script: &[&str],
                             protected: &DisjointSpans<_>| {
            propose(&snapshot, &asr, 0, ctc, words, script, protected).unwrap()
        };
        let candidate = candidate_for(&ctc, &words, &script, &empty).unwrap();
        assert_eq!(candidate.first_source, range(1000, 1800));
        assert_eq!(candidate.restart_source, range(2300, 9000));
        assert_eq!(candidate.first_text, 0..6);
        assert_eq!(candidate.asr_id, *asr.id());
        assert_eq!(candidate.alignment_id, *ctc.id());
        let ObservationValue::CtcAlignment(mut occupied) = alignment_value(&words) else {
            panic!("fixture is a CTC alignment");
        };
        occupied.tokens.insert(
            2,
            CtcToken {
                label: "声".into(),
                range: range(1900, 1950),
                log_probability: -0.1,
            },
        );
        let ctc_with_speech = observation(
            "ctc-with-speech",
            mode,
            origin,
            ObservationValue::CtcAlignment(occupied),
        );
        assert!(candidate_for(&ctc_with_speech, &words, &script, &empty).is_none());
        assert!(candidate_for(&ctc, &words, &scripted_twice, &empty).is_none());
        assert!(candidate_for(&ctc, &words, &script, &protected).is_none());
        for (pause, expected) in [(649, false), (650, true)] {
            let words = tails(pause);
            let ctc = observation("ctc", mode, origin, alignment_value(&words));
            assert_eq!(
                candidate_for(&ctc, &words, &script, &empty).is_some(),
                expected
            );
        }
        if let Some(baseline) = &baseline {
            assert_eq!(&candidate, baseline);
        } else {
            baseline = Some(candidate);
        }
    }
}
