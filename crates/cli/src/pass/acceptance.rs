use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::BTreeSet,
    io::{self, Read, Write},
    path::Path,
};

use otohane_io::filesystem::{open_source, replace_file};
use otohane_plan::decisions::{DecisionError, FindingInput, FindingRegistry, Id};
use otohane_plan::edit::TrackDecisions;
use otohane_plan::edit_v3::{AcceptedFindingV3, EditLedgerV3};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    build_report::{
        report_digest, report_integrity, verify_report, BuildReceipt, REPORT_DIGEST, REPORT_FILE,
    },
    read, OutcomeReason, Status,
};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Verdict {
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
    answers: Vec<Value>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Recorded {
    pub measured_status: Status,
    pub measured_reasons: Vec<OutcomeReason>,
    pub verdict: Verdict,
}

pub(super) fn needs_update(
    ledger: &EditLedgerV3,
    decisions: Option<&TrackDecisions>,
    report: &BuildReceipt,
) -> bool {
    !ledger.accepted_findings().is_empty()
        || decisions.is_some_and(|decisions| !decisions.accepted_findings.is_empty())
        || report.acceptance.is_some()
}

pub(super) fn settle(
    path: &Path,
    ledger: &EditLedgerV3,
    decisions: Option<&TrackDecisions>,
    report: &BuildReceipt,
    seal: &[u8],
    update: bool,
) -> Result<(Status, Vec<OutcomeReason>), super::VoicePassError> {
    use super::VoicePassError;
    let verdict = evaluate(ledger, decisions, report)?;
    if update {
        publish(path, verdict.as_ref(), seal).map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => VoicePassError::InvalidReport(error),
            _ => VoicePassError::Publication(error),
        })?;
    }
    match verdict {
        Some(verdict)
            if update
                || report
                    .acceptance
                    .as_ref()
                    .is_some_and(|saved| saved.verdict == verdict) =>
        {
            Ok((verdict.status, verdict.reasons))
        }
        _ => Ok((report.status, report.reasons.clone())),
    }
}

pub(super) fn evaluate(
    ledger: &EditLedgerV3,
    decisions: Option<&TrackDecisions>,
    report: &BuildReceipt,
) -> Result<Option<Verdict>, DecisionError> {
    let mut combined: Vec<AcceptedFindingV3> = ledger.accepted_findings().to_vec();
    if let Some(decisions) = decisions {
        for item in &decisions.accepted_findings {
            let finding_id = Id::parse(item.finding_id.clone())?;

            if let Some(existing) = combined.iter().find(|entry| entry.finding_id == finding_id) {
                if existing.fingerprint != item.fingerprint {
                    return Err(DecisionError::Invalid(
                        "conflicting accepted finding fingerprints",
                    ));
                }
                continue;
            }
            combined.push(AcceptedFindingV3 {
                finding_id,
                fingerprint: item.fingerprint.clone(),
                reason: item.reason.clone(),
            });
        }
    }
    if combined.is_empty() {
        return Ok(None);
    }
    let registry = report
        .checks
        .values()
        .flat_map(|check| &check.findings)
        .map(|finding| {
            let super::checks::PublishedSeverity::Known(severity) = &finding.severity else {
                return Err(DecisionError::Invalid("unknown published finding severity"));
            };
            Ok(FindingInput {
                id: finding.id.clone(),
                fingerprint: finding.fingerprint.clone(),
                severity: *severity,
            })
        })
        .collect::<Result<_, DecisionError>>()?;
    let (accepted, answers) = evaluate_findings(registry, combined.iter())?;
    let reasons: Vec<_> = report
        .reasons
        .iter()
        .filter(|reason| match reason {
            OutcomeReason::Review(id) => !accepted.contains(id.as_str()),
            OutcomeReason::Referred(referral) => !accepted.contains(referral.subject_id.as_str()),
            _ => true,
        })
        .cloned()
        .collect();
    let status = if reasons
        .iter()
        .any(|reason| matches!(reason, OutcomeReason::Referred(_)))
    {
        Status::WaitingForUser
    } else if reasons.iter().all(OutcomeReason::is_advisory) {
        Status::Complete
    } else {
        Status::Incomplete
    };
    Ok(Some(Verdict {
        status,
        reasons,
        answers,
    }))
}

fn evaluate_findings<'a>(
    registry: Vec<FindingInput>,
    findings: impl Iterator<Item = &'a AcceptedFindingV3>,
) -> Result<(BTreeSet<String>, Vec<Value>), DecisionError> {
    let registry = FindingRegistry::parse(registry)?;
    let mut findings: Vec<_> = findings.collect();
    findings.sort_by_key(|finding| &finding.finding_id);
    let mut accepted = BTreeSet::new();
    let mut answers = Vec::new();
    for finding in findings {
        registry.validate_acceptance(&finding.finding_id, &finding.fingerprint)?;
        accepted.insert(finding.finding_id.as_str().to_owned());
        answers.push(
            serde_json::to_value(finding)
                .map_err(|_| DecisionError::Invalid("failed to encode accepted finding"))?,
        );
    }
    Ok((accepted, answers))
}

pub(super) fn verify_saved(report: &BuildReceipt, ledger: &EditLedgerV3) -> io::Result<()> {
    let Some(saved) = &report.acceptance else {
        return Ok(());
    };
    let findings = saved
        .verdict
        .answers
        .iter()
        .cloned()
        .map(|answer| serde_json::from_value::<AcceptedFindingV3>(answer).map_err(report_integrity))
        .collect::<io::Result<_>>()?;
    let authorization = ledger
        .clone()
        .with_accepted_findings(findings)
        .map_err(report_integrity)?;
    let calculated = evaluate(&authorization, None, report).map_err(report_integrity)?;
    if calculated.as_ref() != Some(&saved.verdict) {
        return Err(report_integrity(
            "stored verdict does not follow from the accepted findings",
        ));
    }
    Ok(())
}

pub(super) fn publish(
    path: &Path,
    verdict: Option<&Verdict>,
    expected_seal: &[u8],
) -> io::Result<()> {
    let mut seal = open_source(&path.join(REPORT_DIGEST))?;
    seal.lock()?;
    let mut sealed = Vec::new();
    seal.read_to_end(&mut sealed)?;
    if sealed != expected_seal {
        return Err(report_integrity("measurement seal changed during check"));
    }
    let report_path = path.join(REPORT_FILE);
    let mut report = verify_report(&read(&report_path)?, &sealed)?;
    if report.acceptance.as_ref().map(|previous| &previous.verdict) == verdict {
        return Ok(());
    }
    report.acceptance = verdict.map(|verdict| Recorded {
        measured_status: report.status,
        measured_reasons: std::mem::replace(&mut report.reasons, verdict.reasons.clone()),
        verdict: verdict.clone(),
    });
    if let Some(verdict) = verdict {
        report.status = verdict.status;
        report.report_sha256 = Some(report_digest(&report)?);
    }
    let parent = path
        .parent()
        .ok_or_else(|| invalid("build has no project directory"))?;
    replace_file(&report_path, parent, |file| {
        file.write_all(&serde_json::to_vec_pretty(&report).or_invalid()?)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{pass::build_report::VerifiedReport, workflow::OutcomeReason};
    use otohane_plan::snapshot::ContentHash;
    use serde_json::{json, Value};

    const FADE: &str = "voice.seam.fade-choice.0";
    const PROTECTED: &str = "voice.seam.0.protected_short_fade";
    const FADE_FINGERPRINT: &str = "ab";
    const PROTECTED_FINGERPRINT: &str = "cd";

    fn receipt(check_id: &str, id: &str, severity: &str, fingerprint: &str) -> Value {
        json!({
            "check_id": check_id,
            "target": "seam:0",
            "snapshot_sha256": "11".repeat(32),
            "timeline_sha256": "22".repeat(32),
            "pcm_sha256": "33".repeat(32),
            "method": {},
            "required": false,
            "conditions": {},
            "state": "measured",
            "reason": null,
            "value": null,
            "findings": [{
                "id": id,
                "fingerprint": fingerprint.repeat(32),
                "severity": severity,
                "reason": "a protected boundary uses a short fade",
            }],
        })
    }

    fn report() -> BuildReceipt {
        serde_json::from_value(json!({
            "build_id": "44".repeat(32),
            "snapshot_sha256": "11".repeat(32),
            "analysis_id": "55".repeat(32),
            "timeline_sha256": "22".repeat(32),
            "decisions_sha256": "66".repeat(32),
            "gain": {"median_lufs": -14.0, "common_gain_db": 0.0, "tracks": {}},
            "status": "incomplete",
            "reasons": [{"kind": "review", "detail": PROTECTED}],
            "checks": {
                "voice.seam.0.fade-choice": receipt(
                    "voice.seam.fade-choice", FADE, "report", FADE_FINGERPRINT
                ),
                "voice.seam.0.protected_short_fade": receipt(
                    "voice.seam.protected_short_fade", PROTECTED, "review", PROTECTED_FINGERPRINT
                ),
            },
            "output_wav_sha256": {"mix": "77".repeat(32)},
        }))
        .unwrap()
    }

    fn ledger(accepted: &[(&str, &str)]) -> EditLedgerV3 {
        let sha = "11".repeat(32);
        let mint = format!("mint:{sha}:30");
        let mut document = json!({
            "schema": "otohane.edit.v3",
            "work_id": "work",
            "track_id": "Tr1",
            "source": {
                "source_id": "voice", "sha256": sha,
                "clock_id": 17, "sample_rate": 48000, "frame_count": 100,
            },
            "boundaries": [
                {"id": "source-start", "frame": 0, "origin": "source_edge"},
                {"id": "source-end", "frame": 100, "origin": "source_edge"},
                {"id": mint, "frame": 30, "origin": "minted"},
            ],
            "segments": [
                {"id": "spoken", "start": "source-start", "end": mint, "kind": "use"},
                {"id": "rest", "start": mint, "end": "source-end", "kind": "use"},
            ],
            "se_anchors": [],
        });
        document["accepted_findings"] = json!(accepted
            .iter()
            .map(|(id, fingerprint)| json!({
                "finding_id": id,
                "fingerprint": fingerprint.repeat(32),
                "reason": "合成音の指摘を受領",
            }))
            .collect::<Vec<_>>());
        otohane_io::edit_v3::decode_edit_v3(&document.to_string()).unwrap()
    }

    #[test]
    fn a_saved_referral_still_waits_after_an_unrelated_acceptance() {
        let mut report = report();
        let referral = OutcomeReason::Referred(crate::workflow::Referral {
            subject_id: Id::parse("another-review".into()).unwrap(),
            reason: "Choose a take".into(),
            candidates: vec![crate::workflow::ReferralCandidate {
                id: Id::parse("keep".into()).unwrap(),
                description: "Keep this take".into(),
            }],
            recommended: Id::parse("keep".into()).unwrap(),
        });
        report.reasons.push(referral.clone());
        let verdict = evaluate(
            &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
            None,
            &report,
        )
        .unwrap()
        .unwrap();
        assert_eq!(verdict.status, Status::WaitingForUser);
        assert_eq!(verdict.status.exit_code(), 3);
        assert_eq!(verdict.reasons, vec![referral]);
    }

    #[test]
    fn unknown_receipt_words_survive_decoding_until_validation() {
        let mut doc = serde_json::to_value(report()).unwrap();
        let check = &mut doc["checks"]["voice.seam.0.fade-choice"];
        check["state"] = json!("other_state");
        check["findings"][0]["severity"] = json!("other_severity");
        let report: BuildReceipt = serde_json::from_value(doc.clone()).unwrap();
        assert_eq!(serde_json::to_value(&report).unwrap(), doc);
        assert!(matches!(
            evaluate(
                &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
                None,
                &report
            ),
            Err(DecisionError::Invalid("unknown published finding severity"))
        ));
    }

    #[test]
    fn protected_fade_requires_only_one_acceptance() {
        let verdict = evaluate(
            &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
            None,
            &report(),
        )
        .unwrap()
        .unwrap();
        assert!(verdict.reasons.is_empty());
        assert_eq!(verdict.status, Status::Complete);
    }

    #[test]
    fn acceptance_requires_the_current_review_id_and_fingerprint() {
        for finding in [(FADE, FADE_FINGERPRINT), (FADE, "12"), (PROTECTED, "12")] {
            let error = evaluate(&ledger(&[finding]), None, &report()).unwrap_err();
            assert!(format!("{error:?}").contains("accept requires exact review finding"));
        }
    }

    #[test]
    fn protected_acceptance_does_not_clear_another_review() {
        let mut receipt = report();
        receipt
            .reasons
            .push(OutcomeReason::Review("voice.seam.1.other".into()));
        let verdict = evaluate(
            &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
            None,
            &receipt,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            verdict.reasons,
            vec![OutcomeReason::Review("voice.seam.1.other".into())]
        );
        assert_eq!(verdict.status, Status::Incomplete);
    }

    #[test]
    fn protected_acceptance_preserves_unmeasured_and_stop() {
        let mut receipt = report();
        receipt
            .reasons
            .push(OutcomeReason::Stop("mix.true_peak".into()));
        receipt
            .reasons
            .push(OutcomeReason::RequiredUnmeasured("voice.geometry".into()));
        let verdict = evaluate(
            &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
            None,
            &receipt,
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            verdict.reasons,
            vec![
                OutcomeReason::Stop("mix.true_peak".into()),
                OutcomeReason::RequiredUnmeasured("voice.geometry".into()),
            ]
        );
        assert_eq!(verdict.status, Status::Incomplete);
    }

    #[test]
    fn decisions_accepted_findings_resolve_verdict_without_touching_ledger() {
        let base_ledger = ledger(&[]);
        let mut decisions = TrackDecisions::default();
        decisions
            .accepted_findings
            .push(otohane_plan::edit::FindingAcceptance {
                finding_id: PROTECTED.into(),
                fingerprint: PROTECTED_FINGERPRINT.repeat(32),
                reason: "reviewed via decisions file".into(),
            });
        let verdict = evaluate(&base_ledger, Some(&decisions), &report())
            .unwrap()
            .unwrap();
        assert!(verdict.reasons.is_empty());
        assert_eq!(verdict.status, Status::Complete);

        let mut bad = TrackDecisions::default();
        bad.accepted_findings
            .push(otohane_plan::edit::FindingAcceptance {
                finding_id: PROTECTED.into(),
                fingerprint: "00".repeat(32),
                reason: "wrong fingerprint".into(),
            });
        assert!(evaluate(&base_ledger, Some(&bad), &report()).is_err());
    }

    #[test]
    fn the_measurement_seal_survives_an_acceptance_update() {
        let directory = tempfile::tempdir().unwrap();
        let receipt = report();
        let build = directory.path().join(&receipt.build_id);
        std::fs::create_dir(&build).unwrap();
        let path = build.join(REPORT_FILE);
        let bytes = serde_json::to_vec_pretty(&receipt).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        let seal = ContentHash::of(&bytes);
        std::fs::write(build.join(REPORT_DIGEST), seal.to_hex()).unwrap();
        assert_eq!(VerifiedReport::read(&path).unwrap().seal, seal);

        let verdict = evaluate(
            &ledger(&[(PROTECTED, PROTECTED_FINGERPRINT)]),
            None,
            &receipt,
        )
        .unwrap();
        publish(&build, verdict.as_ref(), seal.to_hex().as_bytes()).unwrap();
        assert_ne!(ContentHash::of(std::fs::read(&path).unwrap()), seal);
        assert_eq!(VerifiedReport::read(&path).unwrap().seal, seal);
    }
}
