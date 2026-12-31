use std::{
    io,
    path::{Path, PathBuf},
};

use otohane_io::work::{gain_reference_path, load_gain_reference, save_gain_reference};
use otohane_plan::edit::GainReference;

use super::VoicePassError;
use crate::util::invalid;

pub(crate) fn require_target(
    target_lufs: Option<f64>,
    frozen: Option<&GainReference>,
) -> io::Result<()> {
    match (target_lufs, frozen) {
        (None, Some(_)) => Err(invalid(
            "editing.voice.target_lufs was removed while frozen gain-reference.json exists",
        )),
        (Some(target), Some(frozen)) if !frozen.targets(target) => Err(invalid(format!(
            "editing.voice.target_lufs ({target}) differs from frozen gain-reference.json ({})",
            frozen.output_lufs
        ))),
        _ => Ok(()),
    }
}

pub(crate) fn is_current(target_lufs: Option<f64>, frozen: Option<&GainReference>) -> bool {
    match (target_lufs, frozen) {
        (None, None) => true,
        (Some(target), Some(frozen)) => frozen.targets(target),
        _ => false,
    }
}

pub(crate) fn staged_path(staging: &Path, project_id: &str) -> PathBuf {
    staging.join(format!("gain-reference-{project_id}.json"))
}

pub(crate) fn stage(
    staging: &Path,
    project_id: &str,
    reference: &GainReference,
) -> Result<(), VoicePassError> {
    save_gain_reference(&staged_path(staging, project_id), reference)
        .map_err(VoicePassError::Publication)
}

pub(super) fn stage_or_persist(
    staging: Option<&Path>,
    output: &Path,
    project_id: &str,
    reference: &GainReference,
) -> Result<(), VoicePassError> {
    match staging {
        Some(staging) => stage(staging, project_id, reference),
        None => persist(&gain_reference_path(output), reference),
    }
}

pub(crate) fn persist(path: &Path, reference: &GainReference) -> Result<(), VoicePassError> {
    match save_gain_reference(path, reference) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = load_gain_reference(path)?
                .ok_or_else(|| invalid("gain-reference.json disappeared after conflict"))?;
            if existing == *reference {
                Ok(())
            } else {
                Err(VoicePassError::gain_stop(invalid(format!(
                    "gain-reference.json drifted concurrently (existing: {existing:?}, rendered: {reference:?})"
                ))))
            }
        }
        Err(error) => Err(VoicePassError::Publication(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workflow::{OutcomeReason, Status};

    #[test]
    fn frozen_reference_must_match_the_configured_target() {
        let frozen = GainReference::new(-26.0, -23.0, -1.0).unwrap();
        for (target, frozen, usable, current) in [
            (None, None, true, true),
            (Some(-23.0), None, true, false),
            (Some(-23.0), Some(&frozen), true, true),
            (Some(-22.0), Some(&frozen), false, false),
            (None, Some(&frozen), false, false),
        ] {
            assert_eq!(require_target(target, frozen).is_ok(), usable);
            assert_eq!(is_current(target, frozen), current);
        }
    }

    #[test]
    fn persist_allows_identical_race_and_stops_on_drift() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".otohane/gain-reference.json");
        let first = GainReference::new(-26.0, -23.0, -1.0).unwrap();
        let drifted = GainReference::new(-25.0, -23.0, -1.0).unwrap();

        persist(&path, &first).unwrap();
        persist(&path, &first).unwrap();

        let err = persist(&path, &drifted).unwrap_err();
        assert_eq!(err.status(), Status::Incomplete);
        assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
    }
}
