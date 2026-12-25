use super::{run, session, SoundcraftError};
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
    let parent = binary
        .parent()
        .ok_or("binary has no parent")?
        .to_string_lossy()
        .into_owned();
    let git = |root: &str, args: &[&str]| {
        let mut cmd = vec!["git".to_string(), "-C".to_string(), root.to_string()];
        cmd.extend(args.iter().map(|s| s.to_string()));
        run(&cmd)
    };
    let mut root = None;
    let mut commit = None;
    let mut dirty = None;
    if let Ok(top) = git(&parent, &["rev-parse", "--show-toplevel"]) {
        let top = top.trim().to_string();
        root = Some(top.clone());
        if let (Ok(c), Ok(d)) = (
            git(&top, &["rev-parse", "HEAD"]),
            git(&top, &["status", "--porcelain"]),
        ) {
            commit = Some(c.trim().to_string());
            dirty = Some(!d.trim().is_empty());
        }
    }
    Ok(BinaryIdentity {
        commit,
        binary_sha256: session::file_sha256_typed(&binary)?,
        binary_path: binary.to_string_lossy().into_owned(),
        checkout_dirty: dirty,
        checkout_root: root,
    })
}
