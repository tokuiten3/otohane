use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

use otohane_io::build_artifacts::BuildId;
use otohane_plan::snapshot::ContentHash;
pub(super) struct TrackPaths<'a> {
    pub output: &'a Path,
    pub project_id: &'a str,
}
impl TrackPaths<'_> {
    pub fn attempt(&self) -> PathBuf {
        otohane_io::work::state_dir(self.output)
            .join("attempts")
            .join(format!("{}.json", self.project_id))
    }
    pub fn latest(&self) -> PathBuf {
        otohane_io::work::state_dir(self.output).join(format!("{}.json", self.project_id))
    }
    pub fn build_references(&self) -> PathBuf {
        otohane_io::work::state_dir(self.output)
            .join("builds")
            .join(self.project_id)
    }
    pub fn build_reference(&self, build: BuildId) -> PathBuf {
        self.build_references()
            .join(format!("{}.json", build.to_hex()))
    }
    pub fn published_build(&self, build: BuildId) -> PathBuf {
        self.output.join(self.project_id).join(build.to_hex())
    }
}
use serde::{Deserialize, Serialize};

use crate::workflow::{OutcomeReason, Status};

use crate::util::{invalid, read_json, write_json};

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Published {
    pub analysis_root: PathBuf,
    pub analysis_id: String,
    pub edit_ledger: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditReference>,
    pub build_id: String,
    #[serde(default)]
    pub companions: Vec<AnalysisReference>,
}

impl Published {
    pub fn locate(&mut self, work: &Path) -> io::Result<()> {
        self.analysis_root = locate_analysis(work, &self.analysis_root, &self.analysis_id)?;
        self.edit_ledger = locate_file(work, &self.edit_ledger)?;
        if let Some(edit) = &mut self.edit {
            edit.locate(work)?;
        }
        for companion in &mut self.companions {
            companion.locate(work)?;
        }
        Ok(())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AnalysisReference {
    pub track: String,
    pub root: PathBuf,
    pub id: String,
    pub edit_ledger: PathBuf,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edit: Option<EditReference>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EditReference {
    pub catalog: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drop_heard: Option<PathBuf>,
}

impl AnalysisReference {
    fn locate(&mut self, work: &Path) -> io::Result<()> {
        self.root = locate_analysis(work, &self.root, &self.id)?;
        self.edit_ledger = locate_file(work, &self.edit_ledger)?;
        if let Some(edit) = &mut self.edit {
            edit.locate(work)?;
        }
        Ok(())
    }
    pub(super) fn store(&mut self, work: &Path) -> io::Result<()> {
        self.root = store_path(work, &self.root)?;
        self.edit_ledger = store_path(work, &self.edit_ledger)?;
        if let Some(edit) = &mut self.edit {
            edit.store(work)?;
        }
        Ok(())
    }
}

impl EditReference {
    fn locate(&mut self, work: &Path) -> io::Result<()> {
        for path in [&mut self.catalog, &mut self.drop_heard]
            .into_iter()
            .flatten()
        {
            *path = locate_file(work, path)?;
        }
        Ok(())
    }

    pub fn store(&mut self, work: &Path) -> io::Result<()> {
        for path in [&mut self.catalog, &mut self.drop_heard]
            .into_iter()
            .flatten()
        {
            *path = store_path(work, path)?;
        }
        Ok(())
    }

    pub fn paths<'a>(&'a self, ledger: &'a Path) -> crate::pass::edit::EditPaths<'a> {
        crate::pass::edit::EditPaths {
            ledger,
            catalog: self.catalog.as_deref(),
            drop_heard: self.drop_heard.as_deref(),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Attempt {
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
    pub error: Option<String>,
}

pub(super) fn build_references(root: &Path) -> io::Result<Vec<Published>> {
    let entries = match fs::read_dir(root) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(error),
    };
    let mut builds = Vec::new();
    for entry in entries {
        let path = entry?.path();
        if path.extension().is_none_or(|extension| extension != "json") {
            continue;
        }
        let reference: Published = read_json(&path)?;
        if path.file_stem().and_then(|name| name.to_str()) != Some(&reference.build_id) {
            return Err(invalid("公開済みbuildの解析参照が名前と一致しません"));
        }
        builds.push(reference);
    }
    builds.sort_by(|a, b| a.build_id.cmp(&b.build_id));
    Ok(builds)
}

pub(super) fn maybe_read<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<Option<T>> {
    crate::util::if_present(read_json(path))
}

pub(super) fn store_path(work: &Path, path: &Path) -> io::Result<PathBuf> {
    let path = fs::canonicalize(path)?;
    Ok(path.strip_prefix(work).unwrap_or(&path).to_path_buf())
}

fn locate_analysis(work: &Path, path: &Path, id: &str) -> io::Result<PathBuf> {
    let id = ContentHash::parse_hex(id).map_err(invalid)?.to_hex();
    locate(work, path, |root| {
        root.join(&id).join(otohane_io::analysis::FILE).is_file()
    })
}

fn locate_file(work: &Path, path: &Path) -> io::Result<PathBuf> {
    locate(work, path, Path::is_file)
}

fn locate(work: &Path, path: &Path, exists: impl Fn(&Path) -> bool) -> io::Result<PathBuf> {
    if path.is_absolute() {
        if !path.starts_with(work) {
            let parents: Vec<_> = path.ancestors().skip(1).collect();
            for parent in parents.into_iter().rev() {
                let suffix = path.strip_prefix(parent).map_err(invalid)?;
                if let Ok(candidate) = work.join(suffix).canonicalize() {
                    if candidate.starts_with(work) && exists(&candidate) {
                        return Ok(candidate);
                    }
                }
            }
        }
        return Ok(path.to_path_buf());
    }
    if path
        .components()
        .any(|part| matches!(part, Component::ParentDir | Component::Prefix(_)))
    {
        return Err(invalid("保存した参照に不正な相対pathがあります"));
    }
    Ok(work.join(path))
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct ArchiveLocation {
    root: PathBuf,
    analysis_id: String,
}

pub(super) struct Archive {
    pub root: PathBuf,
    pub id: ContentHash,
}

fn archive_pointer(state: &Path, project: &str, id: ContentHash) -> PathBuf {
    state
        .join("analyses")
        .join(crate::util::project_component(project).as_ref())
        .join(format!("{}.json", id.to_hex()))
}

pub(super) fn register(
    state: &Path,
    work: &Path,
    project: &str,
    root: &Path,
    id: ContentHash,
) -> io::Result<()> {
    let member = ArchiveLocation {
        root: store_path(work, root)?,
        analysis_id: id.to_hex(),
    };
    let path = archive_pointer(state, project, id);
    write_json(&path, &member)
}

pub(super) fn lookup_analysis_id(
    state: &Path,
    work: &Path,
    project: &str,
    id: ContentHash,
) -> io::Result<Archive> {
    let reference = archive_pointer(state, project, id);
    if let Some(entry) = maybe_read::<ArchiveLocation>(&reference)? {
        let root = locate_analysis(work, &entry.root, &id.to_hex())?;
        if entry.analysis_id == id.to_hex()
            && root
                .join(id.to_hex())
                .join(otohane_io::analysis::FILE)
                .is_file()
        {
            return Ok(Archive { root, id });
        }
    }
    Err(invalid(
        "--map の analysis_id に対応する保存済み解析がありません",
    ))
}

pub(super) fn normalize_output_path(output: &Path) -> io::Result<PathBuf> {
    let absolute = if output.is_absolute() {
        output.to_path_buf()
    } else {
        std::env::current_dir()?.join(output)
    };
    let (ancestor, mut normalized) =
        crate::util::canonicalize_existing_ancestor(&absolute, |path| {
            let resolved = crate::util::if_present(path.canonicalize())?;
            if resolved.is_none() {
                path.file_name()
                    .ok_or_else(|| io::Error::other("work output has no basename"))?;
            }
            Ok(resolved)
        })?
        .ok_or_else(|| io::Error::other("work output has no existing ancestor"))?;
    for component in absolute
        .strip_prefix(ancestor)
        .map_err(invalid)?
        .components()
    {
        normalized.push(component);
    }
    Ok(normalized)
}

pub(super) fn lock_work_run_in(output: &Path) -> io::Result<otohane_persistence::AcquiredLock> {
    let normalized = normalize_output_path(output)?;
    let locks = otohane_io::work::state_dir(&normalized).join("locks");
    fs::create_dir_all(&locks)?;
    otohane_persistence::lock_exclusive(locks.join("work-run.lock"))
        .map_err(|error| io::Error::other(format!("work-run lock failed: {error}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn concurrent_attempt_writes_are_always_complete_json() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("attempt.json");
        let threads: Vec<_> = (0..8)
            .map(|writer| {
                let path = path.clone();
                std::thread::spawn(move || {
                    for iteration in 0..50 {
                        write_json(
                            &path,
                            &Attempt {
                                status: Status::Incomplete,
                                reasons: vec![OutcomeReason::BuildUnfinished],
                                error: Some(format!("{writer}:{iteration}")),
                            },
                        )
                        .unwrap();
                        let parsed: Attempt = read_json(&path).unwrap();
                        assert_eq!(parsed.status, Status::Incomplete);
                        assert_eq!(parsed.reasons, vec![OutcomeReason::BuildUnfinished]);
                    }
                })
            })
            .collect();
        for thread in threads {
            thread.join().unwrap();
        }
        let _: Attempt = read_json(&path).unwrap();
    }

    #[test]
    fn stored_paths_prefer_the_longest_local_suffix() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let work = root.join("work");
        let suffix = Path::new("edit/run/ledger.json");
        let external = root.join("scratch").join(suffix);
        let local = work.join(suffix);
        for path in [&external, &local, &work.join("ledger.json")] {
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, b"{}").unwrap();
        }
        assert_eq!(store_path(&work, &local).unwrap(), suffix);
        assert_eq!(store_path(&work, &external).unwrap(), external);
        assert_eq!(locate_file(&work, &external).unwrap(), local);
        assert_eq!(locate_file(&work, suffix).unwrap(), local);
        assert!(locate_file(&work, Path::new("../ledger.json")).is_err());
        fs::remove_file(&local).unwrap();
        fs::remove_file(work.join("ledger.json")).unwrap();
        assert_eq!(locate_file(&work, &external).unwrap(), external);
    }
}
