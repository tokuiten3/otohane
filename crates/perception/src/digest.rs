use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};

pub(crate) fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

pub(crate) fn file_sha256(file: &mut File) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub fn path_sha256(path: &Path) -> io::Result<String> {
    file_sha256(&mut File::open(path)?)
}
