use otohane_foundation::config::STATE_DIR;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct WorkPaths {
    pub work_root: PathBuf,
    pub output_root: PathBuf,
}

impl WorkPaths {
    pub fn new(work_root: impl Into<PathBuf>, output_root: impl Into<PathBuf>) -> Self {
        Self {
            work_root: work_root.into(),
            output_root: output_root.into(),
        }
    }

    pub fn state_root(&self) -> PathBuf {
        self.output_root.join(STATE_DIR)
    }

    pub fn gain_reference(&self) -> PathBuf {
        self.state_root().join("gain-reference.json")
    }

    pub fn decisions_file(&self, track: &str) -> PathBuf {
        self.work_root
            .join("decisions")
            .join(format!("{track}.json"))
    }

    pub fn track_root(&self, track: &str) -> PathBuf {
        self.output_root.join("tracks").join(track)
    }

    pub fn analysis_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("analysis")
    }

    pub fn map_dir(&self, track: &str, speaker: &str) -> PathBuf {
        self.track_root(track).join("map").join(speaker)
    }

    pub fn proposed_edit(&self, track: &str) -> PathBuf {
        self.track_root(track).join("edit.proposed.json")
    }

    pub fn drops_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("drops")
    }

    pub fn draft_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("draft")
    }

    pub fn builds_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("builds")
    }

    pub fn mix_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("mix")
    }

    pub fn qc_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("qc")
    }
}

pub fn resolve_or_default(explicit: Option<&Path>, fallback: PathBuf) -> PathBuf {
    explicit.map_or(fallback, Path::to_path_buf)
}
