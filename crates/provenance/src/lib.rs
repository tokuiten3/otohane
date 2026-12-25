#![forbid(unsafe_code)]

use std::{
    fs, io,
    path::{Path, PathBuf},
};

use sha2::{Digest, Sha256};

pub mod attestation;
pub mod checkout;

fn walk(dir: &Path, visit: &mut impl FnMut(&fs::DirEntry) -> io::Result<bool>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if visit(&entry)? {
            walk(&entry.path(), visit)?;
        }
    }
    Ok(())
}

fn collect_files(dir: &Path, files: &mut Vec<PathBuf>) -> io::Result<()> {
    walk(dir, &mut |entry| {
        let name = entry.file_name();
        let name = name.to_str().expect("product source paths are UTF-8");
        if name.starts_with('.') || matches!(name, "target" | "build" | "dist") {
            return Ok(false);
        }
        let kind = entry.file_type()?;
        if kind.is_file() {
            files.push(entry.path());
        }
        Ok(kind.is_dir())
    })
}

pub struct Sources {
    roots: Vec<PathBuf>,
    files: Vec<(String, PathBuf)>,
}

impl Sources {
    pub fn collect(root: &Path) -> io::Result<Self> {
        let mut roots = Vec::new();
        let mut files = vec![root.join("Cargo.toml"), root.join("Cargo.lock")];
        for entry in fs::read_dir(root.join("crates"))? {
            let entry = entry?;
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b".") || !entry.file_type()?.is_dir() {
                continue;
            }
            for child in fs::read_dir(entry.path())? {
                let child = child?;
                let name = child.file_name();
                let name = name.to_str().expect("product source paths are UTF-8");
                let kind = child.file_type()?;
                if kind.is_dir() && matches!(name, "src" | "resources") {
                    roots.push(child.path());
                } else if kind.is_file()
                    && (name == "Cargo.toml"
                        || (name.starts_with("build") && name.ends_with(".rs")))
                {
                    files.push(child.path());
                }
            }
        }
        for dir in &roots {
            collect_files(dir, &mut files)?;
        }
        let mut files: Vec<_> = files
            .into_iter()
            .map(|file| {
                let name = file
                    .strip_prefix(root)
                    .expect("product source is in the checkout")
                    .to_str()
                    .expect("product source paths are UTF-8")
                    .to_owned();
                #[cfg(windows)]
                let name = name.replace('\\', "/");
                (name, file)
            })
            .collect();
        files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        Ok(Self { roots, files })
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn files(&self) -> impl Iterator<Item = &Path> {
        self.files.iter().map(|(_, path)| path.as_path())
    }

    pub fn sha256(&self) -> io::Result<String> {
        let mut hash = Sha256::new();
        hash.update(b"otohane.v2.product-code.v1\0");
        for (name, file) in &self.files {
            let bytes = fs::read(file)?;
            hash.update((name.len() as u64).to_be_bytes());
            hash.update(name.as_bytes());
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
        Ok(format!("{:x}", hash.finalize()))
    }
}
