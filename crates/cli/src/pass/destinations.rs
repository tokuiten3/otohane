use crate::commands::{
    invalid,
    util::{canonicalize_existing_ancestor, if_present},
};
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

fn lexical_normalize(path: &Path) -> PathBuf {
    let mut cleaned = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(cleaned.components().next_back(), Some(Component::Normal(_))) {
                    cleaned.pop();
                }
            }
            Component::Prefix(_) | Component::RootDir | Component::Normal(_) => {
                cleaned.push(component.as_os_str());
            }
        }
    }
    cleaned
}

pub(crate) fn resolve_path_lexically(path: &Path) -> io::Result<PathBuf> {
    let raw = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let normalized = lexical_normalize(&raw);
    if let Some((ancestor, existing)) = canonicalize_existing_ancestor(&normalized, |candidate| {
        if_present(candidate.canonicalize())
    })? {
        let suffix = normalized.strip_prefix(ancestor).map_err(invalid)?;
        Ok(existing.join(suffix))
    } else {
        Ok(normalized)
    }
}

pub fn pack_destination(out: &Path, build_root: Option<&Path>) -> io::Result<PathBuf> {
    match build_root {
        Some(root) => pack_destination_outside(out, &[root]),
        None => pack_destination_outside(out, &[]),
    }
}

pub fn pack_destination_outside(out: &Path, protected_roots: &[&Path]) -> io::Result<PathBuf> {
    let resolved = resolve_path_lexically(out)?;
    let name = resolved
        .file_name()
        .ok_or_else(|| invalid("--out にはディレクトリ名が必要です"))?
        .to_os_string();
    let parent = resolved
        .parent()
        .ok_or_else(|| invalid("--out の親ディレクトリがありません"))?;
    let roots: Vec<PathBuf> = protected_roots
        .iter()
        .map(fs::canonicalize)
        .collect::<io::Result<_>>()?;
    let outside = |path: &Path| {
        if roots.iter().any(|root| path.starts_with(root)) {
            return Err(invalid("--out は公開 build ディレクトリの外に指定します"));
        }
        Ok(())
    };
    outside(&resolved)?;
    outside(parent)?;
    fs::create_dir_all(parent)?;
    let final_out = parent.canonicalize()?.join(name);
    outside(&final_out)?;
    Ok(final_out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_paths_resolve_standard_track_layout_and_explicit_overrides() {
        let paths = WorkPaths::new("/work", "/work/build");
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
            paths.proposed_edit("Tr1"),
            PathBuf::from("/work/build/tracks/Tr1/edit.proposed.json")
        );
        assert_eq!(
            paths.drop_pack_dir("Tr1", Some("b")),
            PathBuf::from("/work/build/tracks/Tr1/drops/b")
        );
        assert_eq!(
            paths.asr_pack_dir("Tr1", Some("a")),
            PathBuf::from("/work/build/tracks/Tr1/asr-pack/a")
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
        let prev_root = root.path().join("previous-build");
        fs::create_dir(&build_root).expect("create build_root");
        fs::create_dir(&prev_root).expect("create prev_root");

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

        // Traversal through a nonexistent sibling must be rejected before creating any directory.
        let traversal = root
            .path()
            .join("ghost")
            .join("..")
            .join("published-build")
            .join("sub")
            .join("pack");
        assert!(pack_destination(&traversal, Some(&build_root)).is_err());
        assert!(!root.path().join("ghost").exists());
        assert!(!build_root.join("sub").exists());

        // Multiple protected roots must all be enforced.
        let inside_prev = prev_root.join("sub").join("pack");
        assert!(pack_destination_outside(
            &inside_prev,
            &[build_root.as_path(), prev_root.as_path()]
        )
        .is_err());
        assert!(!prev_root.join("sub").exists());
    }
}
