use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    Value,
    Runtime,
    Os,
    Timeout,
    TransportUnavailable,
    Persistence,
    ImmutablePath,
    Url,
    Http,
    FileNotFound,
    Signal,
    BatchCancelled,
    StageTimeout,
    ChildReaped,
    RuntimeUnavailable,
    InvalidPerceptionReplay,
    ReplayResultChanged,
    CloudAsrUnavailable,
    CloudAsrAuth,
    CloudAsrConfig,
    CloudAsrRejected,
    CloudAsrRequest,
    UnsafeHome,
    UnsafeTempRoot,
    UnsafeRootAlias,
    UnsafeRootOverlap,
    UnsafePermissions,
    InvalidMachine,
    SetupBusy,
}
impl ErrorKind {
    pub fn code(self) -> &'static str {
        match self {
            Self::Value => "ValueError",
            Self::Runtime => "RuntimeError",
            Self::Os => "OSError",
            Self::Timeout => "TimeoutError",
            Self::TransportUnavailable => "TransportUnavailable",
            Self::Persistence => "PersistenceError",
            Self::ImmutablePath => "ImmutablePathError",
            Self::Url => "URLError",
            Self::Http => "HTTPError",
            Self::FileNotFound => "FileNotFoundError",
            Self::Signal => "Signal",
            Self::BatchCancelled => "BatchCancelled",
            Self::StageTimeout => "StageTimeout",
            Self::ChildReaped => "ChildReaped",
            Self::RuntimeUnavailable => "RuntimeUnavailable",
            Self::InvalidPerceptionReplay => "InvalidPerceptionReplay",
            Self::ReplayResultChanged => "ReplayResultChanged",
            Self::CloudAsrUnavailable => "cloud_asr_unavailable",
            Self::CloudAsrAuth => "cloud_asr_auth_error",
            Self::CloudAsrConfig => "cloud_asr_config_error",
            Self::CloudAsrRejected => "cloud_asr_rejected",
            Self::CloudAsrRequest => "cloud_asr_request_error",
            Self::UnsafeHome => "unsafe_home",
            Self::UnsafeTempRoot => "unsafe_temp_root",
            Self::UnsafeRootAlias => "unsafe_root_alias",
            Self::UnsafeRootOverlap => "unsafe_root_overlap",
            Self::UnsafePermissions => "unsafe_permissions",
            Self::InvalidMachine => "invalid_machine",
            Self::SetupBusy => "setup_busy",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error {
    pub kind: ErrorKind,
    pub message: String,
}
impl Error {
    pub fn new(kind: ErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }
    pub fn signal(number: i32) -> Self {
        Self::new(ErrorKind::Signal, format!("termination signal {number}"))
    }
    pub fn value(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Value, message)
    }
    pub fn runtime(message: impl Into<String>) -> Self {
        Self::new(ErrorKind::Runtime, message)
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
                std::io::ErrorKind::TimedOut => ErrorKind::Timeout,
                std::io::ErrorKind::ConnectionRefused
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::NotConnected
                | std::io::ErrorKind::AddrNotAvailable => ErrorKind::TransportUnavailable,
                _ => ErrorKind::Os,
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
                otohane_persistence::Error::Io(_) => ErrorKind::Os,
                otohane_persistence::Error::ImmutablePath(_) => ErrorKind::ImmutablePath,
                otohane_persistence::Error::Persistence(_)
                | otohane_persistence::Error::SourceChanged { .. } => ErrorKind::Persistence,
                _ => ErrorKind::Value,
            },
            e.to_string(),
        )
    }
}

pub type Result<T = ()> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_that_json_reports_expose_stay_stable() {
        for (kind, code) in [
            (ErrorKind::UnsafeHome, "unsafe_home"),
            (ErrorKind::UnsafeTempRoot, "unsafe_temp_root"),
            (ErrorKind::UnsafeRootAlias, "unsafe_root_alias"),
            (ErrorKind::UnsafeRootOverlap, "unsafe_root_overlap"),
            (ErrorKind::UnsafePermissions, "unsafe_permissions"),
            (ErrorKind::InvalidMachine, "invalid_machine"),
            (ErrorKind::SetupBusy, "setup_busy"),
            (ErrorKind::CloudAsrUnavailable, "cloud_asr_unavailable"),
            (ErrorKind::CloudAsrAuth, "cloud_asr_auth_error"),
            (ErrorKind::CloudAsrConfig, "cloud_asr_config_error"),
            (ErrorKind::CloudAsrRejected, "cloud_asr_rejected"),
            (ErrorKind::CloudAsrRequest, "cloud_asr_request_error"),
            (ErrorKind::RuntimeUnavailable, "RuntimeUnavailable"),
            (ErrorKind::StageTimeout, "StageTimeout"),
            (ErrorKind::BatchCancelled, "BatchCancelled"),
            (ErrorKind::Signal, "Signal"),
        ] {
            assert_eq!(kind.code(), code);
        }
    }
}
