use std::{
    env, fs,
    io::{self, Write},
    path::{Path, PathBuf},
};

pub fn machine_home() -> io::Result<PathBuf> {
    let home = match env::var_os("OTOHANE_HOME").filter(|home| !home.is_empty()) {
        Some(home) => PathBuf::from(home),
        #[cfg(windows)]
        None => crate::windows::local_home()?,
        #[cfg(unix)]
        None => crate::tempspace::home_dir()?.join(".otohane"),
    };
    if !home.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "OTOHANE_HOME must be absolute",
        ));
    }
    Ok(home)
}

#[derive(Clone, Copy)]
pub enum Resource {
    Vocabulary,
    EditingProfile,
}

impl Resource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vocabulary => "vocabulary.toml",
            Self::EditingProfile => "editing-profile.v1.json",
        }
    }

    pub fn embedded(self) -> &'static [u8] {
        match self {
            Self::Vocabulary => include_bytes!("../../resources/vocabulary.toml"),
            Self::EditingProfile => include_bytes!("../../resources/editing-profile.v1.json"),
        }
    }

    pub fn resolve(self) -> Result<PathBuf, String> {
        let hint = |e: String| {
            format!(
                "{}: {e}; run otohane install or check OTOHANE_HOME/config/{}",
                self.name(),
                self.name()
            )
        };
        let locate = || -> io::Result<Option<PathBuf>> {
            let home = machine_home()?;
            let config = home.join("config");
            let installed = config.join(self.name());
            for path in [&home, &config, &installed] {
                match fs::symlink_metadata(path) {
                    Ok(m) if crate::platform::link(&m) => {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            format!("unsafe link: {}", path.display()),
                        ))
                    }
                    Ok(_) => (),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                    Err(e) => return Err(e),
                }
            }
            Ok(Some(installed))
        };
        if let Some(path) = locate().map_err(|e| hint(e.to_string()))? {
            return match fs::symlink_metadata(&path) {
                Ok(m) if m.is_file() && !crate::platform::link(&m) => Ok(path),
                Ok(_) => Err(hint(format!("not a regular file: {}", path.display()))),
                Err(e) => Err(hint(format!("{}: {e}", path.display()))),
            };
        }
        materialize_embedded(self).map_err(|e| hint(e.to_string()))
    }
}

fn materialize_embedded(resource: Resource) -> io::Result<PathBuf> {
    let temp = crate::tempspace::resolve_temp_root(None)?;
    let dir = temp.join("defaults");
    fs::create_dir_all(&dir)?;
    if let Ok(m) = fs::symlink_metadata(&dir) {
        if crate::platform::link(&m) || !m.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("unsafe defaults directory: {}", dir.display()),
            ));
        }
    }
    let path = dir.join(resource.name());
    let expected = resource.embedded();
    if is_matching_regular_file(&path, expected)? {
        return Ok(path);
    }
    let mut temp_file = tempfile::NamedTempFile::new_in(&dir)?;
    temp_file.write_all(expected)?;
    temp_file.as_file().sync_all()?;
    match temp_file.persist(&path) {
        Ok(_) => Ok(path),
        Err(err) => {
            if is_matching_regular_file(&path, expected)? {
                Ok(path)
            } else {
                Err(err.error)
            }
        }
    }
}

fn is_matching_regular_file(path: &Path, expected: &[u8]) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(m) if crate::platform::link(&m) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unsafe link: {}", path.display()),
        )),
        Ok(m) if m.is_file() => Ok(fs::read(path).ok().as_deref() == Some(expected)),
        Ok(_) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("not a regular file: {}", path.display()),
        )),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}
