use otohane_plan::snapshot::ContentHash;
use serde_json::Value;
use std::fs;
use std::path::Path;

#[track_caller]
pub(crate) fn read_json(path: impl AsRef<Path>) -> Value {
    let path = path.as_ref();
    serde_json::from_slice(&fs::read(path).unwrap_or_else(|e| panic!("{}: {e}", path.display())))
        .unwrap()
}

pub(crate) use read_json as load_json;

pub(crate) fn write_json(path: impl AsRef<Path>, value: &Value) {
    fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
}

pub(crate) use write_json as save_json;

pub(crate) fn build_report(build: &Path) -> Value {
    read_json(build.join("build-report.json"))
}

pub(crate) fn replace_text(path: &Path, old: &str, new: &str) {
    let text = fs::read_to_string(path).unwrap();
    assert!(text.contains(old), "missing {old:?} in {}", path.display());
    fs::write(path, text.replace(old, new)).unwrap();
}

pub(crate) fn mutate_json(path: &Path, mutate: impl FnOnce(&mut Value)) -> Vec<u8> {
    let original = fs::read(path).unwrap();
    let mut value = serde_json::from_slice(&original).unwrap();
    mutate(&mut value);
    write_json(path, &value);
    original
}

pub(crate) fn append_text(path: &Path, text: &str) {
    use std::io::Write;
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(text.as_bytes())
        .unwrap();
}

pub(crate) fn save_pretty_json(path: impl AsRef<Path>, value: &Value) {
    fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

pub(crate) fn file_sha(path: &Path) -> String {
    hash(&fs::read(path).unwrap()).to_hex()
}

pub(crate) fn hash(bytes: &[u8]) -> ContentHash {
    use sha2::{Digest, Sha256};
    ContentHash::parse_hex(&format!("{:x}", Sha256::digest(bytes))).unwrap()
}
