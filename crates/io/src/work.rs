mod config;
pub use config::profile;
mod markers;
mod paths;
mod prepare;

pub(crate) use config::hash_analysis_config;
use config::ParsedWork;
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
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Profile {
    Explicit(PathBuf),
    DistributedDefault,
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
    pub se_interpretation: Option<PathBuf>,
    se_gain_adjustments: BTreeMap<SePlacementId, GainDb>,
    se_label_gain_adjustments: BTreeMap<String, GainDb>,
    pub overlay_gain_db: f64,
}
impl Track {
    fn audio_bindings(&self) -> impl Iterator<Item = (Option<&String>, &AudioPaths)> {
        self.voices
            .iter()
            .map(|(speaker, audio)| (Some(speaker), audio))
            .chain(self.voices.is_empty().then_some((None, &self.audio)))
    }

    pub fn lanes(&self) -> Vec<Self> {
        if self.voices.is_empty() {
            return vec![self.clone()];
        }
        self.voices
            .iter()
            .map(|(speaker, audio)| {
                let mut lane = self.clone();
                lane.speaker = Some(speaker.clone());
                lane.audio = audio.clone();
                lane.project_id = format!("{}:voice:{speaker}", self.project_id);
                lane
            })
            .collect()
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
    Edit(ParsedWork),
    Intake,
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
    pub profile: Profile,
    pub discontinuous_pause_s: Option<PauseBoundsConfig>,
    pub(crate) marker_detection: Option<crate::observations::MarkerSettings>,
    pub resolved_settings: ResolvedSettings,
    pub provenance: ConfigProvenance,
    pub stage_hashes: StageHashes,
    pub cast: BTreeMap<String, CastMember>,
    pub se_libraries: Vec<PathBuf>,
    work_root: PathBuf,
    schema_v1: bool,
}

impl Work {
    pub fn is_v1(&self) -> bool {
        self.schema_v1
    }

    pub fn work_root(&self) -> &Path {
        &self.work_root
    }

    pub fn state_dir_name(&self) -> &'static str {
        if self.schema_v1 {
            STATE_DIR
        } else {
            ".otohane-v2"
        }
    }

    pub fn gain_reference_path(&self) -> PathBuf {
        self.output
            .join(self.state_dir_name())
            .join("gain-reference.json")
    }

    pub fn decisions_path(&self, track_name: &str) -> PathBuf {
        decisions_path(&self.work_root, track_name)
    }

    pub fn load_track_decisions(&self, track_name: &str) -> io::Result<Option<TrackDecisions>> {
        load_track_decisions(&self.work_root, track_name)
    }

    pub fn load_gain_reference(&self) -> io::Result<Option<GainReference>> {
        load_gain_reference(&self.gain_reference_path())
    }

    pub fn save_gain_reference(&self, reference: &GainReference) -> io::Result<()> {
        save_gain_reference(&self.gain_reference_path(), reference)
    }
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
    let path = decisions_path(work_root, track_name);
    let mut file = match crate::filesystem::open_source(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let decisions: TrackDecisions = serde_json::from_slice(&bytes).map_err(crate::invalid)?;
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
    Ok(Some(decisions))
}

pub fn load_gain_reference(path: &Path) -> io::Result<Option<GainReference>> {
    let mut file = match crate::filesystem::open_source(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let reference: GainReference = serde_json::from_slice(&bytes).map_err(crate::invalid)?;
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
            std::fs::create_dir_all(parent)?;
        }
    }
    let bytes = serde_json::to_vec_pretty(&validated).map_err(crate::invalid)?;
    crate::filesystem::publish_file(path, |file| file.write_all(&bytes))
}

pub struct AuditionWork {
    pub work_id: String,
    pub output: PathBuf,
    pub projects: Vec<String>,
    pub se_labels: Option<PathBuf>,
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
            "track {}: se_label_gain_adjustments_db names an {reason}: {:?}",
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

fn unsupported_interpretation() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "SE interpretation input (otohane.se-interpretation.v2) is not supported by this version",
    )
}
