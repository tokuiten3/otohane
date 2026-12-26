use std::{
    collections::BTreeSet,
    env,
    ffi::OsStr,
    fs, io,
    path::{Component, Path, PathBuf},
    process::{Command, Output},
    str,
};

fn run_git(root: &Path, args: &[impl AsRef<OsStr>]) -> io::Result<Output> {
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root);
    if let Some(path) = env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(windows)]
    if let Some(root) = env::var_os("SystemRoot") {
        command.env("SystemRoot", root);
    }
    command.args(args).output()
}

fn git_failure(root: &Path, output: &Output) -> io::Error {
    io::Error::other(format!(
        "Git could not verify checkout at {} ({}): {}",
        root.display(),
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
    ))
}

pub fn git(root: &Path, args: &[impl AsRef<OsStr>]) -> io::Result<Vec<u8>> {
    let output = run_git(root, args)?;
    if !output.status.success() {
        return Err(git_failure(root, &output));
    }
    Ok(output.stdout)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TrackedFile {
    pub relative_path: PathBuf,
    pub git_blob_oid: String,
    pub executable: bool,
}

pub(crate) fn tracked_files(root: &Path, commit: &str) -> io::Result<Vec<TrackedFile>> {
    let tree = git(root, &["ls-tree", "-r", "-z", "--full-tree", commit])?;
    let mut files = Vec::new();
    for item in tree
        .split(|&byte| byte == 0)
        .filter(|item| !item.is_empty())
    {
        let Some(separator) = item.iter().position(|&byte| byte == b'\t') else {
            return Err(io::Error::other("invalid checkout tree entry"));
        };
        let header = str::from_utf8(&item[..separator]).map_err(io::Error::other)?;
        let Some((mode, oid)) = header.split_once(" blob ") else {
            return Err(io::Error::other("checkout tree contains a non-blob entry"));
        };
        let executable = match mode {
            "100644" => false,
            "100755" => true,
            _ => return Err(io::Error::other("unsupported file mode in checkout tree")),
        };
        #[cfg(windows)]
        let name =
            OsStr::new(std::str::from_utf8(&item[separator + 1..]).map_err(io::Error::other)?);
        #[cfg(unix)]
        use std::os::unix::ffi::OsStrExt;
        #[cfg(unix)]
        let name = OsStr::from_bytes(&item[separator + 1..]);
        let path = Path::new(name);
        if name.is_empty()
            || path
                .components()
                .any(|component| !matches!(component, Component::Normal(_)))
            || oid.len() != 40
            || !oid
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(io::Error::other("checkout tree contains an unsafe path"));
        }
        files.push(TrackedFile {
            relative_path: path.to_path_buf(),
            git_blob_oid: oid.to_owned(),
            executable,
        });
    }
    files.sort_by(|a, b| a.relative_path.cmp(&b.relative_path));
    Ok(files)
}

pub fn matches(root: &Path, commit: &str) -> io::Result<bool> {
    let top = git(root, &["rev-parse", "--show-toplevel"])?;
    let top = str::from_utf8(&top).map_err(io::Error::other)?;
    if Path::new(top.trim_end_matches('\n')).canonicalize()? != root.canonicalize()? {
        return Ok(false);
    }
    let head = git(root, &["rev-parse", "--verify", "HEAD"])?;
    if str::from_utf8(&head).map_err(io::Error::other)?.trim() != commit {
        return Ok(false);
    }
    if !git(
        root,
        &[
            "-c",
            "core.fsmonitor=false",
            "status",
            "--porcelain",
            "--untracked-files=all",
        ],
    )?
    .is_empty()
        || !git(root, &["ls-files", "-z", "--unmerged"])?.is_empty()
    {
        return Ok(false);
    }
    let index = run_git(
        root,
        &[
            "-c",
            "core.fsmonitor=false",
            "diff-index",
            "--cached",
            "--quiet",
            "HEAD",
            "--",
        ],
    )?;
    match index.status.code() {
        Some(0) => tracked_contents_match(root, commit),
        Some(1) => Ok(false),
        _ => Err(git_failure(root, &index)),
    }
}

pub fn require_clean(root: &Path, commit: &str) -> io::Result<()> {
    if !matches(root, commit)? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("checkout at {} is not clean at {commit}", root.display()),
        ));
    }
    Ok(())
}

fn tracked_contents_match(root: &Path, commit: &str) -> io::Result<bool> {
    let files = tracked_files(root, commit)?;
    let mut directories = BTreeSet::new();
    for file in &files {
        if !regular_file(root, &file.relative_path, file.executable, &mut directories)? {
            return Ok(false);
        }
    }
    for chunk in files.chunks(128) {
        let mut args: Vec<&OsStr> = ["hash-object", "--no-filters", "--"]
            .iter()
            .map(OsStr::new)
            .collect();
        args.extend(chunk.iter().map(|file| file.relative_path.as_os_str()));
        let contents = git(root, &args)?;
        let contents = contents.strip_suffix(b"\n").unwrap_or(&contents);
        if !contents
            .split(|&byte| byte == b'\n')
            .eq(chunk.iter().map(|file| file.git_blob_oid.as_bytes()))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn regular_file(
    root: &Path,
    relative: &Path,
    executable: bool,
    directories: &mut BTreeSet<PathBuf>,
) -> io::Result<bool> {
    let mut parent = root.to_path_buf();
    for part in relative.parent().into_iter().flat_map(Path::components) {
        parent.push(part.as_os_str());
        if directories.insert(parent.clone()) && !fs::symlink_metadata(&parent)?.is_dir() {
            return Ok(false);
        }
    }
    let metadata = fs::symlink_metadata(root.join(relative))?;
    #[cfg(windows)]
    {
        let _ = executable;
        Ok(metadata.is_file() && !otohane_foundation::platform::link(&metadata))
    }
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(unix)]
    Ok(metadata.is_file() && (metadata.permissions().mode() & 0o100 != 0) == executable)
}

#[cfg(test)]
#[cfg(unix)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    struct Fixture {
        _root: tempfile::TempDir,
        checkout: PathBuf,
        commit: String,
    }

    fn fixture() -> Fixture {
        let root = tempfile::tempdir().unwrap();
        let checkout = root.path().join("checkout");
        fs::create_dir_all(&checkout).unwrap();
        fs::write(checkout.join("resource.txt"), b"tracked").unwrap();
        fs::set_permissions(
            checkout.join("resource.txt"),
            fs::Permissions::from_mode(0o644),
        )
        .unwrap();
        git(&checkout, &["init", "--quiet"]).unwrap();
        git(&checkout, &["add", "--all"]).unwrap();
        git(
            &checkout,
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.invalid",
                "commit",
                "-qm",
                "base",
            ],
        )
        .unwrap();
        let commit = String::from_utf8(git(&checkout, &["rev-parse", "HEAD"]).unwrap())
            .unwrap()
            .trim()
            .to_owned();
        Fixture {
            _root: root,
            checkout,
            commit,
        }
    }

    fn clean(f: &Fixture) -> bool {
        matches(&f.checkout, &f.commit).unwrap()
    }

    #[test]
    fn checkout_check_ignores_inherited_git_routing_and_config() {
        let f = fixture();
        let clones = tempfile::tempdir().unwrap();
        let dirty = clones.path().join("dirty");
        git(
            clones.path(),
            &[
                "clone",
                "--quiet",
                "--no-hardlinks",
                f.checkout.to_str().unwrap(),
                "dirty",
            ],
        )
        .unwrap();
        fs::write(dirty.join("resource.txt"), "changed").unwrap();
        assert!(clean(&f));
        assert!(!matches(&dirty, &f.commit).unwrap());

        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "checkout::tests::check_inherited_environment",
                "--ignored",
                "--nocapture",
            ])
            .env("CHECKOUT_TEST_DIR", &dirty)
            .env("CHECKOUT_TEST_COMMIT", &f.commit)
            .env("GIT_DIR", f.checkout.join(".git"))
            .env("GIT_WORK_TREE", &f.checkout)
            .env("GIT_INDEX_FILE", f.checkout.join(".git/index"))
            .env("GIT_COMMON_DIR", f.checkout.join(".git"))
            .env("GIT_OBJECT_DIRECTORY", f.checkout.join(".git/objects"))
            .env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                f.checkout.join(".git/objects"),
            )
            .env("GIT_CEILING_DIRECTORIES", f.checkout.parent().unwrap())
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.worktree")
            .env("GIT_CONFIG_VALUE_0", &f.checkout)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    #[ignore = "subprocess of checkout_check_ignores_inherited_git_routing_and_config"]
    fn check_inherited_environment() {
        let checkout = env::var_os("CHECKOUT_TEST_DIR").expect("parent supplies test checkout");
        let commit = env::var("CHECKOUT_TEST_COMMIT").expect("parent supplies test commit");
        assert!(env::var_os("GIT_WORK_TREE").is_some());
        assert!(!matches(Path::new(&checkout), &commit).unwrap());
    }

    #[test]
    fn compares_tracked_worktree_bytes_even_when_status_hides_a_change() {
        use std::fs::{File, FileTimes};

        let f = fixture();
        let tracked = f.checkout.join("resource.txt");
        assert!(clean(&f));

        let check_hidden_change = |cause: &str| {
            let status = git(&f.checkout, &["status", "--porcelain"]).unwrap();
            assert!(status.is_empty(), "fixture must hide the change: {cause}");
            assert!(!clean(&f));
        };
        for flag in ["assume-unchanged", "skip-worktree"] {
            git(
                &f.checkout,
                &["update-index", &format!("--{flag}"), "resource.txt"],
            )
            .unwrap();
            fs::write(&tracked, "modified").unwrap();
            check_hidden_change(flag);
            fs::write(&tracked, "tracked").unwrap();
            git(
                &f.checkout,
                &["update-index", &format!("--no-{flag}"), "resource.txt"],
            )
            .unwrap();
            assert!(clean(&f));
        }

        git(
            &f.checkout,
            &["config", "--local", "core.trustctime", "false"],
        )
        .unwrap();
        git(
            &f.checkout,
            &["config", "--local", "core.checkStat", "minimal"],
        )
        .unwrap();
        let timestamp = std::time::UNIX_EPOCH + std::time::Duration::from_secs(946_684_800);
        let file = File::options().write(true).open(&tracked).unwrap();
        file.set_times(FileTimes::new().set_modified(timestamp))
            .unwrap();
        git(&f.checkout, &["update-index", "--refresh"]).unwrap();
        fs::write(&tracked, "updated").unwrap();
        file.set_times(FileTimes::new().set_modified(timestamp))
            .unwrap();
        check_hidden_change("same length and mtime with minimal stat checks");
    }

    #[test]
    fn rejects_wrong_commit_staged_untracked_missing_mode_and_symlinks() {
        let f = fixture();
        let tracked = f.checkout.join("resource.txt");
        assert!(!matches(&f.checkout, &"0".repeat(40)).unwrap());

        fs::write(tracked.with_file_name("staged.txt"), "staged").unwrap();
        git(&f.checkout, &["add", "--", "staged.txt"]).unwrap();
        assert!(!clean(&f));
        git(&f.checkout, &["reset", "--quiet", "--hard", "HEAD"]).unwrap();
        assert!(clean(&f));

        fs::write(tracked.with_file_name("untracked.txt"), "new").unwrap();
        assert!(!clean(&f));
        fs::remove_file(tracked.with_file_name("untracked.txt")).unwrap();

        fs::remove_file(&tracked).unwrap();
        assert!(!clean(&f));
        fs::write(&tracked, "tracked").unwrap();
        fs::set_permissions(&tracked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!clean(&f));
        fs::set_permissions(&tracked, fs::Permissions::from_mode(0o644)).unwrap();

        fs::remove_file(&tracked).unwrap();
        #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
        std::os::unix::fs::symlink("elsewhere", &tracked).unwrap();
        assert!(!clean(&f));
        fs::remove_file(&tracked).unwrap();
        fs::write(&tracked, "tracked").unwrap();
        assert!(clean(&f));
    }

    #[test]
    fn require_clean_reports_invalid_data() {
        let f = fixture();
        require_clean(&f.checkout, &f.commit).unwrap();
        fs::write(f.checkout.join("resource.txt"), "changed").unwrap();
        assert_eq!(
            require_clean(&f.checkout, &f.commit).unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
    }
}
