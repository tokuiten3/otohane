use std::{
    collections::{BTreeMap, BTreeSet},
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::snapshot::hash_path;
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    atomic_write_json,
    attest::HELP,
    enum_value,
    facts::{Authority, DropFact, FactClass, FactStore, FACTS_SCHEMA, LEGACY_SCHEMA},
    invalid,
    log_check::{verify_rollout, MediaSpec},
    receipt::{self, Kind, Rendered},
    rollout::{read_rollout, Rollout},
    waveform::LOG_VERIFIED_NCC_MIN,
};
use crate::{
    commands::util::{sha256_hex, ArgCursor},
    pass::read,
};

const SESSION_URL: &str = "codex://session/";

#[derive(Deserialize)]
struct Manifest {
    schema: String,
    ledger_sha256: String,
    source_sha256: String,
    model: String,
    clips: Vec<Clip>,
}

#[derive(Deserialize)]
struct Clip {
    segment_id: String,
    heard: String,
    source_range: [i64; 2],
    content: FactClass,
    audio_sha256: String,
    response: String,
    conversation_url: String,
}

#[derive(Serialize)]
struct Target<'a> {
    segment_id: &'a str,
    heard: &'a str,
    source_range: [i64; 2],
}

impl Manifest {
    fn parse(bytes: &[u8]) -> io::Result<Self> {
        let manifest: Self = serde_json::from_slice(bytes).map_err(invalid)?;
        if manifest.schema != LEGACY_SCHEMA || manifest.clips.is_empty() {
            return Err(invalid("migrate-v1 needs a nonempty otohane.drop-heard.v1"));
        }
        let mut ranges = BTreeSet::new();
        for clip in &manifest.clips {
            let [start, end] = clip.source_range;
            if start < 0 || start >= end || !ranges.insert(clip.source_range) {
                return Err(invalid("drop-heard.v1 has an invalid or repeated range"));
            }
            if manifest.answer(&clip.response, clip)? != clip.content {
                return Err(invalid("drop-heard.v1 content differs from its response"));
            }
        }
        Ok(manifest)
    }

    fn answer(&self, response: &str, clip: &Clip) -> io::Result<FactClass> {
        let request = serde_json::to_vec(&(
            &self.schema,
            &self.ledger_sha256,
            &self.source_sha256,
            Target {
                segment_id: &clip.segment_id,
                heard: &clip.heard,
                source_range: clip.source_range,
            },
            &clip.audio_sha256,
        ))
        .map_err(invalid)?;
        let token = format!("{:.24}", sha256_hex(request));
        let words: Vec<_> = response.split_whitespace().collect();
        match words.as_slice() {
            [id, class] if *id == token => enum_value::<FactClass>(class)
                .filter(|class| *class != FactClass::Unknown)
                .ok_or_else(|| invalid("drop-heard.v1 response has no known class")),
            _ => Err(invalid("drop-heard.v1 response does not name its request")),
        }
    }

    fn fact(&self, clip: &Clip, evidence_sha256: &str) -> io::Result<DropFact> {
        let mut fact = DropFact {
            source_sha256: self.source_sha256.clone(),
            source_range: clip.source_range,
            context_range: clip.source_range,
            clip_wav_sha256: clip.audio_sha256.clone(),
            class: clip.content,
            heard_text: None,
            confidence: None,
            note: Some("log_not_verified: no log for this session".into()),
            authority: Authority::Attested,
            model: Some(self.model.clone()),
            pack_sha256: None,
            evidence_sha256: Some(evidence_sha256.into()),
            log_sha256s: Vec::new(),
            receipt_sha256: None,
            history: Vec::new(),
        };
        fact.validate()?;
        Ok(fact)
    }
}

#[derive(Serialize)]
pub(super) struct RejectedLog<'a> {
    log: &'a Path,
    #[serde(skip_serializing_if = "Option::is_none")]
    segment_id: Option<String>,
    reason: String,
}

pub(super) struct Derived<'a> {
    pub facts: Vec<DropFact>,
    pub rejected: Vec<RejectedLog<'a>>,
}

/// Facts for every clip. A clip is `log_verified` only when a supplied log is its own session,
/// heard the whole clip and ended with the recorded answer. A log that fails leaves only its own
/// clip `attested`, with the reason in the note.
pub(super) fn derive<'a>(
    manifest_bytes: &[u8],
    source: &Path,
    source_sha256: &str,
    logs: &'a [PathBuf],
    scratch: &Path,
    receipt_sha256: Option<&str>,
) -> io::Result<Derived<'a>> {
    let manifest = Manifest::parse(manifest_bytes)?;
    if manifest.source_sha256 != source_sha256 {
        return Err(invalid("drop-heard.v1 belongs to another source audio"));
    }
    let evidence = sha256_hex(manifest_bytes);
    let names: Vec<_> = (0..manifest.clips.len()).map(|i| i.to_string()).collect();
    let media: Vec<Rendered<'_>> = manifest
        .clips
        .iter()
        .zip(&names)
        .map(|(clip, name)| {
            let [start, end] = clip.source_range;
            (
                name.as_str(),
                clip.audio_sha256.as_str(),
                vec![(start, end)],
                0,
            )
        })
        .collect();
    let (wavs, info) = receipt::render(source, source_sha256, scratch, &media)?;
    let sessions: BTreeMap<_, _> = manifest
        .clips
        .iter()
        .enumerate()
        .filter_map(|(index, clip)| Some((clip.conversation_url.strip_prefix(SESSION_URL)?, index)))
        .collect();
    let mut facts = manifest
        .clips
        .iter()
        .map(|clip| manifest.fact(clip, &evidence))
        .collect::<io::Result<Vec<_>>>()?;
    let check = |index: usize, log: Rollout| -> io::Result<String> {
        let clip = &manifest.clips[index];
        let [start, end] = clip.source_range;
        let target = MediaSpec {
            wav_sha256: String::new(),
            id: names[index].clone(),
            wav: wavs[&names[index]].clone(),
            names: Vec::new(),
            duration_seconds: (end - start) as f64 / f64::from(info.sample_rate),
            mp4_duration_seconds: None,
        };
        let report = verify_rollout(log, &[target], LOG_VERIFIED_NCC_MIN)?;
        let mut problems = report.problems();
        if !report.covers(&names[index]) {
            problems.push("incomplete_coverage".into());
        }
        if !report.models.contains(&manifest.model) {
            problems.push("model_mismatch".into());
        }
        let spoken = report.final_answer.as_deref().unwrap_or_default();
        if manifest.answer(spoken, clip).ok() != Some(clip.content) {
            problems.push("unbound_answer".into());
        }
        if !problems.is_empty() {
            return Err(invalid(problems.join(", ")));
        }
        Ok(report.log_sha256)
    };
    let mut rejected = Vec::new();
    for path in logs {
        let mut segment_id = None;
        let outcome = read_rollout(path).and_then(|log| {
            let index = *log
                .session_id
                .as_deref()
                .and_then(|id| sessions.get(id))
                .ok_or_else(|| invalid("not_a_manifest_session"))?;
            segment_id = Some(manifest.clips[index].segment_id.clone());
            if facts[index].authority == Authority::LogVerified {
                return Err(invalid("session_already_verified_by_another_log"));
            }
            let checked = check(index, log);
            let fact = &mut facts[index];
            match &checked {
                Ok(sha256) => {
                    fact.authority = Authority::LogVerified;
                    fact.log_sha256s = vec![sha256.clone()];
                    fact.receipt_sha256 = receipt_sha256.map(str::to_owned);
                    fact.note = None;
                }
                Err(reason) => fact.note = Some(format!("log_not_verified: {reason}")),
            }
            checked
        });
        if let Err(reason) = outcome {
            rejected.push(RejectedLog {
                log: path,
                segment_id,
                reason: reason.to_string(),
            });
        }
    }
    Ok(Derived { facts, rejected })
}

fn session_logs(paths: &[&str], manifest: &Manifest) -> io::Result<Vec<PathBuf>> {
    let sessions: Vec<_> = manifest
        .clips
        .iter()
        .filter_map(|clip| clip.conversation_url.strip_prefix(SESSION_URL))
        .collect();
    let mut out = Vec::new();
    for path in paths.iter().map(Path::new) {
        if !path.is_dir() {
            out.push(path.to_path_buf());
            continue;
        }
        let mut found = Vec::new();
        for entry in fs::read_dir(path)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if sessions
                .iter()
                .any(|id| name.strip_suffix(".jsonl").is_some_and(|s| s.ends_with(id)))
            {
                found.push(entry.path());
            }
        }
        found.sort();
        out.extend(found);
    }
    Ok(out)
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let words: Vec<_> = args.iter().filter(|w| *w != "--json").cloned().collect();
    let mut cursor = ArgCursor::new(&words);
    let mut single: BTreeMap<&str, &str> = BTreeMap::new();
    let mut log_paths = Vec::new();
    while let Some(flag) = cursor.next() {
        let value = cursor.value().ok_or_else(|| invalid(HELP))?;
        match flag {
            "--log" => log_paths.push(value),
            "--manifest" | "--source" | "--out" => {
                if single.insert(flag, value).is_some() {
                    return Err(invalid(format!("duplicate {flag}")));
                }
            }
            _ => return Err(invalid(format!("unsupported argument {flag}\n{HELP}"))),
        }
    }
    let required = |flag| single.get(flag).map(Path::new).ok_or_else(|| invalid(HELP));
    let (manifest_path, source, out) = (
        required("--manifest")?,
        required("--source")?,
        required("--out")?,
    );
    if out.try_exists()? {
        return Err(invalid(
            "migrate-v1 writes a new file; --out already exists",
        ));
    }
    let bytes = read(manifest_path)?;
    let manifest = Manifest::parse(&bytes)?;
    let source_sha256 = ContentHash::parse_hex(&manifest.source_sha256)
        .map_err(invalid)?
        .to_hex();
    let logs = session_logs(&log_paths, &manifest)?;
    let scratch = tempfile::tempdir()?;
    let Derived {
        mut facts,
        rejected,
    } = derive(&bytes, source, &source_sha256, &logs, scratch.path(), None)?;
    let recorded: BTreeSet<_> = facts.iter().flat_map(|f| &f.log_sha256s).collect();
    let mut accepted = BTreeMap::new();
    for path in &logs {
        let sha256 = hash_path(path)?.to_hex();
        if recorded.contains(&sha256) {
            accepted.entry(sha256).or_insert_with(|| path.clone());
        }
    }
    let receipt = if recorded.is_empty() {
        None
    } else {
        Some(receipt::store(
            &receipt::root_for(out),
            Kind::DropHeardV1,
            Authority::LogVerified,
            &[(receipt::MANIFEST, &bytes)],
            &accepted.into_iter().collect::<Vec<_>>(),
        )?)
    };
    for fact in facts
        .iter_mut()
        .filter(|fact| fact.authority == Authority::LogVerified)
    {
        fact.receipt_sha256.clone_from(&receipt);
    }
    let verified = facts
        .iter()
        .filter(|fact| fact.authority == Authority::LogVerified)
        .count();
    facts.sort_by_key(DropFact::key);
    let attested_ranges: Vec<_> = facts
        .iter()
        .filter(|fact| fact.authority == Authority::Attested)
        .map(|fact| json!({"source_range": fact.source_range, "reason": fact.note}))
        .collect();
    let mut store = FactStore {
        schema: FACTS_SCHEMA.into(),
        facts,
    };
    store.validate()?;
    atomic_write_json(out, &store)?;
    Ok(json!({
        "schema": FACTS_SCHEMA,
        "out": out,
        "migrated_from": LEGACY_SCHEMA,
        "facts_count": store.facts.len(),
        "log_verified": verified,
        "attested": store.facts.len() - verified,
        "attested_ranges": attested_ranges,
        "rejected_logs": rejected,
        "receipt_sha256": receipt,
    }))
}
