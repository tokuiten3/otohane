use crate::invalid;
use otohane_persistence::verify_stable_file;
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

use crate::{
    filesystem::{open_source, publish_directory},
    snapshot::hash_file,
};

const MANIFEST: &str = "render-manifest.json";
const REPORT: &str = "build-report.json";
const SCHEMA: &str = "otohane.build-artifacts.v2";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildInputs {
    pub snapshot: ContentHash,
    pub timeline: ContentHash,
    pub product_code_sha: ContentHash,
    pub renderer: ContentHash,
    pub check_contract: ContentHash,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BuildId(ContentHash);

impl BuildId {
    pub fn parse_hex(value: &str) -> io::Result<Self> {
        ContentHash::parse_hex(value)
            .map(Self)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error.to_string()))
    }

    pub fn from_inputs_bound_to_decisions(
        inputs: BuildInputs,
        analysis: ContentHash,
        decisions: ContentHash,
    ) -> Self {
        Self::hash_inputs(
            inputs,
            b"otohane.build-id.v2.decisions\0",
            &[analysis, decisions],
        )
    }

    fn hash_inputs(inputs: BuildInputs, domain: &[u8], additional: &[ContentHash]) -> Self {
        let mut hash = Sha256::new();
        hash.update(domain);
        for input in [
            inputs.snapshot,
            inputs.timeline,
            inputs.product_code_sha,
            inputs.renderer,
            inputs.check_contract,
        ]
        .iter()
        .chain(additional)
        {
            hash.update(input.as_bytes());
        }
        let hash = ContentHash::from(<[u8; 32]>::from(hash.finalize()));
        Self(hash)
    }

    pub fn to_hex(self) -> String {
        self.0.to_hex()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildCheckout {
    VerifiedClean,
    UncommittedOrUnknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QcReuse {
    Eligible,
    Recompute,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExistingBuild {
    pub path: PathBuf,
    pub qc_reuse: QcReuse,
    entries: Vec<NamedEntry>,
}

impl ExistingBuild {
    pub fn file_sha256(&self, relative: &Path) -> Option<&str> {
        self.entries.iter().find_map(|item| match &item.entry {
            Entry::File { sha256, .. } if Path::new(&item.name) == relative => {
                Some(sha256.as_str())
            }
            _ => None,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildArtifacts {
    Missing,
    Verified(ExistingBuild),
    Conflict(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildPublication {
    Published { path: PathBuf },
    Reused(ExistingBuild),
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    schema: String,
    build_id: String,
    clean_build_checkout: bool,
    entries: Vec<NamedEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct NamedEntry {
    name: String,
    entry: Entry,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Entry {
    Directory,
    File { bytes: u64, sha256: String },
}

pub fn inspect_build(
    project_output: &Path,
    id: BuildId,
    checkout: BuildCheckout,
) -> io::Result<BuildArtifacts> {
    match fs::symlink_metadata(project_output) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Ok(BuildArtifacts::Conflict(
                "project output is not a directory".into(),
            ))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(BuildArtifacts::Missing)
        }
        Err(error) => return Err(error),
    }
    let path = project_output.join(id.to_hex());
    let metadata = match fs::symlink_metadata(&path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Ok(BuildArtifacts::Missing)
        }
        Err(error) => return Err(error),
    };
    if !metadata.is_dir() {
        return Ok(BuildArtifacts::Conflict(
            "build path is not a directory".into(),
        ));
    }
    match inspect_directory(&path, id, checkout) {
        Ok(existing) => Ok(BuildArtifacts::Verified(existing)),
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::InvalidData | io::ErrorKind::NotFound
            ) =>
        {
            Ok(BuildArtifacts::Conflict(error.to_string()))
        }
        Err(error) => Err(error),
    }
}

fn inspect_directory(
    path: &Path,
    id: BuildId,
    checkout: BuildCheckout,
) -> io::Result<ExistingBuild> {
    let manifest_path = path.join(MANIFEST);
    let manifest: Manifest = read_file(&manifest_path, |file| {
        serde_json::from_reader(file).map_err(invalid)
    })?;
    if manifest.schema != SCHEMA || manifest.build_id != id.to_hex() {
        return Err(invalid(
            "artifact manifest binding differs from the build ID",
        ));
    }
    if !has_files(&manifest.entries) || inventory(path)? != manifest.entries {
        return Err(invalid(
            "published artifacts differ from the recorded inventory",
        ));
    }
    Ok(ExistingBuild {
        path: path.to_owned(),
        entries: manifest.entries,
        qc_reuse: if checkout == BuildCheckout::VerifiedClean && manifest.clean_build_checkout {
            QcReuse::Eligible
        } else {
            QcReuse::Recompute
        },
    })
}

pub fn publish_build(
    project_output: &Path,
    id: BuildId,
    checkout: BuildCheckout,
    writer: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<BuildPublication> {
    if let Some(existing) = reusable_inspection(inspect_build(project_output, id, checkout)?)? {
        return Ok(BuildPublication::Reused(existing));
    }
    fs::create_dir_all(project_output)?;
    let path = project_output.join(id.to_hex());
    let result = publish_directory(&path, |stage| {
        writer(stage)?;
        let entries = inventory(stage)?;
        if !has_files(&entries) {
            return Err(invalid("a build must publish an artifact"));
        }
        let mut manifest = File::create_new(stage.join(MANIFEST))?;
        serde_json::to_writer(
            &mut manifest,
            &Manifest {
                schema: SCHEMA.into(),
                build_id: id.to_hex(),
                clean_build_checkout: checkout == BuildCheckout::VerifiedClean,
                entries,
            },
        )
        .map_err(invalid)?;
        manifest.write_all(b"\n")
    });
    match result {
        Ok(()) => Ok(BuildPublication::Published { path }),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            match reusable_inspection(inspect_build(project_output, id, checkout)?)? {
                Some(existing) => Ok(BuildPublication::Reused(existing)),
                None => Err(error),
            }
        }
        Err(error) => Err(error),
    }
}

fn reusable_inspection(inspection: BuildArtifacts) -> io::Result<Option<ExistingBuild>> {
    match inspection {
        BuildArtifacts::Missing => Ok(None),
        BuildArtifacts::Verified(existing) => Ok(Some(existing)),
        BuildArtifacts::Conflict(reason) => {
            Err(io::Error::new(io::ErrorKind::AlreadyExists, reason))
        }
    }
}

fn has_files(entries: &[NamedEntry]) -> bool {
    entries
        .iter()
        .any(|item| matches!(item.entry, Entry::File { .. }))
}

fn inventory(root: &Path) -> io::Result<Vec<NamedEntry>> {
    fn collect(root: &Path, dir: &Path, output: &mut BTreeMap<String, Entry>) -> io::Result<()> {
        for file in fs::read_dir(dir)? {
            let file = file?;
            let kind = file.file_type()?;
            let path = file.path();
            let relative = path.strip_prefix(root).map_err(invalid)?;
            let name: String = relative
                .to_str()
                .ok_or_else(|| invalid("invalid artifact name"))?
                .replace(std::path::MAIN_SEPARATOR, "/")
                .nfc()
                .collect();
            if dir == root && (name == MANIFEST || name == REPORT) {
                if !kind.is_file() {
                    return Err(invalid(format!(
                        "reserved build name is not a regular file: {name}"
                    )));
                }
                continue;
            }
            let entry = if kind.is_dir() {
                collect(root, &path, output)?;
                Entry::Directory
            } else if kind.is_file() {
                let (bytes, digest) =
                    read_file(&path, |file| Ok((file.metadata()?.len(), hash_file(file)?)))?;
                Entry::File {
                    bytes,
                    sha256: digest.to_hex(),
                }
            } else {
                return Err(invalid(format!(
                    "artifact is not a file or directory: {name}"
                )));
            };
            if output.insert(name, entry).is_some() {
                return Err(invalid(
                    "artifact names collide after Unicode normalization",
                ));
            }
        }
        Ok(())
    }

    let mut entries = BTreeMap::new();
    collect(root, root, &mut entries)?;
    Ok(entries
        .into_iter()
        .map(|(name, entry)| NamedEntry { name, entry })
        .collect())
}

fn read_file<T>(path: &Path, read: impl FnOnce(&mut File) -> io::Result<T>) -> io::Result<T> {
    let initial = fs::symlink_metadata(path)?;
    if !initial.is_file() {
        return Err(invalid("published artifact is not a regular file"));
    }
    let mut file = open_source(path)?;
    let baseline = otohane_persistence::snapshot(&file)?;
    verify_stable_file(path, &file, &baseline).map_err(invalid)?;
    let value = read(&mut file)?;
    verify_stable_file(path, &file, &baseline).map_err(invalid)?;
    Ok(value)
}
