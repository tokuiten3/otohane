use sha2::{Digest, Sha256};
use std::{fs::File, io, path::Path};

pub(crate) fn reader_sha256(file: &mut impl io::Read) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(file, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub fn path_sha256(path: &Path) -> io::Result<String> {
    reader_sha256(&mut File::open(path)?)
}
