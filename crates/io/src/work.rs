mod config;
pub use config::profile;
mod markers;
mod paths;
mod prepare;

pub(crate) use config::hash_analysis_config;
use config::RawWork;
pub use paths::expand_track_path;
pub use prepare::{PreparationContext, PrepareOptions, PreparedTrack};

use otohane_plan::{
    se::{GainDb, SePlacementId},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    io,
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
    Edit(Box<RawWork>),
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
