pub(crate) mod args;
use otohane_io::filesystem::{publish_file, replace_file};
use otohane_plan::snapshot::ContentHash;
use serde::{de::DeserializeOwned, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub(crate) fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

pub(crate) fn sha256_hex(bytes: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

pub(crate) fn dbfs(power: f64) -> f64 {
    10.0 * power.max(1e-20).log10()
}

pub(crate) fn overlaps(a: [i64; 2], b: [i64; 2]) -> bool {
    a[0] < b[1] && b[0] < a[1]
}

pub(crate) fn intersects(ranges: &[[i64; 2]], with: [i64; 2]) -> bool {
    ranges
        .get(ranges.partition_point(|&[_, end]| end <= with[0]))
        .is_some_and(|&range| overlaps(range, with))
}

pub(crate) fn merge_intervals(mut spans: Vec<[i64; 2]>) -> Vec<[i64; 2]> {
    spans.sort_unstable();
    let mut merged: Vec<[i64; 2]> = Vec::new();
    for [start, end] in spans {
        match merged.last_mut() {
            Some(last) if start <= last[1] => last[1] = last[1].max(end),
            _ => merged.push([start, end]),
        }
    }
    merged
}

pub(crate) struct IntervalIndex<T> {
    entries: Vec<([i64; 2], T)>,
    reach: Vec<i64>,
}

impl<T: Ord> IntervalIndex<T> {
    pub(crate) fn new(entries: impl IntoIterator<Item = ([i64; 2], T)>) -> Self {
        let mut entries: Vec<_> = entries.into_iter().collect();
        entries.sort_unstable();
        let mut furthest = i64::MIN;
        let reach = entries
            .iter()
            .map(|([_, end], _)| {
                furthest = furthest.max(*end);
                furthest
            })
            .collect();
        Self { entries, reach }
    }

    pub(crate) fn overlapping(
        &self,
        [start, end]: [i64; 2],
    ) -> impl Iterator<Item = &([i64; 2], T)> {
        let upper = self.entries.partition_point(|([lo, _], _)| *lo < end);
        let lower = self.reach[..upper].partition_point(|&hi| hi <= start);
        self.entries[lower..upper]
            .iter()
            .filter(move |([_, hi], _)| *hi > start)
    }
}

pub(crate) fn project_component(project: &str) -> std::borrow::Cow<'_, str> {
    platform_component(project, cfg!(windows))
}

fn platform_component(project: &str, windows: bool) -> std::borrow::Cow<'_, str> {
    if windows && project.contains(':') {
        project.replace(':', "%3A").into()
    } else {
        project.into()
    }
}

#[test]
fn voice_project_component_preserves_archive_identity() {
    let project = "work_Tr1:voice:a";
    assert_eq!(platform_component(project, true), "work_Tr1%3Avoice%3Aa");
    assert_eq!(platform_component(project, false), project);
    for windows in [true, false] {
        assert_eq!(platform_component("work_Tr1", windows), "work_Tr1");
    }
}

pub(crate) fn analysis_revision(
    analysis: &Path,
    project: &str,
) -> io::Result<(PathBuf, Option<ContentHash>)> {
    if analysis.join(otohane_io::analysis::FILE).is_file() {
        return Ok((analysis.to_owned(), None));
    }
    let root = analysis.join(project_component(project).as_ref());
    let latest: String = read_json(&root.join("latest.json"))?;
    let id = ContentHash::parse_hex(&latest).map_err(invalid)?;
    Ok((root.join(id.to_hex()), Some(id)))
}
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_value(otohane_persistence::read_json(path)?).or_invalid()
}

fn require_same(path: &Path, expected: &[u8], conflict: impl FnOnce() -> String) -> io::Result<()> {
    use std::io::Read;
    let file = otohane_io::filesystem::open_source(path)?;
    if file.metadata()?.len() == expected.len() as u64 {
        let mut actual = Vec::with_capacity(expected.len());
        file.take(expected.len() as u64 + 1)
            .read_to_end(&mut actual)?;
        if actual == expected {
            return Ok(());
        }
    }
    Err(io::Error::new(io::ErrorKind::AlreadyExists, conflict()))
}

pub(crate) fn check_republish(
    path: &Path,
    expected: &[u8],
    conflict: impl FnOnce() -> String,
) -> io::Result<()> {
    if if_present(fs::symlink_metadata(path))?.is_some() {
        require_same(path, expected, conflict)?;
    }
    Ok(())
}

pub(crate) fn publish_idempotent(
    path: &Path,
    bytes: &[u8],
    conflict: impl FnOnce() -> String,
) -> io::Result<()> {
    match publish_file(path, |file| file.write_all(bytes)) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            require_same(path, bytes, conflict)
        }
        result => result,
    }
}

pub(crate) fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let data = serde_json::to_vec(value).or_invalid()?;
    let parent = path
        .parent()
        .ok_or_else(|| invalid("出力の親ディレクトリがありません"))?;
    fs::create_dir_all(parent)?;
    match publish_file(path, |file| file.write_all(&data)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            replace_file(path, parent, |file| file.write_all(&data))
        }
        Err(error) => Err(error),
    }
}

pub(crate) trait InvalidResultExt<T> {
    fn or_invalid(self) -> io::Result<T>;
}
impl<T, E: std::fmt::Display> InvalidResultExt<T> for Result<T, E> {
    fn or_invalid(self) -> io::Result<T> {
        self.map_err(invalid)
    }
}

pub(crate) fn if_present<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn canonicalize_existing_ancestor(
    path: &Path,
    resolve: impl Fn(&Path) -> io::Result<Option<PathBuf>>,
) -> io::Result<Option<(&Path, PathBuf)>> {
    for ancestor in path.ancestors() {
        if let Some(resolved) = resolve(ancestor)? {
            return Ok(Some((ancestor, resolved)));
        }
    }
    Ok(None)
}

macro_rules! ensure {
    ($condition:expr, $reason:expr) => {
        if !$condition {
            return Err($crate::util::invalid($reason).into());
        }
    };
}
pub(crate) use ensure;
