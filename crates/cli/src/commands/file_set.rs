use super::invalid;
use otohane_persistence::{durable_mkdirs, lock_directory, open_source, sha256_stable_file};
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Read},
    path::{Component, Path, PathBuf},
};

const JOURNAL: &str = "publication.json";

pub(super) type Inventory = BTreeMap<PathBuf, Option<ContentHash>>;

pub(super) struct Layout {
    pub pending: &'static str,
    pub inventory: fn(&Path) -> io::Result<Inventory>,
    pub order: fn(&Path) -> Option<u8>,
    pub legacy_journal: bool,
}

pub(super) struct FileSet {
    root: PathBuf,
    stage: tempfile::TempDir,
    _lock: File,
    previous: Inventory,
    layout: Layout,
    allowed: Option<BTreeSet<PathBuf>>,
}

#[derive(Serialize, Deserialize)]
struct Entry {
    path: PathBuf,
    sha256: ContentHash,
    previous: Option<ContentHash>,
}

#[derive(Serialize, Deserialize)]
struct Journal {
    publish: Vec<Entry>,
    retire: Vec<Entry>,
}

#[derive(Deserialize)]
struct LegacyJournal {
    publish: Vec<PathBuf>,
    retire: Vec<PathBuf>,
}

pub(super) fn existing_hash(path: &Path) -> io::Result<Option<ContentHash>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => ContentHash::parse_hex(&sha256_stable_file(path)?)
            .map(Some)
            .map_err(invalid),
        Ok(_) => Err(invalid(format!(
            "通常ファイル以外の出力先です: {}",
            path.display()
        ))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn sync_dir(path: &Path) -> io::Result<()> {
    otohane_persistence::sync_directory(path)
}

fn parent(path: &Path) -> io::Result<&Path> {
    path.parent()
        .ok_or_else(|| invalid("出力の親ディレクトリがありません"))
}

impl Layout {
    fn destination(&self, root: &Path, relative: &Path) -> io::Result<PathBuf> {
        if (self.order)(relative).is_none()
            || !relative
                .components()
                .all(|part| matches!(part, Component::Normal(_)))
        {
            return Err(invalid(format!(
                "公開用の出力パスが不正です: {}",
                relative.display()
            )));
        }
        let dest = root.join(relative);
        let mut ancestors = relative
            .ancestors()
            .skip(1)
            .filter(|p| !p.as_os_str().is_empty())
            .collect::<Vec<_>>();
        while let Some(path) = ancestors.pop() {
            durable_mkdirs(root.join(path), 0o755)?;
        }
        Ok(dest)
    }
}

impl FileSet {
    pub(super) fn begin<'a>(
        out: &Path,
        layout: Layout,
        inputs: impl IntoIterator<Item = &'a Path>,
        allowed: Option<BTreeSet<PathBuf>>,
    ) -> io::Result<Self> {
        durable_mkdirs(out, 0o755)?;
        let root = fs::canonicalize(out)?;
        let lock = lock_directory(&root)?;
        let pending = root.join(layout.pending);
        check_directory(&root, allowed.as_ref(), &pending)?;
        let inputs = inputs
            .into_iter()
            .map(|path| {
                let source = fs::canonicalize(path)?;
                if source.starts_with(&pending) {
                    return Err(invalid(format!(
                        "入力が公開途中のディレクトリ内にあります: {}",
                        path.display()
                    )));
                }
                otohane_foundation::platform::path_id(&source)
            })
            .collect::<io::Result<BTreeSet<_>>>()?;
        let protect = |relative: &Path| -> io::Result<()> {
            let path = layout.destination(&root, relative)?;
            match fs::symlink_metadata(&path) {
                Ok(_) if inputs.contains(&otohane_foundation::platform::path_id(&path)?) => {
                    Err(invalid(format!(
                        "入力と公開済み出力が重複します: {}",
                        path.display()
                    )))
                }
                Ok(_) => Ok(()),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e),
            }
        };
        match fs::symlink_metadata(&pending) {
            Ok(m) if m.is_dir() => {
                let mut bytes = Vec::new();
                open_source(&pending.join(JOURNAL))?.read_to_end(&mut bytes)?;
                let journal = match serde_json::from_slice::<Journal>(&bytes) {
                    Ok(journal) => journal,
                    Err(_) if layout.legacy_journal => legacy(&layout, &root, &pending, &bytes)?,
                    Err(error) => return Err(error.into()),
                };
                for entry in journal.publish.iter().chain(&journal.retire) {
                    protect(&entry.path)?;
                }
                journal.finish(&layout, &root, &pending)?;
            }
            Ok(_) => return Err(invalid("公開用の一時パスが使用中です")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        let previous = (layout.inventory)(&root)?;
        for path in previous.keys() {
            protect(path)?;
        }
        let stage = tempfile::Builder::new()
            .prefix(".otohane-delivery-")
            .tempdir_in(&root)?;
        Ok(Self {
            root,
            stage,
            _lock: lock,
            previous,
            layout,
            allowed,
        })
    }

    pub(super) fn directory(&self) -> &Path {
        self.stage.path()
    }

    pub(super) fn commit(self) -> io::Result<()> {
        let stage = self.directory();
        check_directory(&self.root, self.allowed.as_ref(), stage)?;
        let current = (self.layout.inventory)(stage)?;
        if current.is_empty() {
            return Err(invalid("公開用レポートが生成されていません"));
        }
        let mut publish = Vec::with_capacity(current.len());
        let mut directories = BTreeSet::new();
        for (path, expected) in &current {
            let staged = stage.join(path);
            otohane_persistence::sync_regular(&staged)?;
            directories.extend(
                staged
                    .ancestors()
                    .skip(1)
                    .take_while(|p| *p != stage)
                    .map(Path::to_owned),
            );
            let sha256 = ContentHash::parse_hex(&sha256_stable_file(&staged)?).map_err(invalid)?;
            if expected.is_some_and(|expected| expected != sha256) {
                return Err(changed(&staged));
            }
            let dest = self.layout.destination(&self.root, path)?;
            let previous = self.check_previous(path, &dest, Some(sha256))?;
            publish.push(Entry {
                path: path.clone(),
                sha256,
                previous,
            });
        }
        let mut retire = Vec::new();
        for path in self.previous.keys().filter(|p| !current.contains_key(*p)) {
            let dest = self.layout.destination(&self.root, path)?;
            if !self.layout.legacy_journal && self.previous[path].is_none() {
                continue;
            }
            if let Some(sha256) = self.check_previous(path, &dest, None)? {
                retire.push(Entry {
                    path: path.clone(),
                    sha256,
                    previous: None,
                });
            }
        }
        publish.sort_by_key(|entry| (self.layout.order)(&entry.path));
        let plan = Journal { publish, retire };
        let journal = File::create_new(stage.join(JOURNAL))?;
        serde_json::to_writer(&journal, &plan)?;
        journal.sync_all()?;
        for directory in directories.into_iter().rev() {
            sync_dir(&directory)?;
        }
        sync_dir(stage)?;
        let pending = self.root.join(self.layout.pending);
        otohane_foundation::platform::rename(stage, &pending)?;
        sync_dir(&self.root)?;
        plan.finish(&self.layout, &self.root, &pending)
    }

    fn check_previous(
        &self,
        path: &Path,
        dest: &Path,
        next: Option<ContentHash>,
    ) -> io::Result<Option<ContentHash>> {
        let actual = existing_hash(dest)?;
        if let Some(hash) = actual {
            match self.previous.get(path) {
                Some(Some(expected)) if *expected == hash => {}
                Some(None) if self.layout.legacy_journal || next == Some(hash) => {}
                _ => return Err(changed(dest)),
            }
        }
        Ok(actual)
    }
}

fn check_directory(
    root: &Path,
    allowed: Option<&BTreeSet<PathBuf>>,
    staging: &Path,
) -> io::Result<()> {
    if let Some(allowed) = allowed {
        for entry in fs::read_dir(root)? {
            let entry = entry?;
            let name = entry.file_name();
            if name != ".DS_Store" && entry.path() != staging && !allowed.contains(Path::new(&name))
            {
                return Err(invalid(format!(
                    "--out に抜粋の出力でないファイルがあります: {}",
                    name.to_string_lossy()
                )));
            }
        }
    }
    Ok(())
}

fn changed(path: &Path) -> io::Error {
    io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "既存ファイルの所有または内容を確認できません: {}",
            path.display()
        ),
    )
}

impl Journal {
    fn finish(&self, layout: &Layout, root: &Path, pending: &Path) -> io::Result<()> {
        let mut paths = BTreeSet::new();
        let mut publish = Vec::new();
        let mut retire = Vec::new();
        for entry in &self.publish {
            let dest = layout.destination(root, &entry.path)?;
            let staged = layout.destination(pending, &entry.path)?;
            let actual = existing_hash(&dest)?;
            if !paths.insert(&entry.path)
                || existing_hash(&staged)?.is_some_and(|hash| hash != entry.sha256)
                || (actual != Some(entry.sha256) && (actual != entry.previous || !staged.is_file()))
            {
                return Err(changed(&dest));
            }
            publish.push((entry, staged, dest));
        }
        for entry in &self.retire {
            let dest = layout.destination(root, &entry.path)?;
            if !paths.insert(&entry.path)
                || existing_hash(&dest)?.is_some_and(|hash| hash != entry.sha256)
            {
                return Err(changed(&dest));
            }
            retire.push((entry, dest));
        }
        let mut retire = Some(retire);
        for (entry, staged, dest) in publish {
            if (layout.order)(&entry.path).is_some_and(|order| order > 0) {
                retire_files(retire.take())?;
            }
            let actual = existing_hash(&dest)?;
            if actual != Some(entry.sha256) {
                if actual != entry.previous {
                    return Err(changed(&dest));
                }
                if actual.is_some() {
                    otohane_foundation::platform::rename(&staged, &dest)?;
                } else {
                    let staged = tempfile::TempPath::try_from_path(staged.clone())?;
                    if let Err(error) = staged.persist_noclobber(&dest) {
                        let mut staged = error.path;
                        staged.disable_cleanup(true);
                        return Err(error.error);
                    }
                }
            }
            sync_dir(parent(&dest)?)?;
            sync_dir(parent(&staged)?)?;
        }
        retire_files(retire)?;
        let trash = tempfile::tempdir_in(root)?;
        otohane_foundation::platform::rename(pending, trash.path().join("done"))?;
        sync_dir(trash.path())?;
        sync_dir(root)?;
        Ok(())
    }
}

fn retire_files(retire: Option<Vec<(&Entry, PathBuf)>>) -> io::Result<()> {
    for (entry, path) in retire.into_iter().flatten() {
        if let Some(actual) = existing_hash(&path)? {
            if actual != entry.sha256 {
                return Err(changed(&path));
            }
            fs::remove_file(&path)?;
        }
        sync_dir(parent(&path)?)?;
    }
    Ok(())
}

fn legacy(layout: &Layout, root: &Path, pending: &Path, bytes: &[u8]) -> io::Result<Journal> {
    let old: LegacyJournal = serde_json::from_slice(bytes)?;
    let previous_inventory = (layout.inventory)(root)?;
    let staged_inventory = (layout.inventory)(pending)?;
    let report_published = staged_inventory.is_empty();
    let published = if report_published {
        &previous_inventory
    } else {
        &staged_inventory
    };
    if old.publish.iter().collect::<BTreeSet<_>>() != published.keys().collect() {
        return Err(invalid("公開途中の split レポートが出力一覧と一致しません"));
    }
    let mut publish = Vec::new();
    for path in old.publish {
        let dest = layout.destination(root, &path)?;
        let staged = pending.join(&path);
        let previous = existing_hash(&dest)?;
        let expected = published.get(&path).ok_or_else(|| changed(&dest))?;
        let sha256 = match (expected, existing_hash(&staged)?, previous) {
            (Some(expected), staged, _) if staged.is_none_or(|hash| hash == *expected) => *expected,
            (None, Some(staged), _) => staged,
            (None, None, Some(actual)) => actual,
            _ => return Err(changed(&dest)),
        };
        if previous.is_some_and(|hash| {
            hash != sha256
                && previous_inventory
                    .get(&path)
                    .is_none_or(|expected| expected.is_some_and(|expected| expected != hash))
        }) {
            return Err(changed(&dest));
        }
        publish.push(Entry {
            path,
            sha256,
            previous,
        });
    }
    let mut retire = Vec::new();
    for path in old.retire {
        let dest = layout.destination(root, &path)?;
        if let Some(sha256) = existing_hash(&dest)? {
            // The legacy report was published before retirement. Once replaced,
            // only the legacy journal still records ownership of the old clips.
            if (layout.order)(&path) != Some(0)
                || (!report_published
                    && previous_inventory
                        .get(&path)
                        .is_none_or(|hash| hash.is_some_and(|expected| expected != sha256)))
            {
                return Err(changed(&dest));
            }
            retire.push(Entry {
                path,
                sha256,
                previous: None,
            });
        }
    }
    Ok(Journal { publish, retire })
}
