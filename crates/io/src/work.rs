mod config;
pub use config::{profile, ProbeTrack};
mod markers;
mod paths;
mod prepare;

pub(crate) use config::hash_analysis_config_for_track;
use config::RawWorkV1;
pub use paths::expand_track_path;
pub use prepare::{PreparationContext, PrepareOptions, PreparedTrack};

use otohane_foundation::config::{
    CastMember, ConfigProvenance, ResolvedSettings, StageHashes, STATE_DIR,
};
use otohane_plan::{
    edit::{GainReference, TrackDecisions, DECISIONS_SCHEMA_VERSION},
    se::{GainDb, Pan, SePlacementId},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PauseBoundsConfig {
    pub min_s: f64,
    pub max_s: f64,
}
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ContinuousSeOnset {
    #[default]
    AllowUnmasked,
    RequireVoiceOverlap,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Edit,
    Delivery,
}
#[derive(Debug, Clone)]
pub struct AudioPaths {
    pub recording_session: String,
    pub reference_lufs: Option<f64>,
    pub edit: PathBuf,
    pub delivery: Option<PathBuf>,
    pub processed: Option<PathBuf>,
    pub marker: Option<PathBuf>,
}
impl AudioPaths {
    fn roles(&self) -> impl Iterator<Item = (&'static str, &Path)> {
        [
            ("edit", Some(self.edit.as_path())),
            ("delivery", self.delivery.as_deref()),
            ("processed", self.processed.as_deref()),
            ("marker", self.marker.as_deref()),
        ]
        .into_iter()
        .filter_map(|(role, path)| Some((role, path?)))
    }
}

#[derive(Debug, Clone)]
pub struct Track {
    pub name: String,
    pub project_id: String,
    pub script: PathBuf,
    pub audio: AudioPaths,
    pub voices: BTreeMap<String, AudioPaths>,
    pub speaker: Option<String>,
    se_gain_adjustments: BTreeMap<SePlacementId, GainDb>,
    se_label_gain_adjustments: BTreeMap<String, GainDb>,
    pub overlay_gain_db: f64,
}
impl Track {
    pub fn audio_bindings(&self) -> impl Iterator<Item = (Option<&String>, &AudioPaths)> {
        self.voices
            .iter()
            .map(|(speaker, audio)| (Some(speaker), audio))
            .chain(self.voices.is_empty().then_some((None, &self.audio)))
    }

    pub fn voice_lanes(&self) -> impl Iterator<Item = (&str, Self)> {
        self.voices.iter().map(|(speaker, audio)| {
            let mut lane = self.clone();
            lane.speaker = Some(speaker.clone());
            lane.audio = audio.clone();
            lane.project_id = format!("{}:voice:{speaker}", self.project_id);
            (speaker.as_str(), lane)
        })
    }

    pub fn lanes(&self) -> Vec<Self> {
        if self.voices.is_empty() {
            return vec![self.clone()];
        }
        self.voice_lanes().map(|(_, lane)| lane).collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReferenceKind {
    AlternateTake,
    OtherScene,
}

#[derive(Debug, Clone)]
pub struct ReferenceAudio {
    pub id: String,
    pub audio: PathBuf,
    pub note: Option<String>,
    pub kind: Option<ReferenceKind>,
    pub track: Option<String>,
}

#[derive(Debug, Clone)]
enum WorkMode {
    Edit(Box<RawWorkV1>),
    Final,
}

#[derive(Debug, Clone)]
pub struct Work {
    pub project: std::sync::Arc<otohane_foundation::config::ProjectConfig>,
    mode: WorkMode,
    pub work_id: String,
    pub config: PathBuf,
    pub config_sha256: String,
    config_file_sha256: ContentHash,
    pub output: PathBuf,
    pub tracks: Vec<Track>,
    pub references: Vec<ReferenceAudio>,
    pub mute: Vec<Role>,
    pub se_labels: Option<PathBuf>,
    pub continuous_se_onset: ContinuousSeOnset,
    pub(crate) marker_detection: Option<crate::observations::MarkerSettings>,
    pub resolved_settings: ResolvedSettings,
    pub provenance: ConfigProvenance,
    pub stage_hashes: StageHashes,
    pub cast: BTreeMap<String, CastMember>,
    pub se_libraries: Vec<PathBuf>,
    work_root: PathBuf,
}

impl Work {
    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn pause_bounds(&self) -> Option<PauseBoundsConfig> {
        let pause = self.resolved_settings.editing.pause;
        Some(PauseBoundsConfig {
            min_s: pause.min_s?,
            max_s: pause.max_s?,
        })
    }

    pub fn cast(&self) -> Option<&BTreeMap<String, CastMember>> {
        (!self.cast.is_empty()).then_some(&self.cast)
    }

    pub fn state_dir_name(&self) -> &'static str {
        STATE_DIR
    }

    pub fn gain_reference_path(&self) -> PathBuf {
        gain_reference_path(&self.output)
    }

    /// Tracks whose voices share one gain with `selected`.
    pub fn voice_gain_scope<'t>(&'t self, selected: &'t Track) -> Vec<&'t Track> {
        if self.resolved_settings.editing.voice.target_lufs.is_some() {
            return vec![selected];
        }
        self.tracks
            .iter()
            .filter(|track| !track.voices.is_empty())
            .collect()
    }

    pub fn decisions_path(&self, track_name: &str) -> PathBuf {
        decisions_path(&self.work_root, track_name)
    }

    pub fn load_track_decisions(&self, track_name: &str) -> io::Result<Option<TrackDecisions>> {
        load_track_decisions(&self.work_root, track_name)
    }

    pub fn save_track_decisions(
        &self,
        track_name: &str,
        decisions: &TrackDecisions,
    ) -> io::Result<()> {
        save_track_decisions(&self.work_root, track_name, decisions)
    }

    pub fn load_gain_reference(&self) -> io::Result<Option<GainReference>> {
        load_gain_reference(&self.gain_reference_path())
    }

    pub fn save_gain_reference(&self, reference: &GainReference) -> io::Result<()> {
        save_gain_reference(&self.gain_reference_path(), reference)
    }
}

fn check_non_symlink_dir(path: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) => {
            if otohane_foundation::platform::link(&metadata) {
                return Err(crate::invalid(format!(
                    "directory path must not be a symlink: {}",
                    path.display()
                )));
            }
            if !metadata.is_dir() {
                return Err(crate::invalid(format!(
                    "expected a directory: {}",
                    path.display()
                )));
            }
            Ok(())
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn validate_track_decisions(track_name: &str, decisions: &TrackDecisions) -> io::Result<()> {
    config::identifier(track_name)?;
    if decisions.schema != DECISIONS_SCHEMA_VERSION {
        return Err(crate::invalid(format!(
            "unsupported track decisions schema: {}",
            decisions.schema
        )));
    }
    let _ = decisions
        .se_overrides_canonical_bytes()
        .map_err(crate::invalid)?;
    for (key, item) in &decisions.se_overrides {
        if item.label.trim().is_empty() {
            return Err(crate::invalid(format!(
                "track {track_name}: se_overrides.{key} requires a non-empty label"
            )));
        }
        if let Some(db) = item.gain_db {
            GainDb::new(crate::settings_hash::normalize_zero(db)).map_err(|error| {
                crate::invalid(format!("track {track_name}: se_overrides.{key}: {error}"))
            })?;
        }
        if let Some(pan) = item.pan {
            Pan::new(crate::settings_hash::normalize_zero(pan)).map_err(|error| {
                crate::invalid(format!("track {track_name}: se_overrides.{key}: {error}"))
            })?;
        }
    }
    let mut seen_findings = std::collections::BTreeSet::new();
    for item in &decisions.accepted_findings {
        if item.finding_id.trim().is_empty()
            || item.fingerprint.trim().is_empty()
            || item.reason.trim().is_empty()
        {
            return Err(crate::invalid(format!(
                "track {track_name}: accepted_findings entries require non-empty finding_id, fingerprint, and reason"
            )));
        }
        if !seen_findings.insert(item.finding_id.as_str()) {
            return Err(crate::invalid(format!(
                "track {track_name}: duplicate accepted_findings entry: {}",
                item.finding_id
            )));
        }
    }
    let mut seen_heard = std::collections::BTreeSet::new();
    for item in &decisions.heard_lines {
        if item.line_id.trim().is_empty()
            || item.segment_id.trim().is_empty()
            || item.heard.trim().is_empty()
            || item.note.trim().is_empty()
        {
            return Err(crate::invalid(format!(
                "track {track_name}: heard_lines entries require non-empty line_id, segment_id, heard, and note"
            )));
        }
        if !seen_heard.insert((item.line_id.as_str(), item.segment_id.as_str())) {
            return Err(crate::invalid(format!(
                "track {track_name}: duplicate heard_lines entry for ({}, {})",
                item.line_id, item.segment_id
            )));
        }
    }
    Ok(())
}

pub fn decisions_path(work_root: &Path, track_name: &str) -> PathBuf {
    work_root
        .join("decisions")
        .join(format!("{track_name}.json"))
}

pub fn load_track_decisions(
    work_root: &Path,
    track_name: &str,
) -> io::Result<Option<TrackDecisions>> {
    config::identifier(track_name)?;
    check_non_symlink_dir(&work_root.join("decisions"))?;
    let path = decisions_path(work_root, track_name);
    let mut file = match crate::filesystem::open_source(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let value = otohane_persistence::strict_json_loads(&bytes).map_err(crate::invalid)?;
    let decisions: TrackDecisions = serde_json::from_value(value).map_err(crate::invalid)?;
    validate_track_decisions(track_name, &decisions)?;
    Ok(Some(decisions))
}

pub fn save_track_decisions(
    work_root: &Path,
    track_name: &str,
    decisions: &TrackDecisions,
) -> io::Result<()> {
    validate_track_decisions(track_name, decisions)?;
    let dir = work_root.join("decisions");
    otohane_persistence::durable_mkdirs(&dir, 0o755).map_err(io::Error::from)?;
    let path = decisions_path(work_root, track_name);
    let bytes = serde_json::to_vec_pretty(decisions).map_err(crate::invalid)?;
    otohane_persistence::atomic_write_bytes(
        &path,
        &bytes,
        otohane_persistence::FilePublicationOptions {
            mode: 0o644,
            fault_hook: None,
        },
    )
    .map(drop)
    .map_err(io::Error::from)
}

pub fn gain_reference_path(output: &Path) -> PathBuf {
    output.join(STATE_DIR).join("gain-reference.json")
}

pub fn load_gain_reference(path: &Path) -> io::Result<Option<GainReference>> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            check_non_symlink_dir(parent)?;
        }
    }
    let mut file = match crate::filesystem::open_source(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let value = otohane_persistence::strict_json_loads(&bytes).map_err(crate::invalid)?;
    let reference: GainReference = serde_json::from_value(value).map_err(crate::invalid)?;
    let validated = GainReference::new(
        reference.voice_median_lufs,
        reference.output_lufs,
        reference.peak_ceiling_dbfs,
    )
    .map_err(crate::invalid)?;
    Ok(Some(validated))
}

pub fn save_gain_reference(path: &Path, reference: &GainReference) -> io::Result<()> {
    let validated = GainReference::new(
        reference.voice_median_lufs,
        reference.output_lufs,
        reference.peak_ceiling_dbfs,
    )
    .map_err(crate::invalid)?;
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            otohane_persistence::durable_mkdirs(parent, 0o755).map_err(io::Error::from)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(&validated).map_err(crate::invalid)?;
    crate::filesystem::publish_file(path, |file| file.write_all(&bytes))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeLabelGainErrorKind {
    UnknownLabel,
    UnusedLabel,
}

#[derive(Debug)]
pub struct SeLabelGainError {
    pub track: String,
    pub label: String,
    pub kind: SeLabelGainErrorKind,
}

impl std::fmt::Display for SeLabelGainError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let reason = match self.kind {
            SeLabelGainErrorKind::UnknownLabel => "unknown SE label",
            SeLabelGainErrorKind::UnusedLabel => "unused SE label",
        };
        write!(
            formatter,
            "track {}: se_overrides names an {reason}: {:?}",
            self.track, self.label
        )
    }
}

impl std::error::Error for SeLabelGainError {}

impl SeLabelGainError {
    pub fn into_io_error(self) -> io::Error {
        io::Error::new(io::ErrorKind::InvalidData, self)
    }
}

#[cfg(test)]
mod decisions_and_gain_ref_tests {
    use super::*;
    use otohane_plan::edit::{FindingAcceptance, HeardLineAttribution};

    #[test]
    fn track_decisions_strict_validation_and_atomic_save() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();

        assert!(load_track_decisions(root, "../escape").is_err());
        assert!(load_track_decisions(root, "").is_err());

        std::fs::create_dir_all(root.join("decisions")).unwrap();
        std::fs::write(
            root.join("decisions/Tr1.json"),
            r#"{"schema":"otohane.decisions.v1","schema":"otohane.decisions.v1"}"#,
        )
        .unwrap();
        assert!(load_track_decisions(root, "Tr1").is_err());

        let mut dup_accept = TrackDecisions::default();
        dup_accept.accepted_findings.push(FindingAcceptance {
            finding_id: "f1".into(),
            fingerprint: "aa".repeat(32),
            reason: "ok".into(),
        });
        dup_accept.accepted_findings.push(FindingAcceptance {
            finding_id: "f1".into(),
            fingerprint: "bb".repeat(32),
            reason: "dup".into(),
        });
        assert!(save_track_decisions(root, "Tr1", &dup_accept).is_err());

        let mut blank_heard = TrackDecisions::default();
        blank_heard.heard_lines.push(HeardLineAttribution {
            line_id: "L1".into(),
            segment_id: "seg-1".into(),
            heard: "   ".into(),
            note: "ok".into(),
        });
        assert!(save_track_decisions(root, "Tr1", &blank_heard).is_err());

        let mut dup_heard = TrackDecisions::default();
        dup_heard.heard_lines.push(HeardLineAttribution {
            line_id: "L1".into(),
            segment_id: "seg-1".into(),
            heard: "あ".into(),
            note: "ok".into(),
        });
        dup_heard.heard_lines.push(HeardLineAttribution {
            line_id: "L1".into(),
            segment_id: "seg-1".into(),
            heard: "い".into(),
            note: "dup".into(),
        });
        assert!(save_track_decisions(root, "Tr1", &dup_heard).is_err());

        let mut valid = TrackDecisions::default();
        valid.accepted_findings.push(FindingAcceptance {
            finding_id: "f1".into(),
            fingerprint: "aa".repeat(32),
            reason: "verified".into(),
        });
        valid.heard_lines.push(HeardLineAttribution {
            line_id: "L1".into(),
            segment_id: "seg-1".into(),
            heard: "あ".into(),
            note: "clear".into(),
        });
        save_track_decisions(root, "Tr1", &valid).unwrap();
        assert_eq!(load_track_decisions(root, "Tr1").unwrap(), Some(valid));
    }

    #[test]
    fn gain_reference_rejects_duplicate_json_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".otohane/gain-reference.json");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"schema":"otohane.gain-reference.v1","voice_median_lufs":-26.0,"output_lufs":-23.0,"output_lufs":-22.0,"peak_ceiling_dbfs":-1.0}"#,
        )
        .unwrap();
        assert!(load_gain_reference(&path).is_err());
    }

    #[cfg(unix)]
    #[test]
    #[expect(
        clippy::disallowed_methods,
        reason = "Create symlinked dirs under test"
    )]
    fn decisions_and_gain_reference_reject_symlinked_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir_all(&real).unwrap();

        let work = dir.path().join("work");
        std::fs::create_dir_all(&work).unwrap();
        std::os::unix::fs::symlink(&real, work.join("decisions")).unwrap();
        assert!(load_track_decisions(&work, "Tr1").is_err());
        assert!(save_track_decisions(&work, "Tr1", &TrackDecisions::default()).is_err());

        let out = dir.path().join("out");
        std::fs::create_dir_all(&out).unwrap();
        std::os::unix::fs::symlink(&real, out.join(".otohane")).unwrap();
        let ref_path = out.join(".otohane/gain-reference.json");
        let gain_ref = GainReference::new(-26.0, -23.0, -1.0).unwrap();
        assert!(load_gain_reference(&ref_path).is_err());
        assert!(save_gain_reference(&ref_path, &gain_ref).is_err());
    }
}
