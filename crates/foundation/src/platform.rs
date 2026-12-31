use std::{
    fs::{self, Metadata},
    io,
    path::{Component, Path, PathBuf},
};

#[cfg(unix)]
pub fn file_id(file: &fs::File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    Ok((m.dev(), m.ino()))
}
#[cfg(windows)]
pub use crate::windows::file_id;

pub fn path_id(path: &Path) -> io::Result<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let m = fs::metadata(path)?;
        Ok((m.dev(), m.ino()))
    }
    #[cfg(windows)]
    file_id(&crate::windows::open_entry(path)?)
}

pub fn link(m: &Metadata) -> bool {
    #[cfg(unix)]
    {
        m.is_symlink()
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        m.file_attributes() & windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT
            != 0
    }
}
pub fn has_no_link_component(path: &Path) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component);
        if matches!(component, Component::Normal(_))
            && fs::symlink_metadata(&current).is_ok_and(|meta| link(&meta))
        {
            return false;
        }
    }
    true
}
pub fn private_mode(path: impl AsRef<Path>, mode: u32) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode))
    }
    #[cfg(windows)]
    {
        let _ = mode;
        if link(&fs::symlink_metadata(path)?) {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        Ok(())
    }
}
pub fn create_private_dir_all(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}
pub fn executable(path: &Path) -> bool {
    let Ok(m) = path.metadata() else { return false };
    if !m.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        m.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    path.extension()
        .is_some_and(|s| s.eq_ignore_ascii_case("exe"))
}
pub fn program(name: &str) -> String {
    format!("{name}{}", std::env::consts::EXE_SUFFIX)
}
pub fn search(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|p| p.join(program(name)))
        .find(|p| executable(p))
}
pub fn resolve(name: &str) -> std::ffi::OsString {
    search(name)
        .map(PathBuf::into_os_string)
        .unwrap_or_else(|| program(name).into())
}

pub fn rename(from: impl AsRef<Path>, to: impl AsRef<Path>) -> io::Result<()> {
    #[cfg(unix)]
    {
        fs::rename(from, to)
    }
    #[cfg(windows)]
    {
        crate::windows::rename(from.as_ref(), to.as_ref(), false)
    }
}
