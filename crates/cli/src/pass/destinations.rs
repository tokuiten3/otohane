use crate::util::{canonicalize_existing_ancestor, if_present, invalid};
use otohane_io::work::Work;
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub struct WorkPaths<'a> {
    output_root: &'a Path,
}

impl<'a> WorkPaths<'a> {
    pub fn from_work(work: &'a Work) -> Self {
        Self {
            output_root: &work.output,
        }
    }

    pub fn analysis_dir(&self, track: &str, explicit: Option<&Path>) -> PathBuf {
        self.track_path(track, "analysis", None, explicit)
    }

    pub fn map_dir(&self, track: &str, speaker: Option<&str>, explicit: Option<&Path>) -> PathBuf {
        self.track_path(track, "map", speaker, explicit)
    }

    pub fn proposed_edit(&self, track: &str, explicit: Option<&Path>) -> PathBuf {
        self.track_path(track, "edit.proposed.json", None, explicit)
    }

    pub fn asr_pack_dir(
        &self,
        track: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        self.track_path(track, "asr-pack", speaker, explicit)
    }

    pub fn drop_pack_dir(
        &self,
        track: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        self.track_path(track, "drops", speaker, explicit)
    }

    fn track_path(
        &self,
        track: &str,
        name: &str,
        speaker: Option<&str>,
        explicit: Option<&Path>,
    ) -> PathBuf {
        if let Some(path) = explicit {
            return path.to_path_buf();
        }
        let shared = self.output_root.join("tracks").join(track).join(name);
        match speaker {
            Some(speaker) => shared.join(speaker),
            None => shared,
        }
    }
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

pub fn pack_destination(out: &Path, protected_roots: &[&Path]) -> io::Result<PathBuf> {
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
        let paths = WorkPaths {
            output_root: Path::new("/work/build"),
        };
        let custom = Path::new("/custom/path");
        let destinations = |explicit| {
            [
                paths.analysis_dir("Tr1", explicit),
                paths.map_dir("Tr1", None, explicit),
                paths.map_dir("Tr1", Some("a"), explicit),
                paths.proposed_edit("Tr1", explicit),
                paths.asr_pack_dir("Tr1", None, explicit),
                paths.asr_pack_dir("Tr1", Some("a"), explicit),
                paths.drop_pack_dir("Tr1", None, explicit),
                paths.drop_pack_dir("Tr1", Some("b"), explicit),
            ]
        };
        assert_eq!(
            destinations(None),
            [
                "analysis",
                "map",
                "map/a",
                "edit.proposed.json",
                "asr-pack",
                "asr-pack/a",
                "drops",
                "drops/b",
            ]
            .map(|path| Path::new("/work/build/tracks/Tr1").join(path))
        );
        assert!(destinations(Some(custom)).iter().all(|path| path == custom));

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
        let resolved = pack_destination(&outside, &[&build_root]).expect("pack_destination");
        assert_eq!(
            resolved,
            fs::canonicalize(root.path())
                .expect("canonicalize root")
                .join("nested")
                .join("pack-out")
        );
        assert!(root.path().join("nested").is_dir());

        let inside = build_root.join("sub").join("pack");
        assert!(pack_destination(&inside, &[&build_root]).is_err());
        assert!(!build_root.join("sub").exists());

        let traversal = root
            .path()
            .join("ghost")
            .join("..")
            .join("published-build")
            .join("sub")
            .join("pack");
        assert!(pack_destination(&traversal, &[&build_root]).is_err());
        assert!(!root.path().join("ghost").exists());
        assert!(!build_root.join("sub").exists());

        let inside_prev = prev_root.join("sub").join("pack");
        assert!(
            pack_destination(&inside_prev, &[build_root.as_path(), prev_root.as_path()]).is_err()
        );
        assert!(!prev_root.join("sub").exists());
    }
}
