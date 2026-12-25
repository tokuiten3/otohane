use super::{parent, validate_destination_path, Error, Result};
use crate::FileIdentity;
use otohane_foundation::windows::{file_id, open_entry};
use std::{
    fs::{self, File},
    io,
    path::Path,
};

#[derive(Clone, Debug)]
pub struct Metadata {
    raw: fs::Metadata,
    pub(super) identity: FileIdentity,
}
impl std::ops::Deref for Metadata {
    type Target = fs::Metadata;
    fn deref(&self) -> &Self::Target {
        &self.raw
    }
}
pub(super) fn snapshot(file: &File) -> io::Result<Metadata> {
    let raw = file.metadata()?;
    let (device, inode) = file_id(file)?;
    let (mtime_ns, ctime_ns) = otohane_foundation::windows::times(file)?;
    Ok(Metadata {
        identity: FileIdentity {
            device,
            inode,
            size_bytes: raw.len(),
            mtime_ns,
            ctime_ns,
        },
        raw,
    })
}
pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    let file = open_entry(path)?;
    if !file.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    Ok(file)
}
pub(super) struct NamedEntry<'a> {
    pub(super) path: &'a Path,
    directory: File,
}
impl<'a> NamedEntry<'a> {
    pub(super) fn open(path: &'a Path) -> Result<Self> {
        validate_destination_path(path)?;
        Ok(Self {
            path,
            directory: open_directory(parent(path))?,
        })
    }
    fn check_parent(&self) -> io::Result<()> {
        if file_id(&self.directory)? != file_id(&open_directory(parent(self.path))?)? {
            return Err(io::Error::other("publication directory changed"));
        }
        Ok(())
    }
    pub(super) fn require_regular_or_missing(&self) -> Result<()> {
        match open_entry(self.path) {
            Ok(f) if f.metadata()?.is_file() => Ok(()),
            Ok(_) => Err(Error::persistence("destination is not regular")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e.into()),
        }
    }
    pub(super) fn require_descriptor(&self, file: &File) -> Result<()> {
        if file_id(file)? != file_id(&open_entry(self.path)?)? {
            return Err(Error::persistence("staged entry changed"));
        }
        Ok(())
    }
    pub(super) fn rename(&self, to: &Self, exclusive: bool) -> io::Result<()> {
        self.check_parent()?;
        to.check_parent()?;
        otohane_foundation::windows::rename(self.path, to.path, exclusive)
    }
    pub(super) fn sync_parents(&self, to: &Self) -> io::Result<()> {
        self.check_parent()?;
        to.check_parent()
    }
}
