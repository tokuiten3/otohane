use super::invalid;
use crate::pass::{digest, read, ProbeBuild};
use crate::workflow::Status;
use otohane_io::build_artifacts::BuildId;
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, io, path::Path};
pub(super) const REPORT: &str = "voice-draft.json";

#[derive(Serialize, Deserialize)]
pub(super) struct Receipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub artifact_contract: Option<String>,
    pub project: String,
    pub script_sha256: String,
    pub timeline_sha256: String,
    pub snapshot_sha256: String,
    pub analysis_id: String,
    pub decisions_sha256: String,
    pub mix_sha256: String,
    pub common_gain_db: f64,
    pub gains: BTreeMap<String, serde_json::Value>,
}

pub(super) fn read_report(path: &Path, project: &str) -> io::Result<ProbeBuild> {
    if path.file_name().and_then(|s| s.to_str()) != Some(REPORT) {
        return crate::pass::probe_build(path);
    }
    let bytes = read(path)?;
    let identity = digest(&bytes)?.to_hex();
    if path
        .parent()
        .and_then(Path::file_name)
        .and_then(|s| s.to_str())
        != Some(identity.as_str())
    {
        return Err(invalid("draft receipt digest differs from bundle identity"));
    }
    let r: Receipt = serde_json::from_slice(&bytes).map_err(invalid)?;
    if r.project != project {
        return Err(invalid("foreign draft project"));
    }
    let hash = |s: &str| ContentHash::parse_hex(s).map_err(invalid);
    Ok(ProbeBuild {
        id: BuildId::parse_hex(&identity)?,
        analysis_id: hash(&r.analysis_id)?,
        decisions_sha256: hash(&r.decisions_sha256)?,
        snapshot_sha256: hash(&r.snapshot_sha256)?,
        timeline_sha256: hash(&r.timeline_sha256)?,
        mix_sha256: hash(&r.mix_sha256)?,
        measured_status: Status::Incomplete,
        se_levels: BTreeMap::new(),
    })
}

pub(super) fn verify_bundle(bundle: &Path, project: &str, expected: &[u8]) -> io::Result<()> {
    let receipt = bundle.join(REPORT);
    let report = read_report(&receipt, project)?;
    if read(&receipt)? != expected
        || otohane_io::snapshot::hash_path(&bundle.join("timeline.json"))? != report.timeline_sha256
        || otohane_io::snapshot::hash_path(&bundle.join("mix.wav"))? != report.mix_sha256
    {
        return Err(invalid("voice draft bundle differs from its receipt"));
    }
    otohane_io::timeline_v3::Timeline::decode(&read(&bundle.join("timeline.json"))?)?;
    Ok(())
}
