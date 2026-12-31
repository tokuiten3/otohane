use std::{io::Read, path::Path};

/// Reads an API key only from a private regular file, or returns why the file is not usable.
pub(crate) fn read_key(path: &Path) -> Result<String, &'static str> {
    if !path.is_absolute() {
        return Err("API key path must be absolute");
    }
    let meta =
        std::fs::symlink_metadata(path).map_err(|_| "API key file is missing or unreadable")?;
    if !meta.is_file() || otohane_foundation::platform::link(&meta) {
        return Err("API key path must be a regular non-symlink file");
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| "API key file could not be opened")?
    };
    #[cfg(windows)]
    let file = otohane_foundation::windows::open(&mut options, path)
        .map_err(|_| "API key file could not be opened")?;
    let metadata = file
        .metadata()
        .map_err(|_| "API key file metadata could not be read")?;
    if !metadata.is_file() || otohane_foundation::platform::link(&metadata) || metadata.len() > 4096
    {
        return Err("API key file must be a regular file within 4096 bytes");
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err("API key file must be owned by the current user with mode 0400 or 0600");
        }
    }
    let mut key = String::new();
    file.take(4097)
        .read_to_string(&mut key)
        .map_err(|_| "API key file could not be read")?;
    if key.len() > 4096 {
        return Err("API key file exceeds 4096 bytes");
    }
    let key = key
        .strip_prefix('\u{feff}')
        .unwrap_or(&key)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("API key file contains invalid data");
    }
    Ok(key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_key_accepts_crlf_and_utf8_bom() {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        std::io::Write::write_all(&mut file, "\u{feff}sk-test-key-12345\r\n".as_bytes()).unwrap();
        assert_eq!(read_key(file.path()).unwrap(), "sk-test-key-12345");
    }

    #[test]
    fn read_key_explains_missing_insecure_and_malformed_files() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(
            read_key(Path::new("relative.key")),
            Err("API key path must be absolute")
        );
        assert_eq!(
            read_key(&dir.path().join("missing.key")),
            Err("API key file is missing or unreadable")
        );
        assert_eq!(
            read_key(dir.path()),
            Err("API key path must be a regular non-symlink file")
        );
        for (contents, reason) in [
            (
                "k".repeat(4097),
                "API key file must be a regular file within 4096 bytes",
            ),
            ("\n".into(), "API key file contains invalid data"),
            ("two words\n".into(), "API key file contains invalid data"),
        ] {
            let mut file = tempfile::NamedTempFile::new().unwrap();
            std::io::Write::write_all(&mut file, contents.as_bytes()).unwrap();
            assert_eq!(read_key(file.path()), Err(reason));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = dir.path().join("open.key");
            std::fs::write(&open, "sk-secret-value\n").unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(
                read_key(&open),
                Err("API key file must be owned by the current user with mode 0400 or 0600")
            );

            let link = dir.path().join("link.key");
            #[expect(
                clippy::disallowed_methods,
                reason = "test symlink rejection in read_key"
            )]
            std::os::unix::fs::symlink(&open, &link).unwrap();
            assert_eq!(
                read_key(&link),
                Err("API key path must be a regular non-symlink file")
            );
        }
    }
}
