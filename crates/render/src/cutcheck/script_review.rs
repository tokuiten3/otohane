use std::collections::BTreeMap;

use otohane_plan::{
    decisions::{ResolvedSpan, Severity, SpanAction},
    measurement::{MeasurementResult, MeasurementScope, MeasurementTarget, RenderScope},
    timeline::TimelineIr,
    Error, Result,
};
use serde::Serialize;

use crate::physical_qc::{finding, method_identity};

mod detector;
pub mod short_duplicate;
pub use detector::{Input, Line, Utterance};

pub const CHECK_ID: &str = "voice.script_check";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReviewKind {
    Duplicate,
    Unbound,
    ShortDuplicate,
    ShortDuplicateCandidate,
}

impl ReviewKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Duplicate => "script_duplicate",
            Self::Unbound => "script_unbound",
            Self::ShortDuplicate => "script_short_duplicate",
            Self::ShortDuplicateCandidate => "script_short_duplicate_candidate",
        }
    }

    fn severity(self) -> Severity {
        match self {
            Self::ShortDuplicateCandidate => Severity::Report,
            Self::Duplicate | Self::Unbound | Self::ShortDuplicate => Severity::Review,
        }
    }
}

impl Serialize for ReviewKind {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

#[derive(Debug, Serialize)]
pub struct ScriptReview {
    pub id: String,
    pub kind: ReviewKind,
    pub source: [i64; 2],
    pub dialogue: Option<ScriptDialogue>,
    pub utterances: Vec<ScriptObservation>,
    pub resolved_spans: Vec<ScriptSpan>,
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub short_duplicate: Option<short_duplicate::ShortDuplicate>,
}

#[derive(Debug, Serialize)]
pub struct ScriptDialogue {
    pub id: String,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct ScriptObservation {
    pub id: String,
    pub text: String,
    pub source: [i64; 2],
    pub retained_fraction: f64,
}

#[derive(Debug, Serialize)]
pub struct ScriptSpan {
    source: [i64; 2],
    action: SpanAction,
}

pub fn measurement(
    target: &MeasurementTarget,
    ir: &TimelineIr,
    conditions: BTreeMap<String, String>,
    input: Option<Input<'_>>,
    resolved: &[ResolvedSpan],
) -> Result<MeasurementResult<Vec<ScriptReview>>> {
    if target.scope() != &MeasurementScope::Rendered(RenderScope::Voice) {
        return Err(Error::Invalid(
            "script check requires a rendered voice target",
        ));
    }
    let context = crate::types::required_context(
        CHECK_ID,
        target.clone(),
        method_identity("script-check")?,
        conditions,
    )?;
    let reviews = input.map(|input| {
        let mut reviews = detector::check(&input, ir);
        for review in &mut reviews {
            review.resolved_spans = resolved
                .iter()
                .filter_map(|span| {
                    let range = span.range;
                    let source = [range.start().value(), range.end().value()];
                    review
                        .utterances
                        .iter()
                        .any(|utterance| {
                            source[0] < utterance.source[1] && utterance.source[0] < source[1]
                        })
                        .then_some(ScriptSpan {
                            source,
                            action: span.action,
                        })
                })
                .collect();
        }
        reviews
    });
    let measured = reviews.ok_or_else(|| {
        "解析に原音の ASR 観測がありません。analyze を再実行してください".to_owned()
    });
    crate::types::bind_measurement(context, measured, |context, reviews| {
        reviews
            .iter()
            .map(|review| {
                finding(
                    context,
                    &review.id,
                    review.kind.severity(),
                    review.note.clone(),
                )
            })
            .collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::qc_support::{hash, material, measured_value, snapshot, voice};
    use otohane_plan::{interval::DisjointSpans, snapshot::InputSnapshot, time::Clock};

    fn timeline(snapshot: &InputSnapshot) -> TimelineIr {
        let clock = snapshot.bundle().clock();
        let material = material(snapshot, DisjointSpans::empty(clock));
        TimelineIr::new(
            Clock::new(2, clock.rate()).unwrap(),
            vec![
                voice(&material, "left", 0, 96_000),
                voice(&material, "right", 144_000, 240_000),
            ],
            vec![],
            vec![],
        )
        .unwrap()
    }

    fn measure_short(
        script: &str,
        left: &str,
        right: &str,
        drop_left_tail: bool,
    ) -> MeasurementResult<Vec<ScriptReview>> {
        let snapshot = snapshot(2, 240_000);
        let ir = timeline(&snapshot);
        let target =
            MeasurementTarget::rendered(&snapshot, &ir, hash(8), hash(9), RenderScope::Voice)
                .unwrap();
        let lines = [Line {
            id: "line-1",
            text: script,
            kana: script.chars().collect(),
        }];
        let left_range = if drop_left_tail {
            [80_000, 104_000]
        } else {
            [48_000, 91_200]
        };
        let rows = [
            ("utt-0", left, left_range),
            ("utt-1", right, [144_000, 211_200]),
        ]
        .map(|(id, text, [start, end])| Utterance {
            id,
            text: "synthetic",
            kana: text.chars().collect(),
            folded_cue: vec![],
            lexical: true,
            speechlike: true,
            start,
            end,
            line: Some(0),
        });
        measurement(
            &target,
            &ir,
            BTreeMap::new(),
            Some(Input {
                lines: &lines,
                utterances: &rows,
                markers: &[],
            }),
            &[],
        )
        .unwrap()
    }

    #[test]
    fn short_seam_repeat_is_reviewed_with_its_detail() {
        let result = measure_short("さあこれがいいね", "さあこれ", "これがいいね", false);
        let reviews = measured_value(&result);
        assert_eq!(reviews.len(), 1, "{reviews:?}");
        assert_eq!(reviews[0].kind, ReviewKind::ShortDuplicate);
        let detail = reviews[0].short_duplicate.as_ref().unwrap();
        assert_eq!(detail.reading, "これ");
        assert_eq!(detail.mora, 2);
        assert_eq!(detail.line.as_deref(), Some("line-1"));
        assert_eq!(detail.kana, Some([2, 4]));
        assert_eq!(detail.seam_source, [96_000, 144_000]);
        let findings = result.findings();
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity(), Severity::Review);
        let value = serde_json::to_value(reviews).unwrap();
        assert_eq!(value[0]["kind"], "script_short_duplicate");
        assert_eq!(value[0]["short_duplicate"]["confidence"], "confirmed");
    }

    #[test]
    fn review_kinds_keep_their_serialized_names() {
        assert_eq!(
            serde_json::to_value([
                ReviewKind::Duplicate,
                ReviewKind::Unbound,
                ReviewKind::ShortDuplicate,
                ReviewKind::ShortDuplicateCandidate,
            ])
            .unwrap(),
            serde_json::json!([
                "script_duplicate",
                "script_unbound",
                "script_short_duplicate",
                "script_short_duplicate_candidate"
            ])
        );
    }

    #[test]
    fn long_duplicate_keeps_its_single_existing_finding() {
        let result = measure_short(
            "さあこれがいいね",
            "さあこれがいいこれ",
            "これがいいね",
            false,
        );
        let reviews = measured_value(&result);
        assert_eq!(
            reviews.iter().map(|review| review.kind).collect::<Vec<_>>(),
            [ReviewKind::Duplicate],
            "{reviews:?}"
        );
    }

    #[test]
    fn script_repetition_and_repaired_seam_produce_no_short_finding() {
        for (script, drop_left_tail) in
            [("さあこれこれがいいね", false), ("さあこれがいいね", true)]
        {
            let result = measure_short(script, "さあこれ", "これがいいね", drop_left_tail);
            let reviews = measured_value(&result);
            assert!(
                reviews
                    .iter()
                    .all(|review| review.short_duplicate.is_none()),
                "{script}: {reviews:?}"
            );
            assert!(result.findings().is_empty(), "{script}");
        }
    }
}
