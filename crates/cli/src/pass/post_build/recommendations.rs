use std::collections::BTreeMap;

use super::{Finding, Recommendation};
use crate::pass::checks::{CheckFinding, CheckReceipt, SCRIPT_MATCH_CHECK};
use crate::pass::se_program::InputDiagnostic;
use crate::workflow::OutcomeReason;
use otohane_render::{
    dialogue_qc::DIALOGUE_GAP_CHECK,
    seam_qc::{COVERED_BY, COVERED_BY_FINGERPRINT, FADE_CHECK},
    voice_build::PROTECTED_FADE_CHECK,
};

fn check_recommendation(key: &str, check_id: &str) -> Recommendation {
    let id = if check_id.is_empty() { key } else { check_id };
    if id == "voice.gap.intra_take_pause_noise" {
        return Recommendation::RepairCandidate;
    }
    if key == "mix.geometry"
        || key == "voice.geometry"
        || key.starts_with("se.")
        || id.starts_with("se.")
    {
        return Recommendation::ProductionDependency;
    }
    if matches!(
        id,
        SCRIPT_MATCH_CHECK
            | otohane_render::cutcheck::ctc_boundary::ID
            | "voice.script_check"
            | DIALOGUE_GAP_CHECK
            | "voice.segment.silent_after_retake"
            | "voice.gap.tail_noise_floor"
            | "mix.saturation"
            | "mix.true_peak"
            | "voice.integrated-retained"
    ) || id.starts_with("voice.seam.")
        || key.starts_with("voice.seam.")
        || key.starts_with(DIALOGUE_GAP_CHECK)
        || key == SCRIPT_MATCH_CHECK
        || key == "voice.script_check"
    {
        return Recommendation::EditorFix;
    }
    Recommendation::Unknown
}

fn reason_recommendation(reason: &OutcomeReason) -> Option<Recommendation> {
    match reason {
        OutcomeReason::Referred(_) => Some(Recommendation::ProducerReview),
        OutcomeReason::EditFinding { blocking: true, .. } => Some(Recommendation::EditorFix),
        OutcomeReason::Review(_)
        | OutcomeReason::EditFinding {
            blocking: false, ..
        } => None,
        _ => Some(Recommendation::ProductionDependency),
    }
}

fn reason_text(reason: &OutcomeReason) -> String {
    match reason {
        OutcomeReason::Referred(referral) => {
            format!("referred:{}", referral.subject_id.as_str())
        }
        other => format!("{other:?}"),
    }
}

fn is_covered_fade_report(
    check: &CheckReceipt,
    finding: &CheckFinding,
    checks: &BTreeMap<String, CheckReceipt>,
) -> bool {
    if check.check_id != FADE_CHECK || check.state != "measured" || finding.severity != "report" {
        return false;
    }
    let Some(cover_id) = check.conditions.get(COVERED_BY) else {
        return false;
    };
    let Some(cover_fingerprint) = check.conditions.get(COVERED_BY_FINGERPRINT) else {
        return false;
    };
    let Some(cover) = checks.get(cover_id) else {
        return false;
    };
    cover.check_id == PROTECTED_FADE_CHECK
        && cover.state == "measured"
        && cover.target == check.target
        && cover.snapshot_sha256 == check.snapshot_sha256
        && cover.timeline_sha256 == check.timeline_sha256
        && cover.pcm_sha256 == check.pcm_sha256
        && cover.findings.iter().any(|protected| {
            protected.severity == "review"
                && protected.id.as_str() == cover_id.as_str()
                && protected.fingerprint.as_str() == cover_fingerprint.as_str()
        })
}

pub(super) fn classify_reasons(
    reasons: &[OutcomeReason],
    diagnostics: &[InputDiagnostic],
    checks: Option<&BTreeMap<String, CheckReceipt>>,
) -> Vec<Finding> {
    let mut findings = Vec::new();
    if let Some(checks) = checks {
        for (key, check) in checks {
            for finding in &check.findings {
                if is_covered_fade_report(check, finding, checks) {
                    continue;
                }
                findings.push(Finding::Check {
                    check: key.clone(),
                    id: Some(finding.id.clone()),
                    fingerprint: Some(finding.fingerprint.clone()),
                    severity: Some(finding.severity.clone()),
                    reason: finding.reason.clone(),
                    recommendation: check_recommendation(key, &check.check_id),
                });
            }
            if check.state == "unmeasured" {
                findings.push(Finding::Check {
                    check: key.clone(),
                    id: None,
                    fingerprint: None,
                    severity: None,
                    reason: check
                        .reason
                        .clone()
                        .unwrap_or_else(|| "measurement_unavailable".into()),
                    recommendation: Recommendation::ProductionDependency,
                });
            }
        }
    }
    for diagnostic in diagnostics {
        findings.push(Finding::Diagnostic {
            code: diagnostic.code.clone(),
            cue_id: diagnostic.cue_id.clone(),
            line: diagnostic.line,
            label: diagnostic.label.clone(),
            reason: diagnostic.reason.clone(),
            recommendation: Recommendation::ProductionDependency,
        });
    }
    for reason in reasons {
        if let (OutcomeReason::RequiredUnmeasured(id), Some(checks)) = (reason, checks) {
            if checks.contains_key(id.as_str()) {
                continue;
            }
        }
        if let Some(recommendation) = reason_recommendation(reason) {
            findings.push(Finding::Build {
                reason: reason_text(reason),
                recommendation,
            });
        }
    }
    findings
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recommendations_separate_editor_fix_from_dependencies() {
        use Recommendation::{EditorFix, ProductionDependency, Unknown};
        for (reason, action) in [
            (OutcomeReason::InvalidInput, Some(ProductionDependency)),
            (
                OutcomeReason::Stop("soundcraft".into()),
                Some(ProductionDependency),
            ),
            (OutcomeReason::Review("r".into()), None),
        ] {
            assert_eq!(reason_recommendation(&reason), action);
        }
        for (key, check, action) in [
            ("voice.geometry", "voice.geometry", ProductionDependency),
            (
                "se.placement.level.cue",
                "se.placement.level",
                ProductionDependency,
            ),
            ("mix.saturation", "mix.saturation", EditorFix),
            ("voice.script_check", "voice.script_check", EditorFix),
            (
                "voice.cutcheck.script-match",
                "voice.cutcheck.script-match",
                EditorFix,
            ),
            (
                "voice.seam.0.join-attenuation",
                "voice.seam.join-attenuation",
                EditorFix,
            ),
            ("voice.dialogue-gap.a.b", "voice.dialogue-gap", EditorFix),
            (
                "voice.gap.digital_zero_hole.0-4800",
                "voice.gap.digital_zero_hole",
                Unknown,
            ),
            (
                "voice.cutcheck.alignment",
                "voice.cutcheck.alignment",
                Unknown,
            ),
        ] {
            assert_eq!(check_recommendation(key, check), action, "{key}");
        }
    }

    fn receipt(key: &str, state: &str) -> CheckReceipt {
        serde_json::from_value(serde_json::json!({
            "check_id":key, "target":"voice", "snapshot_sha256":"a".repeat(64),
            "timeline_sha256":"b".repeat(64), "pcm_sha256":"c".repeat(64),
            "method":{}, "conditions":{}, "required":true, "state":state,
            "reason": (state == "unmeasured").then_some("no_alignment"), "value":null,
            "findings":[{"id":"f1", "fingerprint":"d".repeat(64), "severity":"review", "reason":"observed"}]
        }))
        .unwrap()
    }

    #[test]
    fn unmeasured_checks_and_referrals_classify_apart() {
        let checks = [
            ("voice.geometry", "measured"),
            ("voice.cutcheck.alignment", "unmeasured"),
            ("mix.saturation", "measured"),
        ]
        .map(|(id, state)| (id.to_owned(), receipt(id, state)))
        .into();
        let findings = classify_reasons(
            &[
                OutcomeReason::Referred(crate::workflow::Referral {
                    subject_id: otohane_plan::decisions::Id::parse("finding".into()).unwrap(),
                    reason: "needs a listening judgment".into(),
                    candidates: vec![],
                    recommended: otohane_plan::decisions::Id::parse("keep".into()).unwrap(),
                }),
                OutcomeReason::InvalidInput,
                OutcomeReason::Review("r".into()),
            ],
            &[],
            Some(&checks),
        );
        let pairs: Vec<_> = findings
            .iter()
            .map(|finding| {
                let row = serde_json::to_value(finding).unwrap();
                (row["kind"].clone(), row["recommendation"].clone())
            })
            .collect();
        for (kind, recommendation, present) in [
            ("build", "producer_review", true),
            ("build", "production_dependency", true),
            ("check", "production_dependency", true),
            ("check", "editor_fix", true),
            ("check", "producer_review", false),
        ] {
            assert_eq!(
                pairs.contains(&(kind.into(), recommendation.into())),
                present
            );
        }
        assert_eq!(
            findings
                .iter()
                .filter(|finding| matches!(finding, Finding::Build { .. }))
                .count(),
            2,
            "Review reasons must not duplicate QC findings"
        );
    }

    const FADE: &str = "voice.seam.0.fade-choice";
    const COVER: &str = "voice.seam.0.protected_short_fade";

    fn covered_fade_checks() -> BTreeMap<String, CheckReceipt> {
        let check = |check_id, id: &str, digit: &str, severity: &str| {
            let mut r = receipt(check_id, "measured");
            r.target = "seam:0".into();
            r.findings[0].id = id.into();
            r.findings[0].fingerprint = digit.repeat(64);
            r.findings[0].severity = severity.into();
            r
        };
        let mut fade = check(
            "voice.seam.fade-choice",
            "voice.seam.fade-choice.0",
            "f",
            "report",
        );
        let cover = check("voice.seam.protected_short_fade", COVER, "e", "review");
        fade.conditions
            .insert("review_covered_by".into(), COVER.into());
        fade.conditions.insert(
            "review_covered_by_fingerprint".into(),
            cover.findings[0].fingerprint.clone(),
        );
        [(FADE.into(), fade), (COVER.into(), cover)].into()
    }

    fn check_ids(findings: &[Finding]) -> Vec<String> {
        findings
            .iter()
            .filter_map(|finding| match finding {
                Finding::Check { id, .. } => id.clone(),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn covered_fade_report_is_omitted_from_actionable_findings() {
        let checks = covered_fade_checks();
        let before = serde_json::to_value(&checks).unwrap();
        let findings = classify_reasons(&[], &[], Some(&checks));
        assert_eq!(
            check_ids(&findings),
            vec!["voice.seam.0.protected_short_fade".to_owned()]
        );
        assert_eq!(serde_json::to_value(&checks).unwrap(), before);
    }

    #[test]
    fn ordinary_fade_review_is_displayed() {
        let mut checks = covered_fade_checks();
        checks.remove("voice.seam.0.protected_short_fade");
        let fade = checks.get_mut("voice.seam.0.fade-choice").unwrap();
        fade.findings[0].severity = "review".into();
        let findings = classify_reasons(&[], &[], Some(&checks));
        assert_eq!(
            check_ids(&findings),
            vec!["voice.seam.fade-choice.0".to_owned()]
        );
    }

    #[test]
    fn fade_report_needs_a_matching_cover() {
        type Checks = BTreeMap<String, CheckReceipt>;
        let cases: &[fn(&mut Checks)] = &[
            |checks| checks.get_mut(FADE).unwrap().conditions.clear(),
            |checks| {
                checks.remove(COVER);
            },
            |checks| checks.get_mut(COVER).unwrap().findings[0].fingerprint = "1".repeat(64),
            |checks| checks.get_mut(COVER).unwrap().target = "seam:1".into(),
            |checks| checks.get_mut(COVER).unwrap().pcm_sha256 = "2".repeat(64),
        ];
        for change in cases {
            let mut checks = covered_fade_checks();
            change(&mut checks);
            let findings = classify_reasons(&[], &[], Some(&checks));
            assert!(check_ids(&findings).contains(&"voice.seam.fade-choice.0".to_owned()));
        }
    }

    #[test]
    fn other_report_findings_are_displayed() {
        let mut checks = covered_fade_checks();
        let mut other = receipt("voice.gap.intra_take_pause_noise.0", "measured");
        other.check_id = "voice.gap.intra_take_pause_noise".into();
        other.findings[0].severity = "report".into();
        other.findings[0].id = "voice.gap.intra_take_pause_noise.0".into();
        checks.insert("voice.gap.intra_take_pause_noise.0".into(), other);
        let findings = classify_reasons(&[], &[], Some(&checks));
        assert_eq!(
            check_ids(&findings),
            vec![
                "voice.gap.intra_take_pause_noise.0".to_owned(),
                "voice.seam.0.protected_short_fade".to_owned()
            ]
        );
    }
}
