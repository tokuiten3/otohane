use crate::{filesystem::resolve_input, invalid};
use std::{
    fs, io,
    path::{Component, Path, PathBuf},
};

pub(super) fn metadata_no_symlink(path: &Path) -> io::Result<fs::Metadata> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() {
        return Err(invalid(format!(
            "symlink is not allowed: {}",
            path.display()
        )));
    }
    Ok(metadata)
}

pub(super) fn reject_symlink(path: &Path) -> io::Result<()> {
    metadata_no_symlink(path).map(drop)
}

pub(super) fn exists_no_symlink(path: &Path) -> io::Result<bool> {
    match reject_symlink(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

pub(super) fn resolve_relative_no_symlink(base: &Path, rel: &Path) -> io::Result<PathBuf> {
    if rel.as_os_str().is_empty() {
        return Err(invalid("relative path must not be empty"));
    }
    if rel.is_absolute() {
        return Err(invalid(format!(
            "expected relative path, got absolute path: {}",
            rel.display()
        )));
    }
    let mut current = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => current.push(".."),
            Component::Normal(part) => {
                current = resolve_input(&current.join(part))?;
                reject_symlink(&current)?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got absolute path: {}",
                    rel.display()
                )));
            }
        }
    }
    reject_symlink(&current)?;
    Ok(current)
}

pub(super) fn portable_path(path: &Path) -> io::Result<String> {
    let mut segments = Vec::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => segments.push(".."),
            Component::Normal(part) => segments.push(
                part.to_str()
                    .ok_or_else(|| invalid("SE asset path is not valid UTF-8"))?,
            ),
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got: {}",
                    path.display()
                )));
            }
        }
    }
    if segments.is_empty() {
        return Err(invalid("empty SE asset path"));
    }
    Ok(segments.join("/"))
}

pub(super) fn parent_dir(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}
