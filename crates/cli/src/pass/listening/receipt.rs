use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use otohane_io::{
    audio::{with_verified_audio, AudioInfo},
    filesystem::{publish_directory, resolve_input, CopyStrategy},
    snapshot::hash_path,
};
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};

use super::{
    attest::{self, DropAnswer, MixAnswer, MixAttestation},
    evidence::normalized_hash,
    facts::{Authority, DropFact},
    invalid,
    pack::{DropPack, MixPack},
    write_audio_ranges, Frames,
};
use crate::{commands::util::sha256_hex, pass::read};

const SCHEMA: &str = "otohane.listening-receipt.v1";
const FILE: &str = "receipt.json";
pub(super) const PACK: &str = "pack.json";
pub(super) const VERDICTS: &str = "verdicts.json";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Kind {
    DropPack,
    MixPack,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    schema: String,
    kind: Kind,
    authority: Authority,
    files: BTreeMap<String, String>,
    logs: Vec<String>,
}

pub(super) fn root_for(evidence: &Path) -> PathBuf {
    evidence.with_extension("receipts")
}

fn log_name(sha256: &str) -> String {
    format!("log-{sha256}.jsonl")
}

fn write_private(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(bytes)?;
    otohane_foundation::platform::private_mode(path, 0o600)
}

fn copy_private(source: &Path, dest: &Path) -> io::Result<()> {
    let resolved = resolve_input(source)?;
    otohane_persistence::clone_or_copy_with_umask(&resolved, dest, CopyStrategy::Auto, 0o600)?;
    otohane_foundation::platform::private_mode(dest, 0o600)
}

fn encode_receipt(
    kind: Kind,
    authority: Authority,
    documents: &[(&str, &[u8])],
    log_sha256s: &[String],
) -> io::Result<(String, Vec<u8>)> {
    let receipt = Receipt {
        schema: SCHEMA.into(),
        kind,
        authority,
        files: documents
            .iter()
            .map(|(name, bytes)| ((*name).to_owned(), sha256_hex(bytes)))
            .collect(),
        logs: log_sha256s.to_vec(),
    };
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
    let id = sha256_hex(&bytes);
    Ok((id, bytes))
}

pub(super) fn preview_id(
    kind: Kind,
    authority: Authority,
    documents: &[(&str, &[u8])],
    log_sha256s: &[String],
) -> io::Result<String> {
    Ok(encode_receipt(kind, authority, documents, log_sha256s)?.0)
}

fn create_private_root(root: &Path) -> io::Result<()> {
    if let Some(parent) = root.parent().filter(|path| !path.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    otohane_persistence::durable_mkdirs(root, 0o700)?;
    otohane_foundation::platform::private_mode(root, 0o700)
}

pub(super) fn store(
    root: &Path,
    kind: Kind,
    authority: Authority,
    documents: &[(&str, &[u8])],
    logs: &[(String, PathBuf)],
) -> io::Result<String> {
    let log_sha256s: Vec<String> = logs.iter().map(|(sha, _)| sha.clone()).collect();
    let (id, bytes) = encode_receipt(kind, authority, documents, &log_sha256s)?;
    let target = root.join(&id);
    if target.try_exists()? {
        open(root, &id)?;
        return Ok(id);
    }
    create_private_root(root)?;
    publish_directory(&target, |stage| {
        otohane_foundation::platform::private_mode(stage, 0o700)?;
        for (name, body) in documents {
            write_private(&stage.join(name), body)?;
        }
        for (sha, path) in logs {
            let copy = stage.join(log_name(sha));
            copy_private(path, &copy)?;
            if hash_path(&copy)?.to_hex() != *sha {
                return Err(invalid("listening log changed while it was being recorded"));
            }
        }
        write_private(&stage.join(FILE), &bytes)
    })?;
    Ok(id)
}

struct Opened {
    receipt: Receipt,
    dir: PathBuf,
}

impl Opened {
    fn document(&self, name: &str) -> io::Result<Vec<u8>> {
        let bytes = read(&self.dir.join(name))?;
        if self.receipt.files.get(name) != Some(&sha256_hex(&bytes)) {
            return Err(invalid(format!("listening receipt {name} was modified")));
        }
        Ok(bytes)
    }

    fn logs(&self) -> Vec<PathBuf> {
        self.receipt
            .logs
            .iter()
            .map(|sha| self.dir.join(log_name(sha)))
            .collect()
    }
}

fn open(root: &Path, id: &str) -> io::Result<Opened> {
    let id = normalized_hash(id)?;
    let dir = root.join(&id);
    let bytes = read(&dir.join(FILE)).map_err(|error| {
        io::Error::new(
            error.kind(),
            format!("listening receipt {id} is unavailable: {error}"),
        )
    })?;
    if sha256_hex(&bytes) != id {
        return Err(invalid("listening receipt was modified"));
    }
    let receipt: Receipt = serde_json::from_slice(&bytes).map_err(invalid)?;
    if receipt.schema != SCHEMA
        || (receipt.authority == Authority::LogVerified) == receipt.logs.is_empty()
        || !receipt.authority.is_independent()
    {
        return Err(invalid("unsupported listening receipt"));
    }
    for sha in &receipt.logs {
        if hash_path(&dir.join(log_name(&normalized_hash(sha)?)))?.to_hex() != *sha {
            return Err(invalid("listening receipt log was modified"));
        }
    }
    Ok(Opened { receipt, dir })
}

pub(super) fn carry(from: &Path, to: &Path, ids: &BTreeSet<String>) -> io::Result<()> {
    for id in ids {
        let target = to.join(id);
        if from.join(id) == target || target.try_exists()? {
            continue;
        }
        let opened = open(from, id)?;
        create_private_root(to)?;
        publish_directory(&target, |stage| {
            otohane_foundation::platform::private_mode(stage, 0o700)?;
            for entry in fs::read_dir(&opened.dir)? {
                let entry = entry?;
                copy_private(&entry.path(), &stage.join(entry.file_name()))?;
            }
            Ok(())
        })?;
        open(to, id)?;
    }
    Ok(())
}

type Rendered<'a> = (&'a str, &'a str, Vec<Frames>, i64);

fn render(
    audio: &Path,
    sha256: &str,
    dir: &Path,
    media: &[Rendered<'_>],
) -> io::Result<(BTreeMap<String, PathBuf>, AudioInfo)> {
    let hash = ContentHash::parse_hex(sha256).map_err(invalid)?;
    with_verified_audio(audio, hash, |reader| {
        let mut out = BTreeMap::new();
        for (index, (id, expected, ranges, gap)) in media.iter().enumerate() {
            let path = dir.join(format!("{index}.wav"));
            write_audio_ranges(
                BufWriter::new(fs::File::create_new(&path)?),
                reader,
                ranges,
                *gap,
            )?;
            if hash_path(&path)?.to_hex() != *expected {
                return Err(invalid(format!(
                    "listening receipt media {id} is not rendered from this audio"
                )));
            }
            out.insert((*id).to_owned(), path);
        }
        Ok((out, reader.info()))
    })
}

fn verify_drop(root: &Path, id: &str, source: &Path, sha256: &str) -> io::Result<Vec<DropFact>> {
    let opened = open(root, id)?;
    let authority = opened.receipt.authority;
    let scratch = super::scratch_dir()?;
    match opened.receipt.kind {
        Kind::DropPack => {
            let pack_bytes = opened.document(PACK)?;
            let pack: DropPack = serde_json::from_slice(&pack_bytes).map_err(invalid)?;
            if pack.source_sha256 != sha256 {
                return Err(invalid("listening receipt belongs to another source audio"));
            }
            let layout = pack.layout()?;
            let media: Vec<Rendered<'_>> = pack
                .reels
                .iter()
                .zip(&layout)
                .map(|(reel, ranges)| {
                    (
                        reel.reel_id.as_str(),
                        reel.wav_sha256.as_str(),
                        ranges.clone(),
                        pack.gap_frames(),
                    )
                })
                .collect();
            let (wavs, info) = render(source, sha256, scratch.path(), &media)?;
            pack.matches_audio(info)?;
            let verdicts = opened.document(VERDICTS)?;
            let accepted = attest::accept::<DropAnswer>(
                &pack.media(&wavs)?,
                &pack.item_media(),
                &sha256_hex(&pack_bytes),
                Some(&verdicts),
                &opened.logs(),
                authority,
            )?;
            attest::drop_facts(&pack, &sha256_hex(&pack_bytes), &accepted, Some(id))
        }
        Kind::MixPack => Err(invalid("mix receipts cannot confirm drop content")),
    }
}

type Key = (PathBuf, String, String);
type Verified = Arc<Vec<DropFact>>;

pub(super) fn verified_drop_facts(
    root: &Path,
    id: &str,
    source: &Path,
    sha256: &str,
) -> io::Result<Verified> {
    static CACHE: OnceLock<Mutex<HashMap<Key, Verified>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let key = (fs::canonicalize(root)?, id.to_owned(), sha256.to_owned());
    let poisoned = |_| io::Error::other("listening receipt cache is unavailable");
    if let Some(known) = cache.lock().map_err(poisoned)?.get(&key) {
        return Ok(known.clone());
    }
    let facts = Arc::new(verify_drop(root, id, source, sha256)?);
    cache
        .lock()
        .map_err(|_| io::Error::other("listening receipt cache is unavailable"))?
        .insert(key, facts.clone());
    Ok(facts)
}

pub(super) struct MixProof {
    /// Logs, sessions, or the owner behind this review; sharing any of them is the same listener.
    pub listeners: BTreeSet<String>,
    pub models: BTreeSet<String>,
    pub sections: BTreeMap<String, Frames>,
}

pub(super) fn verify_mix(
    root: &Path,
    claimed: &MixAttestation,
    mix: &Path,
) -> io::Result<MixProof> {
    let id = claimed
        .receipt_sha256
        .as_deref()
        .ok_or_else(|| invalid("independent mix attestation has no listening receipt"))?;
    let opened = open(root, id)?;
    if opened.receipt.kind != Kind::MixPack {
        return Err(invalid("listening receipt is not for a mix"));
    }
    let pack_bytes = opened.document(PACK)?;
    let pack: MixPack = serde_json::from_slice(&pack_bytes).map_err(invalid)?;
    let scratch = super::scratch_dir()?;
    let media: Vec<Rendered<'_>> = pack
        .sections
        .iter()
        .map(|section| {
            let [start, end] = section.program_range;
            (
                section.section_id.as_str(),
                section.wav_sha256.as_str(),
                vec![(start, end)],
                0,
            )
        })
        .collect();
    let (wavs, info) = render(mix, &pack.mix_sha256, scratch.path(), &media)?;
    pack.matches_audio(info)?;
    let accepted = attest::accept::<MixAnswer>(
        &pack.media(&wavs)?,
        &pack.item_media(),
        &sha256_hex(&pack_bytes),
        Some(&opened.document(VERDICTS)?),
        &opened.logs(),
        opened.receipt.authority,
    )?;
    let derived = attest::mix_attestation(&pack, &sha256_hex(&pack_bytes), &accepted, Some(id))?;
    if !derived.same_claims(claimed)? {
        return Err(invalid(
            "mix attestation differs from its listening receipt",
        ));
    }
    let listeners = if accepted.reports.is_empty() {
        BTreeSet::from(["owner".to_owned()])
    } else {
        accepted
            .reports
            .iter()
            .flat_map(|report| report.listener_keys())
            .collect()
    };
    Ok(MixProof {
        listeners,
        models: (accepted.reports.iter())
            .flat_map(|report| report.models.iter().cloned())
            .collect(),
        sections: pack
            .sections
            .iter()
            .map(|section| {
                let [start, end] = section.program_range;
                (section.section_id.clone(), (start, end))
            })
            .collect(),
    })
}
