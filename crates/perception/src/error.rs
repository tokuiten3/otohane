use std::fmt;
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: String,
    pub message: String,
}
impl Error {
    pub fn new(kind: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            message: message.into(),
        }
    }
    pub fn signal(number: i32) -> Self {
        Self {
            kind: "Signal".into(),
            message: format!("termination signal {number}"),
        }
    }
    pub fn value(message: impl Into<String>) -> Self {
        Self::new("ValueError", message)
    }
    pub fn runtime(message: impl Into<String>) -> Self {
        Self::new("RuntimeError", message)
    }
}
impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.message.fmt(f)
    }
}
impl std::error::Error for Error {}
impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Self::new(
            match e.kind() {
                std::io::ErrorKind::TimedOut => "TimeoutError",
                std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::NotConnected
                | std::io::ErrorKind::AddrNotAvailable => "TransportUnavailable",
                _ => "OSError",
            },
            e.to_string(),
        )
    }
}
impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Self::value(e.to_string())
    }
}

impl From<otohane_plan::Error> for Error {
    fn from(e: otohane_plan::Error) -> Self {
        Self::value(e.to_string())
    }
}

impl From<otohane_persistence::Error> for Error {
    fn from(e: otohane_persistence::Error) -> Self {
        Self::new(
            match &e {
                otohane_persistence::Error::Io(_) => "OSError",
                otohane_persistence::Error::ImmutablePath(_) => "ImmutablePathError",
                otohane_persistence::Error::Persistence(_)
                | otohane_persistence::Error::SourceChanged { .. } => "PersistenceError",
                _ => "ValueError",
            },
            e.to_string(),
        )
    }
}

pub type Result<T = ()> = std::result::Result<T, Error>;
