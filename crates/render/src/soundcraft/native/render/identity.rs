use super::{session, SoundcraftError};
use serde::Serialize;
use std::path::Path;

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct BinaryIdentity {
    pub commit: Option<String>,
    pub binary_sha256: String,
    pub binary_path: String,
    pub checkout_dirty: Option<bool>,
    pub checkout_root: Option<String>,
}

pub(super) fn binary_identity_typed(binary: &Path) -> Result<BinaryIdentity, SoundcraftError> {
    let binary = session::absolute_typed(&binary.to_string_lossy())?;
    let binary_name = binary
        .file_name()
        .ok_or("SoundCraft binary path has no file name")?
        .to_string_lossy()
        .into_owned();
    Ok(BinaryIdentity {
        commit: None,
        binary_sha256: session::file_sha256_typed(&binary)?,
        binary_path: binary_name,
        checkout_dirty: None,
        checkout_root: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn binary_identity_hashes_binary_without_git_or_host_path() {
        let dir = tempfile::tempdir().unwrap();
        let binary = dir.path().join("soundcraft");
        std::fs::write(&binary, b"fake-binary").unwrap();
        let id = binary_identity_typed(&binary).unwrap();
        assert_eq!(id.commit, None);
        assert_eq!(id.checkout_dirty, None);
        assert_eq!(id.checkout_root, None);
        assert_eq!(id.binary_path, "soundcraft");
        assert_eq!(id.binary_sha256.len(), 64);
    }
}
