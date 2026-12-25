extern crate self as otohane_persistence;
pub mod error;
pub mod filesystem;
pub mod json;
pub use error::{Error, PublicationFailure, Result};
pub use filesystem::*;
pub use json::*;

pub const COPY_CHUNK_BYTES: usize = 1024 * 1024;
pub type FaultHook<'a> = dyn Fn(&str) -> Result<()> + 'a;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileDigest {
    pub sha256: String,
    pub size_bytes: u64,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    pub device: u64,
    pub inode: u64,
    pub size_bytes: u64,
    pub mtime_ns: i128,
    pub ctime_ns: i128,
}
