use std::{
    fs::{self, File},
    io,
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

pub use otohane_persistence::{CopyMethod, CopyStrategy};

pub fn resolve_input(path: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(path) {
        Ok(_) => return Ok(path.to_owned()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => {
                let candidate = out.join(name);
                match fs::symlink_metadata(&candidate) {
                    Ok(_) => {
                        out.push(name);
                        continue;
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                let parent = if out.as_os_str().is_empty() {
                    Path::new(".")
                } else {
                    &out
                };
                let name = name.to_str().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "input path is not UTF-8")
                })?;
                let key: String = name.nfc().collect();
                let mut found = Vec::new();
                for entry in fs::read_dir(parent)? {
                    let name = entry?.file_name();
                    if name.to_str().is_some_and(|s| s.nfc().eq(key.chars())) {
                        found.push(name);
                    }
                }
                match found.as_slice() {
                    [one] => out.push(one),
                    [] => {
                        return Err(io::Error::new(
                            io::ErrorKind::NotFound,
                            format!("{}: no matching entry", path.display()),
                        ))
                    }
                    _ => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("{}: ambiguous normalized name", path.display()),
                        ))
                    }
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    Ok(out)
}
pub fn open_source(path: &Path) -> io::Result<File> {
    otohane_persistence::open_source(resolve_input(path)?.as_path()).map_err(Into::into)
}
fn destination(path: &Path) -> io::Result<PathBuf> {
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "destination has no basename")
    })?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    Ok(resolve_input(parent)?.join(name))
}
pub fn publish_file(
    path: &Path,
    writer: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let path = destination(path)?;
    otohane_persistence::publish_file(path, |f| writer(f).map_err(Into::into), 0o644)
        .map_err(Into::into)
}
pub fn publish_file_in(
    path: &Path,
    staging_parent: &Path,
    writer: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let path = destination(path)?;
    let staging_parent = resolve_input(staging_parent)?;
    otohane_persistence::publish_file_in(
        path,
        &staging_parent,
        |f| writer(f).map_err(Into::into),
        0o644,
    )
    .map_err(Into::into)
}
pub fn replace_file(
    path: &Path,
    staging_parent: &Path,
    writer: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let path = destination(path)?;
    let staging_parent = resolve_input(staging_parent)?;
    otohane_persistence::replace_file(&path, &staging_parent, |f| writer(f).map_err(Into::into))
        .map_err(Into::into)
}
pub fn publish_directory(
    path: &Path,
    writer: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let path = destination(path)?;
    otohane_persistence::publish_directory(path, |p| writer(p).map_err(Into::into))
        .map_err(Into::into)
}
pub fn clone_or_copy(
    source: &Path,
    destination_path: &Path,
    strategy: CopyStrategy,
) -> io::Result<CopyMethod> {
    let source = resolve_input(source)?;
    let destination_path = destination(destination_path)?;
    otohane_persistence::clone_or_copy_with_umask(&source, &destination_path, strategy, 0o644)
        .map_err(Into::into)
}
