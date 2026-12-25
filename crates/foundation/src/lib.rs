pub mod audio;
pub mod clone_copy;
pub mod config;
mod diagnostics;
pub mod execution;
pub mod product_code;
pub mod single_flight;
pub use diagnostics::quoted;
pub mod tempspace;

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
    pub fn value(message: impl Into<String>) -> Self {
        Self::new("ValueError", message)
    }
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}
impl std::error::Error for Error {}
pub type Result<T = ()> = std::result::Result<T, Error>;

pub mod platform;
#[cfg(windows)]
pub mod windows;
