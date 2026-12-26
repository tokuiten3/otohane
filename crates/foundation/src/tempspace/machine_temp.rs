use super::{expand_current_user, normalize_directory_path};
#[cfg(unix)]
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::{
    fmt, io,
    path::{Component, Path, PathBuf},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MachineTempLayoutError {
    pub code: String,
    pub reason: String,
}

impl MachineTempLayoutError {
    pub fn new(code: impl Into<String>, reason: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            reason: reason.into(),
        }
    }
}

impl fmt::Display for MachineTempLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.reason)
    }
}

impl std::error::Error for MachineTempLayoutError {}

#[derive(Debug)]
pub enum Error {
    Layout(MachineTempLayoutError),
    Io(io::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layout(err) => err.fmt(f),
            Self::Io(err) => err.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Layout(err) => Some(err),
            Self::Io(err) => Some(err),
        }
    }
}

impl From<MachineTempLayoutError> for Error {
    fn from(value: MachineTempLayoutError) -> Self {
        Self::Layout(value)
    }
}

impl From<io::Error> for Error {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

#[cfg(windows)]
fn double_root(_: &Path) -> bool {
    false
}
#[cfg(unix)]
fn double_root(p: &Path) -> bool {
    let b = p.as_os_str().as_bytes();
    b.starts_with(b"//") && !b.starts_with(b"///")
}

pub fn absolute(path: impl AsRef<Path>) -> Result<PathBuf, Error> {
    let path = expand_current_user(path.as_ref())?;
    let path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut result = PathBuf::new();
    for part in path.components() {
        match part {
            Component::Normal(value) => result.push(value),
            Component::ParentDir => {
                result.pop();
            }
            Component::Prefix(_) | Component::RootDir => result.push(part.as_os_str()),
            Component::CurDir => (),
        }
    }
    #[cfg(unix)]
    if double_root(&path) {
        let mut twice = vec![b'/'];
        twice.extend_from_slice(result.as_os_str().as_bytes());
        result = PathBuf::from(std::ffi::OsString::from_vec(twice));
    }
    Ok(result)
}

pub fn overlaps(left: &Path, right: &Path) -> bool {
    if double_root(left) != double_root(right) || left.is_absolute() != right.is_absolute() {
        return false;
    }
    let left: Vec<_> = left
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    let right: Vec<_> = right
        .components()
        .filter(|c| *c != Component::CurDir)
        .collect();
    #[cfg(windows)]
    {
        left.iter().zip(&right).all(|(a, b)| {
            a.as_os_str().to_string_lossy().to_lowercase()
                == b.as_os_str().to_string_lossy().to_lowercase()
        })
    }
    #[cfg(unix)]
    {
        left.starts_with(&right) || right.starts_with(&left)
    }
}

pub fn require_disjoint_machine_temp_roots(
    home: impl AsRef<Path>,
    temp_root: impl AsRef<Path>,
) -> Result<(PathBuf, PathBuf), Error> {
    let checked_root = |path: &Path| -> Result<PathBuf, Error> {
        match normalize_directory_path(&expand_current_user(path)?) {
            Ok(path) => Ok(path),
            Err(e) if e.raw_os_error() == Some(libc::ELOOP) => Err(MachineTempLayoutError::new(
                "unsafe_root_alias",
                "OTOHANE_HOME and OTOHANE_TEMP_ROOT must not use an existing symlink prefix",
            )
            .into()),
            Err(e) => Err(e.into()),
        }
    };
    let home = checked_root(home.as_ref())?;
    let temp = checked_root(temp_root.as_ref())?;
    let home_ancestors = directory_ancestors(&home)?;
    let temp_ancestors = directory_ancestors(&temp)?;
    let common = home_ancestors.iter().find_map(|left| {
        temp_ancestors
            .iter()
            .find(|right| left.identity == right.identity)
            .map(|right| (left, right))
    });
    let overlap = common.is_some_and(|(left, right)| {
        overlaps(left.suffix, right.suffix)
            || case_alias_overlap(left.directory, left.suffix, right.suffix)
    });
    if overlap {
        return Err(MachineTempLayoutError::new(
            "unsafe_root_overlap",
            "OTOHANE_HOME and OTOHANE_TEMP_ROOT must be disjoint",
        )
        .into());
    }
    Ok((home, temp))
}

struct DirectoryAncestor<'a> {
    identity: (u64, u64),
    directory: &'a Path,
    suffix: &'a Path,
}

#[cfg(target_os = "macos")]
fn case_alias_overlap(directory: &Path, left: &Path, right: &Path) -> bool {
    let shared_components_match = left.components().zip(right.components()).all(|(a, b)| {
        a.as_os_str()
            .as_bytes()
            .eq_ignore_ascii_case(b.as_os_str().as_bytes())
    });
    if !shared_components_match {
        return false;
    }
    let Ok(directory) = std::ffi::CString::new(directory.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: directory is a live NUL-terminated string for pathconf to read.
    let case_sensitive = unsafe { libc::pathconf(directory.as_ptr(), libc::_PC_CASE_SENSITIVE) };
    case_sensitive != 1
}

#[cfg(not(target_os = "macos"))]
fn case_alias_overlap(_directory: &Path, _left: &Path, _right: &Path) -> bool {
    false
}

fn directory_ancestors(path: &Path) -> io::Result<Vec<DirectoryAncestor<'_>>> {
    let mut ancestors = Vec::new();
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) if metadata.is_dir() => {
                let suffix = path.strip_prefix(ancestor).map_err(io::Error::other)?;
                ancestors.push(DirectoryAncestor {
                    identity: crate::platform::path_id(ancestor)?,
                    directory: ancestor,
                    suffix,
                });
            }
            Ok(_) => return Err(io::Error::from_raw_os_error(libc::ENOTDIR)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(ancestors)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
    #[test]
    fn disjoint_missing_paths_and_symlink_prefixes() {
        let root = tempfile::tempdir().unwrap();
        let canonical = root.path().canonicalize().unwrap();
        let a = canonical.join("machine");
        let b = canonical.join("tmp");
        assert_eq!(
            require_disjoint_machine_temp_roots(canonical.join("not-yet/../machine"), &b).unwrap(),
            (a.clone(), b.clone())
        );
        assert!(
            matches!(require_disjoint_machine_temp_roots(&a, a.join("child")), Err(Error::Layout(e)) if e.code == "unsafe_root_overlap")
        );
        std::os::unix::fs::symlink("missing", &b).unwrap();
        assert!(
            matches!(require_disjoint_machine_temp_roots(&a, b.join("child")), Err(Error::Layout(e)) if e.code == "unsafe_root_alias")
        );
    }
    #[cfg(windows)]
    #[test]
    fn drive_and_unc_roots_are_not_discarded() {
        for path in [r"C:\Audio\File", r"\\server\share\Audio"] {
            assert_eq!(absolute(path).unwrap(), Path::new(path));
        }
        assert!(overlaps(
            Path::new(r"C:\Audio"),
            Path::new(r"c:\audio\Temp")
        ));
        assert!(!overlaps(Path::new(r"C:\Audio"), Path::new(r"D:\Audio")));
    }
    #[cfg(any(windows, target_os = "macos"))]
    #[test]
    fn directory_alias_counts_as_an_ancestor_before_and_after_creation() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path().canonicalize().unwrap();
        let home = root.join("Machine");
        std::fs::create_dir(&home).unwrap();
        let other_spelling = root.join("machine");
        if other_spelling.is_dir() {
            assert!(matches!(
                require_disjoint_machine_temp_roots(&home, other_spelling.join("temp")),
                Err(Error::Layout(e)) if e.code == "unsafe_root_overlap"
            ));
            std::fs::remove_dir(&home).unwrap();
            assert!(matches!(
                require_disjoint_machine_temp_roots(&home, other_spelling.join("temp")),
                Err(Error::Layout(e)) if e.code == "unsafe_root_overlap"
            ));
        }
    }
}
