use super::{expand_track_path, AudioPaths, Track, Work};
use std::{
    fs,
    path::{Path, PathBuf},
};

fn marker_has_track_name(stem: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric();
    let contains_name = |part: &str| {
        part.match_indices(&name).any(|(at, matched)| {
            part.get(..at).is_some_and(|prefix| !prefix.ends_with(word))
                && part
                    .get(at + matched.len()..)
                    .is_some_and(|suffix| !suffix.starts_with(word))
        })
    };
    contains_name(stem) || stem.split("marker").any(contains_name)
}

impl Work {
    pub fn unused_marker_tracks(
        &self,
        root: &Path,
        track: &Track,
    ) -> Vec<(Option<String>, PathBuf)> {
        track
            .audio_bindings()
            .flat_map(|(speaker, audio)| {
                self.marker_candidates(root, track, audio)
                    .into_iter()
                    .map(move |path| (speaker.cloned(), path))
            })
            .collect()
    }
    fn marker_candidates(&self, root: &Path, track: &Track, audio: &AudioPaths) -> Vec<PathBuf> {
        const AUDIO_EXTENSIONS: &[&str] = &[
            "wav", "wave", "flac", "aif", "aiff", "aifc", "caf", "w64", "rf64", "mp3", "m4a",
            "aac", "ogg", "opus",
        ];
        if audio.marker.is_some() {
            return Vec::new();
        }
        let Some(parent) = audio.edit.parent() else {
            return Vec::new();
        };
        let relative_to_root = |dir: &Path| {
            root.ancestors().enumerate().find_map(|(levels, ancestor)| {
                let suffix = dir.strip_prefix(ancestor).ok()?;
                let mut relative: PathBuf = std::iter::repeat_n("..", levels).collect();
                relative.push(suffix);
                Some(relative)
            })
        };
        let mut search_dirs = Vec::new();
        if let Some(rel) = relative_to_root(parent) {
            search_dirs.push((parent.to_path_buf(), rel, false));
        }

        if let Some(grandparent) = parent.parent() {
            if let Ok(siblings) = fs::read_dir(grandparent) {
                for sibling in siblings.filter_map(Result::ok) {
                    let sib_path = sibling.path();
                    if sib_path == parent || !sib_path.is_dir() {
                        continue;
                    }
                    let sib_name = sibling.file_name().to_string_lossy().to_ascii_lowercase();
                    if sib_name.contains("marker") {
                        if let Some(rel) = relative_to_root(&sib_path) {
                            search_dirs.push((sib_path, rel, true));
                        }
                    }
                }
            }
        }
        let edit = audio.edit.file_name();
        let number = expand_track_path("{n}", &track.name).ok();
        let matches_track = |stem: &str| {
            if self.tracks.len() == 1 {
                return true;
            }
            let matches_name = |track: &Track| marker_has_track_name(stem, &track.name);
            matches_name(track)
                || (!self.tracks.iter().any(matches_name)
                    && number.as_deref().is_some_and(|number| {
                        stem.split(|c: char| !c.is_ascii_digit())
                            .filter(|digits| !digits.is_empty())
                            .any(|digits| {
                                let digits = digits.trim_start_matches('0');
                                digits == number || (digits.is_empty() && number == "0")
                            })
                    }))
        };
        let mut markers = Vec::new();
        for (dir_path, directory, is_marker_dir) in search_dirs {
            let Ok(entries) = fs::read_dir(&dir_path) else {
                continue;
            };
            for entry in entries.filter_map(Result::ok) {
                let name = entry.file_name();
                let path = Path::new(&name);
                let Some(extension) = path.extension().and_then(|e| e.to_str()) else {
                    continue;
                };
                let extension = extension.to_ascii_lowercase();
                let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                    continue;
                };
                let stem = stem.to_ascii_lowercase();
                if (is_marker_dir || Some(name.as_os_str()) != edit)
                    && AUDIO_EXTENSIONS.contains(&extension.as_str())
                    && (is_marker_dir || stem.contains("marker"))
                    && matches_track(&stem)
                    && entry.path().is_file()
                    && !self
                        .tracks
                        .iter()
                        .flat_map(|t| std::iter::once(&t.audio).chain(t.voices.values()))
                        .flat_map(AudioPaths::roles)
                        .any(|(_, path)| path == entry.path())
                {
                    markers.push(directory.join(name));
                }
            }
        }
        markers.sort();
        markers.dedup();
        markers
    }
}
