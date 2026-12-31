use crate::util::{invalid, InvalidResultExt};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

use otohane_io::{
    build_artifacts::BuildId,
    filesystem::publish_file_in,
    script::{LineKind, Script},
};
use otohane_plan::{
    edit_v3::DropProof,
    se::{Playback, SePlacementId},
    snapshot::ContentHash,
};
use otohane_render::program::{LoudnessRatio, SE_LEVEL_CHECK};

use super::{
    acceptance, checks::CheckReceipt, post_build::Inspection, read, se_program,
    work_gain::GainReceipt, ExecutableIdentity,
};
use crate::workflow::{OutcomeReason, Status};

pub(crate) type ClipFrameRanges = std::collections::BTreeMap<String, Vec<[i64; 2]>>;

pub(super) const REPORT_FILE: &str = "build-report.json";
pub(super) const REPORT_DIGEST: &str = "build-report.sha256";
pub(super) const EXECUTABLE_FILE: &str = "executable.json";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BuildReceipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) speakers: Option<super::speaker_build::SpeakerBuild>,
    pub(super) build_id: String,
    pub(super) snapshot_sha256: String,
    pub(super) analysis_id: String,
    pub(super) timeline_sha256: String,
    pub(super) decisions_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) build_settings_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) executable: Option<ExecutableIdentity>,
    pub(super) gain: GainReceipt,
    pub(super) status: Status,
    pub(super) reasons: Vec<OutcomeReason>,
    pub(super) checks: BTreeMap<String, CheckReceipt>,
    pub(super) output_wav_sha256: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) acceptance: Option<acceptance::Recorded>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) se_projection: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) input_diagnostics: Vec<se_program::InputDiagnostic>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) omitted_lines: Vec<otohane_plan::edit_v3::OmittedLineV3>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) edit_clip_ranges: Option<ClipFrameRanges>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) drop_proofs: BTreeMap<String, DropProof>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) acceptance_inspection: Option<Inspection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) report_sha256: Option<String>,
}

pub(super) fn restore_report(path: &Path, expected: &[u8]) -> io::Result<Vec<u8>> {
    let seal = read(&path.join(REPORT_DIGEST))?;
    let evidence_differs =
        || invalid("published report digest differs from newly measured evidence");
    let file = path.join(REPORT_FILE);
    let verify_existing = |current: &[u8]| {
        let mut existing = verify_report(current, &seal)?;
        let mut new: BuildReceipt = serde_json::from_slice(expected).or_invalid()?;
        existing.acceptance = None;
        existing.executable = None;
        new.acceptance = None;
        new.executable = None;
        new.report_sha256 = None;
        if serde_json::to_value(&existing).or_invalid()?
            != serde_json::to_value(&new).or_invalid()?
        {
            return Err(evidence_differs());
        }
        Ok(())
    };
    match read(&file) {
        Ok(current) => {
            verify_existing(&current)?;
            return Ok(seal);
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error),
    }
    let restored;
    let bytes = if seal == ContentHash::of(expected).to_hex().as_bytes() {
        expected
    } else {
        let executable = match read(&path.join(EXECUTABLE_FILE)) {
            Ok(bytes) => serde_json::from_slice(&bytes).or_invalid()?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(evidence_differs());
            }
            Err(error) => return Err(error),
        };
        let mut report: BuildReceipt = serde_json::from_slice(expected).or_invalid()?;
        report.executable = Some(executable);
        restored = serde_json::to_vec_pretty(&report).or_invalid()?;
        if seal != ContentHash::of(&restored).to_hex().as_bytes() {
            return Err(evidence_differs());
        }
        &restored
    };
    let parent = path
        .parent()
        .ok_or_else(|| invalid("build has no project directory"))?;
    match publish_file_in(&file, parent, |file| file.write_all(bytes)) {
        Ok(()) => Ok(seal),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            verify_existing(&read(&file)?)?;
            Ok(seal)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn verify_report(bytes: &[u8], seal: &[u8]) -> io::Result<BuildReceipt> {
    let mut report: BuildReceipt =
        serde_json::from_slice(bytes).map_err(|error| report_integrity(error.to_string()))?;
    let report_sha256 = report.report_sha256.take();
    match (&report.acceptance, &report_sha256) {
        (None, None) => (),
        (Some(_), Some(expected)) if report_digest(&report)? == *expected => (),
        _ => return Err(report_integrity("updated verdict does not match its seal")),
    }
    let acceptance = report.acceptance.take();
    let measured_sha256 = if let Some(accepted) = &acceptance {
        if report.status != accepted.verdict.status || report.reasons != accepted.verdict.reasons {
            return Err(report_integrity(
                "stored acceptance disagrees with the report verdict",
            ));
        }
        report.status = accepted.measured_status;
        report.reasons.clone_from(&accepted.measured_reasons);
        report_digest(&report)?
    } else {
        ContentHash::of(bytes).to_hex()
    };
    if measured_sha256.as_bytes() != seal {
        return Err(report_integrity(
            "original measurements do not match their seal",
        ));
    }
    report.acceptance = acceptance;
    Ok(report)
}

pub(super) fn report_digest(report: &BuildReceipt) -> io::Result<String> {
    Ok(ContentHash::of(serde_json::to_vec_pretty(report).or_invalid()?).to_hex())
}

pub(super) struct VerifiedReport {
    pub build: BuildId,
    pub mix_sha256: ContentHash,
    pub receipt: BuildReceipt,
    pub seal: ContentHash,
}

impl VerifiedReport {
    pub fn read(path: &Path) -> io::Result<Self> {
        let dir = path
            .parent()
            .ok_or_else(|| invalid("build-report has no parent"))?;
        let seal = read(&dir.join(REPORT_DIGEST))?;
        let receipt = verify_report(&read(path)?, &seal)?;
        let measured = std::str::from_utf8(&seal)
            .or_invalid()
            .and_then(|seal| ContentHash::parse_hex(seal).or_invalid())?;
        let build = BuildId::parse_hex(&receipt.build_id)?;
        if dir.file_name().and_then(|name| name.to_str()) != Some(build.to_hex().as_str()) {
            return Err(invalid("build report does not match its directory"));
        }
        let sha = receipt
            .output_wav_sha256
            .get("mix")
            .ok_or_else(|| invalid("build report has no mix SHA"))?;
        Ok(Self {
            build,
            mix_sha256: ContentHash::parse_hex(sha).or_invalid()?,
            receipt,
            seal: measured,
        })
    }
}

pub(crate) struct ProbeBuild {
    pub id: BuildId,
    pub analysis_id: ContentHash,
    pub mix_sha256: ContentHash,
    pub timeline_sha256: ContentHash,
    pub snapshot_sha256: ContentHash,
    pub decisions_sha256: ContentHash,
    pub measured_status: Status,
    pub voice_median_lufs: f64,
    pub common_gain_db: f64,
    pub se_levels: BTreeMap<String, serde_json::Value>,
}

pub(crate) fn probe_build(path: &Path) -> io::Result<ProbeBuild> {
    ProbeBuild::try_from(&VerifiedReport::read(path)?)
}

pub(crate) fn mix_inputs(path: &Path) -> io::Result<(ProbeBuild, [String; 2])> {
    if path.file_name().and_then(|s| s.to_str()) != Some(REPORT_FILE) {
        return Err(invalid("mix requires a published build-report.json"));
    }
    let verified = VerifiedReport::read(path)?;
    let build = ProbeBuild::try_from(&verified)?;
    let report = verified.receipt;
    let stem = |bus| {
        report
            .output_wav_sha256
            .get(bus)
            .cloned()
            .ok_or_else(|| invalid(format!("build report has no {bus} SHA")))
    };
    Ok((build, [stem("voice")?, stem("se")?]))
}

impl TryFrom<&VerifiedReport> for ProbeBuild {
    type Error = io::Error;
    fn try_from(verified: &VerifiedReport) -> io::Result<Self> {
        let report = &verified.receipt;
        let se_levels = se_levels(report)
            .map(|(id, value)| (id.to_owned(), value.clone()))
            .collect();
        Ok(Self {
            id: verified.build,
            analysis_id: ContentHash::parse_hex(&report.analysis_id).or_invalid()?,
            mix_sha256: verified.mix_sha256,
            timeline_sha256: ContentHash::parse_hex(&report.timeline_sha256).or_invalid()?,
            snapshot_sha256: ContentHash::parse_hex(&report.snapshot_sha256).or_invalid()?,
            decisions_sha256: ContentHash::parse_hex(&report.decisions_sha256).or_invalid()?,
            measured_status: report
                .acceptance
                .as_ref()
                .map_or(report.status, |accepted| accepted.verdict.status),
            voice_median_lufs: report.gain.median_lufs,
            common_gain_db: report.gain.common_gain_db,
            se_levels,
        })
    }
}

pub(super) fn se_placement_checks(
    report: &BuildReceipt,
) -> impl Iterator<Item = (&str, &CheckReceipt)> {
    report.checks.values().filter_map(move |check| {
        if check.check_id == SE_LEVEL_CHECK
            && check.snapshot_sha256 == report.snapshot_sha256
            && check.timeline_sha256 == report.timeline_sha256
        {
            Some((check.target.strip_prefix("se:")?, check))
        } else {
            None
        }
    })
}

fn se_levels(report: &BuildReceipt) -> impl Iterator<Item = (&str, &serde_json::Value)> {
    se_placement_checks(report).filter_map(|(id, check)| {
        if check.state == super::checks::CheckState::Measured {
            Some((id, check.value.as_ref()?))
        } else {
            None
        }
    })
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct PublishedSeRatios {
    pub with_voice: Option<LoudnessRatio>,
    pub without_voice: Option<LoudnessRatio>,
    pub local_voice_diff_lu: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct PublishedSeLevel {
    pub track: String,
    pub placement_id: String,
    pub playback: Playback,
    pub asset_id: String,
    pub label: Option<String>,
    #[serde(flatten)]
    pub ratios: PublishedSeRatios,
}

pub(crate) fn published_se_levels(
    directory: &Path,
    track: &str,
    script: &Script,
) -> io::Result<Vec<PublishedSeLevel>> {
    let report = VerifiedReport::read(&directory.join(REPORT_FILE))?.receipt;
    let mut levels: BTreeMap<_, _> = se_levels(&report).collect();
    if levels.is_empty() {
        return Ok(vec![]);
    }
    #[derive(Deserialize)]
    struct Timeline {
        se: Vec<Placement>,
    }
    #[derive(Deserialize)]
    struct Placement {
        id: String,
        asset_id: String,
        playback: Playback,
    }
    let timeline = read(&directory.join("timeline.json"))?;
    if ContentHash::of(&timeline).to_hex() != report.timeline_sha256 {
        return Err(report_integrity(
            "SE timeline does not match the build report",
        ));
    }
    let timeline: Timeline = serde_json::from_slice(&timeline).or_invalid()?;
    let labels: BTreeMap<_, _> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Se { label, .. } => Some((line.id.as_str(), label)),
            _ => None,
        })
        .collect();
    timeline
        .se
        .into_iter()
        .filter_map(|placement| {
            let ratios = levels.remove(placement.id.as_str())?;
            let label = SePlacementId::cue_and_layer(&placement.id)
                .and_then(|(cue, _)| labels.get(cue).map(|&label| label.clone()));
            Some(
                PublishedSeRatios::deserialize(ratios).map(|ratios| PublishedSeLevel {
                    track: track.into(),
                    placement_id: placement.id,
                    playback: placement.playback,
                    asset_id: placement.asset_id,
                    label,
                    ratios,
                }),
            )
        })
        .collect::<Result<_, _>>()
        .or_invalid()
}

pub(super) fn report_integrity(reason: impl std::fmt::Display) -> io::Error {
    invalid(format!(
        "{reason}. Move build-report.json out of the build directory, run build with the same arguments to restore it, then run check with --edit and the current edit ledger."
    ))
}
