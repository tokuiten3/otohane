use super::ORT_LIBRARY;
use crate::{Error, Result};
use std::{
    fs::File,
    io::{self, Read, Seek},
    path::Path,
};

const LIMIT: u64 = 512 << 20;

fn install(reader: impl Read, target: &Path) -> Result<()> {
    let mut file = File::create_new(target)?;
    let size = io::copy(&mut reader.take(LIMIT + 1), &mut file)?;
    if size == 0 || size > LIMIT {
        return Err(Error::value("invalid ORT library size"));
    }
    file.sync_all()?;
    Ok(())
}

// Unix releases ship the library under its versioned name; the plain name is a symlink.
fn is_library(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let version = if cfg!(target_os = "macos") {
        name.strip_prefix("libonnxruntime.")
            .and_then(|rest| rest.strip_suffix(".dylib"))
    } else if cfg!(unix) {
        name.strip_prefix("libonnxruntime.so.")
    } else {
        None
    };
    (name.eq_ignore_ascii_case(ORT_LIBRARY)
        || version.is_some_and(|v| v.bytes().all(|b| b.is_ascii_digit() || b == b'.')))
        && !path
            .iter()
            .any(|part| Path::new(part).extension() == Some("dSYM".as_ref()))
}

pub(super) fn extract(source: &Path, target: &Path, pin: Option<&str>) -> Result<bool> {
    let mut file = File::open(source)?;
    let mut magic = [0; 4];
    if file.read(&mut magic)? != 4 {
        return Ok(false);
    }
    let zip = &magic == b"PK\x03\x04";
    let gzip = magic.starts_with(&[31, 139]);
    if !zip
        && !gzip
        && !source
            .extension()
            .is_some_and(|x| x.eq_ignore_ascii_case("tar"))
    {
        return Ok(false);
    }
    file.rewind()?;
    let digest = crate::digest::file_sha256(&mut file, || Ok(()))?;
    if Some(digest.as_str()) != pin {
        return Err(Error::value("ORT archive SHA-256 mismatch"));
    }
    file.rewind()?;
    if zip {
        let mut archive = zip::ZipArchive::new(file).map_err(|e| Error::value(e.to_string()))?;
        for i in 0..archive.len() {
            let entry = archive
                .by_index(i)
                .map_err(|e| Error::value(e.to_string()))?;
            if entry.is_file()
                && !entry.is_symlink()
                && entry.enclosed_name().is_some_and(|p| is_library(&p))
            {
                install(entry, target)?;
            }
        }
    } else {
        let input: Box<dyn Read> = if gzip {
            Box::new(flate2::read::GzDecoder::new(file))
        } else {
            Box::new(file)
        };
        let mut archive = tar::Archive::new(input.take(2 * LIMIT));
        for entry in archive.entries()? {
            let entry = entry?;
            if entry.header().entry_type().is_file() && is_library(&entry.path()?) {
                install(entry, target)?;
            }
        }
    }
    if !target.is_file() {
        return Err(Error::value("ORT library missing from archive"));
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn archive_pin_and_single_member_are_required() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("ort.tar");
        let target = dir.path().join(ORT_LIBRARY);
        let mut tar = tar::Builder::new(File::create(&source).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(3);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(
            &mut header,
            format!("release/lib/{ORT_LIBRARY}"),
            &b"ort"[..],
        )
        .unwrap();
        tar.finish().unwrap();
        drop(tar);
        assert!(extract(&source, &target, Some("wrong")).is_err());
        assert!(!target.exists());
        let pin = crate::setup::digest(&source).unwrap();
        assert!(extract(&source, &target, Some(&pin)).unwrap());
        assert_eq!(std::fs::read(target).unwrap(), b"ort");
    }

    #[test]
    fn versioned_library_is_the_only_unix_member() {
        let versioned = match std::env::consts::OS {
            "windows" => "onnxruntime.dll",
            "macos" => "libonnxruntime.1.26.0.dylib",
            _ => "libonnxruntime.so.1.26.0",
        };
        assert!(is_library(&Path::new("ort/lib").join(versioned)));
        assert!(!is_library(
            &Path::new("ort/lib/a.dSYM/Contents").join(versioned)
        ));
        for other in [
            "libonnxruntime_providers_shared.so",
            "libonnxruntime.pc",
            "onnxruntime_providers_shared.dll",
            "onnxruntime.lib",
        ] {
            assert!(!is_library(&Path::new("ort/lib").join(other)), "{other}");
        }
    }
}
