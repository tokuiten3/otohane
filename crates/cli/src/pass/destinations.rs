use crate::commands::{invalid, util::canonicalize_existing_ancestor};
use otohane_foundation::config::STATE_DIR;
use otohane_io::work::Work;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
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

    pub fn from_work(work: &Work) -> io::Result<Self> {
        let work_root = work
            .config
            .parent()
            .ok_or_else(|| invalid("work config has no parent directory"))?;
        Ok(Self::new(work_root, &work.output))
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

    pub fn map_root(&self, track: &str) -> PathBuf {
        self.track_root(track).join("map")
    }

    pub fn map_dir(&self, track: &str, speaker: &str) -> PathBuf {
        self.map_root(track).join(speaker)
    }

    pub fn map_manifest(&self, track: &str, speaker: Option<&str>) -> PathBuf {
        match speaker {
            Some(speaker) => self.map_dir(track, speaker).join("map.json"),
            None => self.map_root(track).join("map.json"),
        }
    }

    pub fn proposed_edit(&self, track: &str) -> PathBuf {
        self.track_root(track).join("edit.proposed.json")
    }

    pub fn asr_pack_dir(&self, track: &str, speaker: Option<&str>) -> PathBuf {
        let root = self.track_root(track).join("asr-pack");
        match speaker {
            Some(speaker) => root.join(speaker),
            None => root,
        }
    }

    pub fn drops_dir(&self, track: &str) -> PathBuf {
        self.track_root(track).join("drops")
    }

    pub fn drop_pack_dir(&self, track: &str, speaker: Option<&str>) -> PathBuf {
        let root = self.drops_dir(track);
        match speaker {
            Some(speaker) => root.join(speaker),
            None => root,
        }
    }

    pub fn drop_facts(&self, track: &str) -> PathBuf {
        self.drops_dir(track).join("drop-facts.json")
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

    pub fn mix_pack_dir(&self, track: &str) -> PathBuf {
        self.qc_dir(track).join("mix-pack")
    }

    pub fn reconcile_report(&self, track: &str) -> PathBuf {
        self.qc_dir(track).join("reconcile.json")
    }

    pub fn resolve_analysis_dir(&self, track: &str, explicit: Option<&Path>) -> PathBuf {
        resolve_or_default(explicit, self.analysis_dir(track))
    }

    pub fn resolve_map_dir(
        &self,
        track: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        resolve_or_default(
            explicit,
            match speaker {
                Some(speaker) => self.map_dir(track, speaker),
                None => self.map_root(track),
            },
        )
    }

    pub fn resolve_proposed_edit(&self, track: &str, explicit: Option<&Path>) -> PathBuf {
        resolve_or_default(explicit, self.proposed_edit(track))
    }

    pub fn resolve_asr_pack_dir(
        &self,
        track: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        resolve_or_default(explicit, self.asr_pack_dir(track, speaker))
    }

    pub fn resolve_drop_pack_dir(
        &self,
        track: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        resolve_or_default(explicit, self.drop_pack_dir(track, speaker))
    }
}

pub fn resolve_or_default(explicit: Option<&Path>, fallback: PathBuf) -> PathBuf {
    explicit.map_or(fallback, Path::to_path_buf)
}

pub fn speaker_subdir(base: &Path, speaker: &str) -> io::Result<PathBuf> {
    let mut components = Path::new(speaker).components();
    let valid = !speaker.is_empty()
        && !speaker.contains([':', '/', '\\'])
        && matches!(components.next(), Some(Component::Normal(_)))
        && components.next().is_none();
    if !valid {
        return Err(invalid(format!(
            "invalid speaker directory name: {speaker}"
        )));
    }
    Ok(base.join(speaker))
}

pub fn speaker_map_manifest(base: &Path, speaker: &str) -> io::Result<PathBuf> {
    Ok(speaker_subdir(base, speaker)?.join("map.json"))
}

pub fn pack_destination(out: &Path, build_root: Option<&Path>) -> io::Result<PathBuf> {
    let out = std::env::current_dir()?.join(out);
    let name = out
        .file_name()
        .ok_or_else(|| invalid("--out にはディレクトリ名が必要です"))?;
    let parent = out
        .parent()
        .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    let build_root = build_root.map(Path::canonicalize).transpose()?;
    let outside = |path: &Path| {
        if build_root
            .as_ref()
            .is_some_and(|root| path.starts_with(root))
        {
            return Err(invalid("--out は公開 build ディレクトリの外に指定します"));
        }
        Ok(())
    };
    let (_, existing) = canonicalize_existing_ancestor(parent, |path| {
        path.is_dir().then(|| path.canonicalize()).transpose()
    })?
    .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    outside(&existing)?;
    fs::create_dir_all(parent)?;
    let out = parent.canonicalize()?.join(name);
    outside(&out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_paths_resolve_standard_track_layout_and_explicit_overrides() {
        let paths = WorkPaths::new("/work", "/work/build");
        assert_eq!(paths.state_root(), PathBuf::from("/work/build/.otohane"));
        assert_eq!(
            paths.gain_reference(),
            PathBuf::from("/work/build/.otohane/gain-reference.json")
        );
        assert_eq!(
            paths.decisions_file("Tr1"),
            PathBuf::from("/work/decisions/Tr1.json")
        );
        assert_eq!(
            paths.analysis_dir("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/analysis")
        );
        assert_eq!(
            paths.map_root("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/map")
        );
        assert_eq!(
            paths.map_dir("Tr1", "a"),
            PathBuf::from("/work/build/tracks/Tr1/map/a")
        );
        assert_eq!(
            paths.map_manifest("Tr1", Some("a")),
            PathBuf::from("/work/build/tracks/Tr1/map/a/map.json")
        );
        assert_eq!(
            paths.map_manifest("Tr1", None),
            PathBuf::from("/work/build/tracks/Tr1/map/map.json")
        );
        assert_eq!(
            paths.proposed_edit("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/edit.proposed.json")
        );
        assert_eq!(
            paths.drop_pack_dir("Tr1", Some("b")),
            PathBuf::from("/work/build/tracks/Tr1/drops/b")
        );
        assert_eq!(
            paths.drop_facts("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/drops/drop-facts.json")
        );
        assert_eq!(
            paths.asr_pack_dir("Tr1", Some("a")),
            PathBuf::from("/work/build/tracks/Tr1/asr-pack/a")
        );
        assert_eq!(
            paths.mix_pack_dir("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/qc/mix-pack")
        );
        assert_eq!(
            paths.reconcile_report("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/qc/reconcile.json")
        );

        let custom = Path::new("/custom/path");
        assert_eq!(
            paths.resolve_analysis_dir("Tr1", Some(custom)),
            PathBuf::from("/custom/path")
        );
        assert_eq!(
            paths.resolve_analysis_dir("Tr1", None),
            PathBuf::from("/work/build/tracks/Tr1/analysis")
        );
        assert_eq!(
            paths.resolve_map_dir("Tr1", None, None),
            PathBuf::from("/work/build/tracks/Tr1/map")
        );
        assert_eq!(
            paths.resolve_map_dir("Tr1", Some("a"), None),
            PathBuf::from("/work/build/tracks/Tr1/map/a")
        );
        assert_eq!(
            paths.resolve_proposed_edit("Tr1", None),
            PathBuf::from("/work/build/tracks/Tr1/edit.proposed.json")
        );
        assert_eq!(
            paths.resolve_drop_pack_dir("Tr1", None, None),
            PathBuf::from("/work/build/tracks/Tr1/drops")
        );
        assert_eq!(
            paths.resolve_asr_pack_dir("Tr1", None, None),
            PathBuf::from("/work/build/tracks/Tr1/asr-pack")
        );

        assert_eq!(
            speaker_map_manifest(Path::new("/maps"), "a").expect("speaker map manifest"),
            PathBuf::from("/maps/a/map.json")
        );
        for bad in ["", ".", "..", "a/b", "a\\b", "a:b"] {
            assert!(speaker_subdir(Path::new("/maps"), bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn pack_destination_creates_parents_and_rejects_inside_build_root() {
        let root = tempfile::tempdir().expect("tempdir");
        let build_root = root.path().join("published-build");
        fs::create_dir(&build_root).expect("create build_root");

        let outside = root.path().join("nested").join("pack-out");
        let resolved = pack_destination(&outside, Some(&build_root)).expect("pack_destination");
        assert_eq!(
            resolved,
            fs::canonicalize(root.path())
                .expect("canonicalize root")
                .join("nested")
                .join("pack-out")
        );
        assert!(root.path().join("nested").is_dir());

        let inside = build_root.join("sub").join("pack");
        assert!(pack_destination(&inside, Some(&build_root)).is_err());
        assert!(!build_root.join("sub").exists());
    }
}
