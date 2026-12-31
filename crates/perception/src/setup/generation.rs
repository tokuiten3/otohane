use crate::{Error, Result};
use std::{
    io::{ErrorKind, Read},
    path::{Path, PathBuf},
};

pub(crate) const RUNTIME_DIRECTORY_NAME: &str = "otohane-alignment";

pub(crate) const ACTIVE_RUNTIME: &str = "current-generation";

pub(crate) fn runtime_base(home: &Path) -> PathBuf {
    home.join("runtime").join(RUNTIME_DIRECTORY_NAME)
}

pub(crate) fn active_runtime_root(base: &Path) -> Result<PathBuf> {
    let active = base.join(ACTIVE_RUNTIME);
    let file = match otohane_persistence::open_source(&active) {
        Ok(file) => file,
        Err(otohane_persistence::Error::Io(e)) if e.kind() == ErrorKind::NotFound => {
            return Ok(base.to_path_buf());
        }
        Err(e) => return Err(e.into()),
    };
    let mut name = String::new();
    file.take(128).read_to_string(&mut name)?;
    let prefix = format!("{RUNTIME_DIRECTORY_NAME}-");
    let valid = name.strip_prefix(&prefix).is_some_and(|suffix| {
        suffix.len() == 36
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() || byte == b'-')
    });
    if !valid {
        return Err(Error::value("invalid alignment runtime generation"));
    }
    let generation = base.with_file_name(name);
    if !otohane_persistence::path_snapshot(&generation)?.is_dir() {
        return Err(Error::value(
            "alignment runtime generation must be a directory",
        ));
    }
    Ok(generation)
}
