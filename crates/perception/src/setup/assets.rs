use crate::{Error, ErrorKind, Result};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub fn check_public_url(url: &str) -> Result<()> {
    let invalid = || Error::value("asset download left its public HTTPS origins");
    if url.contains('\\')
        || url
            .chars()
            .any(|c| "／？＃＠：﹖﹟﹫﹕⁇⁈⁉℀℁℅℆⩴︓︖".contains(c))
    {
        return Err(invalid());
    }
    let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
    let host = parsed.host_str().ok_or_else(invalid)?.to_ascii_lowercase();
    let allowed = matches!(
        host.as_str(),
        "huggingface.co"
            | "api.github.com"
            | "github.com"
            | "release-assets.githubusercontent.com"
            | "objects.githubusercontent.com"
    ) || (host.ends_with(".hf.co") && host.len() > ".hf.co".len());
    if parsed.scheme() != "https"
        || !parsed.username().is_empty()
        || parsed.password().is_some()
        || !allowed
    {
        return Err(invalid());
    }
    Ok(())
}

pub fn digest(path: &Path) -> Result<String> {
    crate::digest::file_sha256(&mut File::open(path)?, || Ok(()))
}

fn sanitize_url(url: &reqwest::Url) -> String {
    let host = url.host_str().unwrap_or("");
    match url.port() {
        Some(port) => format!("{}://{host}:{port}{}", url.scheme(), url.path()),
        None => format!("{}://{host}{}", url.scheme(), url.path()),
    }
}

fn sanitize_network_error(error: reqwest::Error) -> String {
    let location = error.url().map(sanitize_url);
    let message = error.without_url().to_string();
    match location {
        Some(location) => format!("{message} ({location})"),
        None => message,
    }
}

fn download(url: &str, target: &Path, expected: &str, replace: bool) -> Result<()> {
    check_public_url(url)?;
    fs::create_dir_all(target.parent().unwrap_or(Path::new(".")))?;
    let policy = reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= 10 || check_public_url(attempt.url().as_str()).is_err() {
            attempt.error("asset download left its public HTTPS origins")
        } else {
            attempt.follow()
        }
    });
    let client = reqwest::blocking::Client::builder()
        .user_agent("otohane")
        .redirect(policy)
        .connect_timeout(std::time::Duration::from_secs(30))
        .timeout(std::time::Duration::from_secs(600))
        .build()
        .map_err(|e| Error::new(ErrorKind::Url, sanitize_network_error(e)))?;
    let response = client
        .get(url)
        .send()
        .and_then(|r| r.error_for_status())
        .map_err(|e| {
            Error::new(
                if e.is_status() {
                    ErrorKind::Http
                } else {
                    ErrorKind::Url
                },
                sanitize_network_error(e),
            )
        })?;
    publish_download(response, target, expected, replace)
}

fn publish_download(
    response: impl Read,
    target: &Path,
    expected: &str,
    replace: bool,
) -> Result<()> {
    let mut download_error = None;
    let writer = |file: &mut File| -> otohane_persistence::Result<()> {
        let result = download_to_writer(response, file).and_then(|actual| {
            if actual == expected {
                Ok(())
            } else {
                Err(Error::value(format!(
                    "downloaded asset digest mismatch: {}",
                    target.file_name().unwrap_or_default().to_string_lossy()
                )))
            }
        });
        result.map_err(|error| {
            download_error = Some(error);
            otohane_persistence::Error::Callback("asset download failed".into())
        })
    };
    let parent = target
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let result = if replace {
        otohane_persistence::replace_file(target, parent, writer)
    } else {
        otohane_persistence::publish_file(target, writer, 0o600)
    };
    if let Some(error) = download_error {
        return Err(error);
    }
    match result {
        Ok(()) => Ok(()),
        Err(error) => {
            let error = std::io::Error::from(error);
            if error.kind() == io::ErrorKind::AlreadyExists && digest(target)? == expected {
                return Ok(());
            }
            Err(error.into())
        }
    }
}

fn download_to_writer(mut response: impl Read, mut output: impl Write) -> Result<String> {
    let mut size = 0u64;
    let mut hash = Sha256::new();
    let mut buf = vec![0; 1 << 20];
    loop {
        let n = response.read(&mut buf)?;
        if n == 0 {
            break;
        }
        size += n as u64;
        if size > 4 * 1024_u64.pow(3) {
            return Err(Error::value("asset exceeds the qualified download bound"));
        }
        hash.update(&buf[..n]);
        output.write_all(&buf[..n])?;
    }
    Ok(format!("{:x}", hash.finalize()))
}

pub(super) fn contained_name(value: &str) -> bool {
    use std::path::Component;
    matches!(
        Path::new(value).components().collect::<Vec<_>>().as_slice(),
        [Component::Normal(name)] if *name == value
    )
}

#[derive(serde::Deserialize)]
struct Artifact<'a> {
    filename: &'a str,
    sha256: &'a str,
    url: Option<&'a str>,
}

pub fn fetch_artifact(artifact: &Value, directory: &Path, offline: bool) -> Result<PathBuf> {
    let artifact = <Artifact as serde::Deserialize>::deserialize(artifact)?;
    let name = artifact.filename;
    if !contained_name(name) {
        return Err(Error::value(
            "artifact filename must be a single contained name",
        ));
    }
    let expected = artifact.sha256;
    if expected.len() != 64
        || !expected
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(Error::value(
            "artifact SHA-256 must be lowercase hexadecimal",
        ));
    }
    let target = directory.join(expected).join(name);
    let mismatch = || Error::value(format!("cached artifact digest mismatch: {name}"));
    let replace = match fs::symlink_metadata(&target) {
        Ok(metadata) if metadata.is_file() && digest(&target)? == expected => return Ok(target),
        Ok(metadata) if metadata.is_file() && !offline => true,
        Ok(_) => return Err(mismatch()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => false,
        Err(e) => return Err(e.into()),
    };
    if offline {
        return Err(Error::value(format!("offline artifact missing: {name}")));
    }
    let url = artifact
        .url
        .ok_or_else(|| Error::value("missing artifact url"))?;
    eprintln!("downloading {name}");
    download(url, &target, expected, replace)?;
    Ok(target)
}

fn resolve_ffmpeg_for_home(
    home: Option<&Path>,
    env_override: Option<std::ffi::OsString>,
) -> Result<PathBuf> {
    if let Some(path) = env_override.filter(|path| !path.is_empty()) {
        return find_executable(&path.to_string_lossy());
    }
    if let Some(home) = home {
        if let Some(path) = otohane_foundation::config::configured_ffmpeg(home)
            .map_err(|e| Error::new(ErrorKind::InvalidMachine, e.message))?
        {
            return find_executable(&path.to_string_lossy()).map_err(|_| {
                Error::value(format!(
                    "configured paths.ffmpeg is not executable: {}",
                    path.display()
                ))
            });
        }
    }
    find_executable("ffmpeg").map_err(|_| Error::value("install ffmpeg or set OTOHANE_FFMPEG"))
}

pub fn local_ffmpeg() -> Result<PathBuf> {
    let env_override = std::env::var_os("OTOHANE_FFMPEG");
    let home = if env_override.as_ref().is_some_and(|v| !v.is_empty()) {
        None
    } else {
        crate::setup_machine::machine_home_candidate(None).ok()
    };
    resolve_ffmpeg_for_home(home.as_deref(), env_override)
}

pub(crate) fn local_ffmpeg_for_home(home: &Path) -> Result<PathBuf> {
    resolve_ffmpeg_for_home(Some(home), std::env::var_os("OTOHANE_FFMPEG"))
}

pub fn require_executable(path: &Path) -> Result<()> {
    #[cfg(windows)]
    if !otohane_foundation::platform::executable(path) {
        return Err(Error::value("not an executable file"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        let p = std::ffi::CString::new(path.as_os_str().as_bytes())
            .map_err(|e| Error::value(e.to_string()))?;
        // SAFETY: p is a live, NUL-terminated C string.
        if unsafe { libc::access(p.as_ptr(), libc::X_OK) } != 0 {
            return Err(Error::value(format!(
                "FFmpeg is not executable: {}",
                path.display()
            )));
        }
    }
    Ok(())
}

pub(crate) fn find_executable(name: &str) -> Result<PathBuf> {
    let path = Path::new(name);
    let candidates: Vec<PathBuf> = if path.is_absolute() || path.components().count() > 1 {
        vec![path.to_path_buf()]
    } else {
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .map(|p| {
                if path.extension().is_some() {
                    p.join(path)
                } else {
                    p.join(otohane_foundation::platform::program(name))
                }
            })
            .collect()
    };
    candidates
        .into_iter()
        .find(|p| p.is_file() && require_executable(p).is_ok())
        .ok_or_else(|| {
            Error::new(
                ErrorKind::FileNotFound,
                format!("executable not found: {name}"),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls() {
        assert!(check_public_url("https://a.hf.co/a").is_ok());
        assert!(check_public_url("https://api.github.com/repos/o/r/releases/assets/1").is_ok());
        for u in [
            "http://github.com/a",
            "https://github.com.evil/a",
            "https://u@github.com/a",
            "https://hf.co/a",
            "https://.hf.co/a",
            "https://attacker.example\\.hf.co/model.onnx",
            "https://attacker.example\\@github.com/a",
        ] {
            assert!(check_public_url(u).is_err(), "{u}");
        }
    }
    #[test]
    fn sanitize_url_strips_query_fragment_and_credentials() {
        let parsed = reqwest::Url::parse(
            "https://user:pass@objects.githubusercontent.com/a/b?token=secret#frag",
        )
        .unwrap();
        let sanitized = sanitize_url(&parsed);
        assert_eq!(sanitized, "https://objects.githubusercontent.com/a/b");
        assert!(!sanitized.contains("secret"));
        assert!(!sanitized.contains("pass"));
        assert!(!sanitized.contains("frag"));
    }
    #[test]
    fn unreadable_machine_config_is_an_invalid_machine_error() {
        let home = tempfile::tempdir().unwrap();
        let config = home.path().join("config.toml");
        for body in [
            "schema = \"otohane.machine.v0\"\n",
            "schema = \"otohane.machine.v1\"\n[paths]\nffmpeg = \"~other/ffmpeg\"\n",
        ] {
            fs::write(&config, body).unwrap();
            let error = resolve_ffmpeg_for_home(Some(home.path()), None).unwrap_err();
            assert_eq!(error.kind, ErrorKind::InvalidMachine, "{error}");
        }
    }
    #[test]
    fn offline_cache() {
        let d = tempfile::tempdir().unwrap();
        let a = serde_json::json!({"filename":"x", "sha256":"bad"});
        assert!(fetch_artifact(&a, d.path(), true).is_err());
        fs::write(d.path().join("x"), b"x").unwrap();
        assert!(fetch_artifact(&a, d.path(), true).is_err());
    }
    #[test]
    fn failed_download_can_retry_without_publishing_partial_assets() {
        struct BrokenBody;
        impl Read for BrokenBody {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("broken response body"))
            }
        }
        let d = tempfile::tempdir().unwrap();
        let contents = vec![b'x'; 1 << 20];
        let expected = format!("{:x}", Sha256::digest(&contents));
        let folder = d.path().join(&expected);
        fs::create_dir(&folder).unwrap();
        let target = folder.join("x");
        let error = publish_download(
            contents.as_slice().chain(BrokenBody),
            &target,
            &expected,
            false,
        )
        .unwrap_err();
        assert_eq!(error, Error::new(ErrorKind::Os, "broken response body"));
        assert_eq!(fs::read_dir(&folder).unwrap().count(), 0);
        publish_download(contents.as_slice(), &target, &expected, false).unwrap();
        let artifact = serde_json::json!({"filename":"x", "sha256":expected});
        assert_eq!(fetch_artifact(&artifact, d.path(), true).unwrap(), target);
    }

    #[cfg(unix)]
    #[test]
    fn resolve_ffmpeg_precedence_prefers_env_over_config_over_path() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let base = dir.path().canonicalize().expect("canonicalize");
        let home = base.join("home");
        let env_bin = base.join("env-ffmpeg");
        let cfg_bin = base.join("cfg-ffmpeg");
        fs::create_dir_all(&home).expect("mkdir home");
        for bin in [&env_bin, &cfg_bin] {
            fs::write(bin, "#!/bin/sh\nexit 0\n").expect("write bin");
            fs::set_permissions(bin, fs::Permissions::from_mode(0o755)).expect("chmod bin");
        }
        fs::write(
            home.join(otohane_foundation::config::MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\nffmpeg = \"{}\"\n",
                cfg_bin.display()
            ),
        )
        .expect("write config.toml");

        assert_eq!(
            resolve_ffmpeg_for_home(Some(&home), Some(env_bin.as_os_str().to_os_string()))
                .expect("env override"),
            env_bin
        );
        assert_eq!(
            resolve_ffmpeg_for_home(Some(&home), Some(std::ffi::OsString::new()))
                .expect("empty env falls back to config"),
            cfg_bin
        );
        assert_eq!(
            resolve_ffmpeg_for_home(Some(&home), None).expect("config.toml ffmpeg"),
            cfg_bin
        );
    }
}
