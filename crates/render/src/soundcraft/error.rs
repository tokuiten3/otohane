use std::path::{Path, PathBuf};

#[derive(Debug)]
pub enum SoundcraftError {
    Io {
        source: std::io::Error,
        path: Option<PathBuf>,
    },
    Command {
        code: i32,
        stderr: String,
    },
    Contract(String),
}

impl SoundcraftError {
    pub(super) fn io_path(source: std::io::Error, path: &Path) -> Self {
        Self::Io {
            source,
            path: Some(path.to_path_buf()),
        }
    }
}

impl From<std::io::Error> for SoundcraftError {
    fn from(source: std::io::Error) -> Self {
        Self::Io { source, path: None }
    }
}

impl From<serde_json::Error> for SoundcraftError {
    fn from(error: serde_json::Error) -> Self {
        Self::Contract(error.to_string())
    }
}

impl From<String> for SoundcraftError {
    fn from(reason: String) -> Self {
        Self::Contract(reason)
    }
}

impl From<&str> for SoundcraftError {
    fn from(reason: &str) -> Self {
        Self::Contract(reason.into())
    }
}

impl std::fmt::Display for SoundcraftError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io {
                source,
                path: Some(path),
            } => write!(f, "{}: {source}", path.display()),
            Self::Io { source, .. } => source.fmt(f),
            Self::Command { code, stderr } => {
                write!(f, "SoundCraft command failed ({code}): {stderr}")
            }
            Self::Contract(reason) => f.write_str(reason),
        }
    }
}

impl std::error::Error for SoundcraftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_the_path_only_when_it_is_known() {
        let io = || std::io::Error::other("disk failure");
        let json = || serde_json::from_str::<bool>("{").unwrap_err();
        let command = SoundcraftError::Command {
            code: 3,
            stderr: "no plug-in".into(),
        };
        for (error, expected) in [
            (io().into(), "disk failure".into()),
            (
                SoundcraftError::io_path(io(), Path::new("program.scraft")),
                "program.scraft: disk failure".into(),
            ),
            (json().into(), json().to_string()),
            (command, "SoundCraft command failed (3): no plug-in".into()),
            ("invalid tracks".into(), "invalid tracks".into()),
        ] {
            assert_eq!(error.to_string(), expected);
        }
    }
}
