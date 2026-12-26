use std::{env, io, path::PathBuf};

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
}

impl Resource {
    pub fn name(self) -> &'static str {
        match self {
            Self::Vocabulary => "vocabulary.toml",
        }
    }

    pub fn embedded(self) -> &'static [u8] {
        match self {
            Self::Vocabulary => include_bytes!("../../resources/vocabulary.toml"),
        }
    }
}
