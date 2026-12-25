use std::{fmt, io, path::PathBuf};

pub type Result<T = ()> = std::result::Result<T, Error>;

#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    Persistence(String),
    ImmutablePath(String),
    JsonDocument(String),
    Value(String),
    Callback(String),
    SourceChanged {
        path: PathBuf,
        operation: &'static str,
    },
}
#[derive(Debug)]
pub struct PublicationFailure {
    pub path: PathBuf,
    pub error: Error,
}

impl fmt::Display for PublicationFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "published {}, but completion failed: {}",
            self.path.display(),
            self.error
        )
    }
}

impl std::error::Error for PublicationFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.error)
    }
}

impl Error {
    pub(crate) fn after_publication(path: &std::path::Path, error: Self) -> Self {
        Self::Io(io::Error::other(PublicationFailure {
            path: path.to_path_buf(),
            error,
        }))
    }

    pub fn publication_failure(&self) -> Option<&PublicationFailure> {
        match self {
            Self::Io(error) => error.get_ref()?.downcast_ref(),
            _ => None,
        }
    }

    pub fn persistence(message: impl Into<String>) -> Self {
        Self::Persistence(message.into())
    }
    pub fn value(message: impl Into<String>) -> Self {
        Self::Value(message.into())
    }
    pub fn json(message: impl Into<String>) -> Self {
        Self::JsonDocument(message.into())
    }
    pub fn immutable(message: impl Into<String>) -> Self {
        Self::ImmutablePath(message.into())
    }
}
impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        match error {
            Error::Io(error) => error,
            error @ Error::SourceChanged { .. } => Self::other(error),
            error @ Error::ImmutablePath(_) => Self::new(io::ErrorKind::AlreadyExists, error),
            error => Self::new(io::ErrorKind::InvalidData, error),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => e.fmt(f),
            Self::Persistence(s)
            | Self::ImmutablePath(s)
            | Self::JsonDocument(s)
            | Self::Value(s)
            | Self::Callback(s) => s.fmt(f),
            Self::SourceChanged { path, operation } => {
                write!(f, "source changed while {operation}: {}", path.display())
            }
        }
    }
}
impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(e) => Some(e),
            _ => None,
        }
    }
}
