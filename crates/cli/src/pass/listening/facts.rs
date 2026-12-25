use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::Path,
};

use otohane_io::{audio::with_verified_audio, edit_v3::decode_edit_v3};
use otohane_plan::{
    edit_v3::{DropContent, DropProof, SegmentKindV3},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    evidence::normalized_hash,
    hash_audio_range,
    receipt::{self, verified_drop_facts},
};
use crate::pass::{invalid, read};

pub(crate) const FACTS_SCHEMA: &str = "otohane.drop-facts.v1";
pub(super) const LEGACY_SCHEMA: &str = "otohane.drop-heard.v1";
const MIGRATE: &str = "otohane.drop-heard.v1 は直接使えません。`otohane attest migrate-v1 --manifest drop-heard.json --source WAV --out drop-facts.json` で一度だけ変換してください";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum FactClass {
    Silence,
    Noise,
    Staff,
    Breath,
    Performance,
    Unknown,
}

impl FactClass {
    pub(crate) fn as_drop_content(self) -> Option<&'static str> {
        match self {
            Self::Silence => Some("silence"),
            Self::Noise => Some("noise"),
            Self::Staff => Some("staff"),
            Self::Breath => Some("breath"),
            Self::Performance => Some("performance"),
            Self::Unknown => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Confidence {
    High,
    Medium,
    Low,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Authority {
    Attested,
    LogVerified,
    OwnerConfirmed,
}

impl Authority {
    pub(crate) fn is_independent(self) -> bool {
        matches!(self, Self::LogVerified | Self::OwnerConfirmed)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct FactKey {
    pub source_sha256: String,
    pub source_range: [i64; 2],
    pub context_range: [i64; 2],
    pub clip_wav_sha256: String,
}

/// What an earlier attestation of the same range said and where its evidence is kept.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PastFact {
    pub class: FactClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub authority: Authority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_sha256s: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sha256: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DropFact {
    pub source_sha256: String,
    pub source_range: [i64; 2],
    pub context_range: [i64; 2],
    pub clip_wav_sha256: String,
    pub class: FactClass,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub heard_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confidence: Option<Confidence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub authority: Authority,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pack_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub log_sha256s: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub receipt_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub history: Vec<PastFact>,
}

impl DropFact {
    pub(crate) fn key(&self) -> FactKey {
        FactKey {
            source_sha256: self.source_sha256.clone(),
            source_range: self.source_range,
            context_range: self.context_range,
            clip_wav_sha256: self.clip_wav_sha256.clone(),
        }
    }

    pub(crate) fn validate(&mut self) -> io::Result<()> {
        for sha in [&mut self.source_sha256, &mut self.clip_wav_sha256]
            .into_iter()
            .chain(&mut self.pack_sha256)
            .chain(&mut self.evidence_sha256)
            .chain(&mut self.log_sha256s)
            .chain(&mut self.receipt_sha256)
            .chain(self.history.iter_mut().flat_map(|past| {
                (past.pack_sha256.iter_mut())
                    .chain(&mut past.evidence_sha256)
                    .chain(&mut past.log_sha256s)
                    .chain(&mut past.receipt_sha256)
            }))
        {
            *sha = normalized_hash(sha)?;
        }
        let ([start, end], [before, after]) = (self.source_range, self.context_range);
        if start < 0 || start >= end || before < 0 || before > start || after < end {
            return Err(invalid(
                "drop fact ranges must satisfy 0 <= context start <= start < end <= context end",
            ));
        }
        Ok(())
    }

    /// Every receipt this fact or its history still refers to.
    pub(crate) fn receipts(&self) -> impl Iterator<Item = &String> {
        self.receipt_sha256.iter().chain(
            self.history
                .iter()
                .filter_map(|past| past.receipt_sha256.as_ref()),
        )
    }

    fn as_past(&self) -> PastFact {
        PastFact {
            class: self.class,
            heard_text: self.heard_text.clone(),
            confidence: self.confidence,
            note: self.note.clone(),
            authority: self.authority,
            model: self.model.clone(),
            pack_sha256: self.pack_sha256.clone(),
            evidence_sha256: self.evidence_sha256.clone(),
            log_sha256s: self.log_sha256s.clone(),
            receipt_sha256: self.receipt_sha256.clone(),
        }
    }

    /// Settles two facts about the same key; the one that no longer decides is kept as history.
    fn merged_with(mut self, mut incoming: Self) -> Self {
        let mut history = std::mem::take(&mut self.history);
        let later = std::mem::take(&mut incoming.history);
        let (mut kept, other) = if incoming.supersedes(&self) {
            (incoming, self)
        } else {
            (self, incoming)
        };
        history.push(other.as_past());
        history.extend(later);
        let current = kept.as_past();
        for past in history {
            if past != current && !kept.history.contains(&past) {
                kept.history.push(past);
            }
        }
        kept
    }

    fn supersedes(&self, known: &Self) -> bool {
        use FactClass::Performance;
        let owner = |fact: &Self| fact.authority == Authority::OwnerConfirmed;
        match (owner(self), owner(known)) {
            (true, _) => true,
            (false, true) => false,
            _ if self.class != known.class && known.class == Performance => false,
            _ if self.class != known.class && self.class == Performance => true,
            _ => self.authority >= known.authority,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FactStore {
    pub schema: String,
    pub facts: Vec<DropFact>,
}

impl FactStore {
    pub(crate) fn validate(&mut self) -> io::Result<()> {
        if self.schema == LEGACY_SCHEMA {
            return Err(invalid(MIGRATE));
        }
        if self.schema != FACTS_SCHEMA {
            return Err(invalid("unsupported drop-facts schema"));
        }
        let mut keys = BTreeSet::new();
        for fact in &mut self.facts {
            fact.validate()?;
            if !keys.insert(fact.key()) {
                return Err(invalid("duplicate drop fact for the same range"));
            }
        }
        Ok(())
    }
}

pub(crate) fn load_store(path: &Path) -> io::Result<(Vec<u8>, FactStore)> {
    let bytes = read(path)?;
    let document: Value = serde_json::from_slice(&bytes).map_err(invalid)?;
    if document.get("schema").and_then(Value::as_str) == Some(LEGACY_SCHEMA) {
        return Err(invalid(MIGRATE));
    }
    let mut store: FactStore = serde_json::from_value(document).map_err(invalid)?;
    store.validate()?;
    Ok((bytes, store))
}

/// Points at `migrate-v1` when only the retired file exists where `path` was expected.
pub(crate) fn refuse_legacy(path: &Path) -> io::Result<()> {
    let retired = path.with_file_name("drop-heard.json");
    if !path.try_exists()? && retired != path && retired.is_file() {
        return Err(invalid(MIGRATE));
    }
    Ok(())
}

pub(crate) fn verified_bytes(path: &Path) -> io::Result<Vec<u8>> {
    Ok(load_store(path)?.0)
}

pub(crate) fn merge_facts(existing: Vec<DropFact>, incoming: Vec<DropFact>) -> Vec<DropFact> {
    let mut merged: BTreeMap<FactKey, DropFact> = BTreeMap::new();
    for fact in existing.into_iter().chain(incoming) {
        let key = fact.key();
        let fact = match merged.remove(&key) {
            Some(known) => known.merged_with(fact),
            None => fact,
        };
        merged.insert(key, fact);
    }
    merged.into_values().collect()
}

/// Picks the fact that may decide this audio. Owner confirmation wins; otherwise any performance does.
fn deciding<'a>(facts: impl IntoIterator<Item = &'a DropFact>) -> Option<&'a DropFact> {
    facts.into_iter().reduce(
        |known, fact| {
            if fact.supersedes(known) {
                fact
            } else {
                known
            }
        },
    )
}

/// Re-derives an independent fact from its listening receipt. The stored class and authority are
/// only an index, so an edited or unreceipted fact is refused.
fn confirm(fact: &DropFact, receipts: &Path, source: &Path) -> io::Result<()> {
    let receipt = fact.receipt_sha256.as_deref().ok_or_else(|| {
        invalid(format!(
            "drop-facts {:?} claims {:?} without a listening receipt",
            fact.source_range, fact.authority
        ))
    })?;
    let derived = verified_drop_facts(receipts, receipt, source, &fact.source_sha256)?;
    if !states(&derived, fact) {
        return Err(invalid(format!(
            "drop-facts {:?} differs from its listening receipt",
            fact.source_range
        )));
    }
    Ok(())
}

fn states(derived: &[DropFact], fact: &DropFact) -> bool {
    derived
        .iter()
        .any(|derived| derived.key() == fact.key() && derived.as_past() == fact.as_past())
}

pub(crate) fn apply_to_ledger(
    ledger_bytes: &[u8],
    facts_path: &Path,
    source_audio: &Path,
) -> io::Result<crate::pass::edit::ListenedLedger> {
    let ledger = decode_edit_v3(std::str::from_utf8(ledger_bytes).map_err(invalid)?)?;
    let store = load_store(facts_path)?.1;
    let receipts = receipt::root_for(facts_path);
    let source_sha = ledger.binding().sha256().to_owned();
    let expected_hash = ContentHash::parse_hex(&source_sha).map_err(invalid)?;
    let mut by_range: BTreeMap<[i64; 2], Vec<&DropFact>> = BTreeMap::new();
    for fact in store.facts.iter().filter(|f| f.source_sha256 == source_sha) {
        by_range.entry(fact.source_range).or_default().push(fact);
    }
    let candidates: Vec<(usize, [i64; 2])> = ledger
        .resolved_segments()
        .enumerate()
        .filter(|(_, (segment, _))| matches!(segment.kind, SegmentKindV3::Drop { .. }))
        .map(|(index, (_, range))| (index, [range.start().value(), range.end().value()]))
        .filter(|(_, span)| by_range.contains_key(span))
        .collect();
    if candidates.is_empty() {
        return Ok((ledger, BTreeMap::new(), BTreeMap::new()));
    }
    let hashes = with_verified_audio(source_audio, expected_hash, |reader| {
        let info = reader.info();
        if info.frames != ledger.binding().frame_count() as u64
            || info.sample_rate != ledger.binding().clock().rate().hz()
        {
            return Err(invalid("台帳の音声時計が原音と一致しません"));
        }
        candidates
            .iter()
            .map(|&(_, [start, end])| hash_audio_range(reader, (start, end)))
            .collect::<io::Result<Vec<_>>>()
    })?;

    let mut raw: Value = serde_json::from_slice(ledger_bytes).map_err(invalid)?;
    let segments: Vec<_> = ledger.resolved_segments().map(|(s, _)| s).collect();
    let mut proofs = BTreeMap::new();
    let mut heard_texts = BTreeMap::new();
    for ((index, span), actual) in candidates.into_iter().zip(hashes) {
        let facts = &by_range[&span];
        if !facts.iter().any(|fact| fact.clip_wav_sha256 == actual) {
            return Err(invalid(
                "drop-facts の clip_wav_sha256 が原音区間の波形と一致しません",
            ));
        }
        let Some(fact) = deciding(
            facts
                .iter()
                .copied()
                .filter(|fact| fact.clip_wav_sha256 == actual),
        ) else {
            continue;
        };
        let content = fact.class.as_drop_content();
        let proof = match (fact.authority, fact.class) {
            (_, FactClass::Unknown) | (Authority::Attested, FactClass::Performance) => {
                DropProof::Unresolved
            }
            (Authority::Attested, _) => continue,
            (Authority::LogVerified, _) => DropProof::LogVerified,
            (Authority::OwnerConfirmed, _) => DropProof::OwnerConfirmed,
        };
        if fact.authority.is_independent() {
            confirm(fact, &receipts, source_audio)?;
        }
        proofs.insert(segments[index].id.clone(), proof);
        if proof == DropProof::LogVerified {
            if let Some(text) = fact
                .heard_text
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty())
            {
                heard_texts.insert(segments[index].id.clone(), text.to_owned());
            }
        }
        let Some(content) = content.filter(|_| proof.is_confirmed()) else {
            continue;
        };
        let segment = &mut raw["segments"][index];
        segment["heard"] = json!(ledger.binding().clip_id("drop", index));
        let protected = matches!(
            segments[index].kind,
            SegmentKindV3::Drop {
                content: Some(DropContent::Performance),
                ..
            }
        );
        if !protected || fact.authority == Authority::OwnerConfirmed {
            segment["content"] = json!(content);
        }
    }
    Ok((decode_edit_v3(&raw.to_string())?, proofs, heard_texts))
}

type ClipFacts<'a> = BTreeMap<([i64; 2], &'a str), Vec<&'a DropFact>>;

fn by_clip<'a>(store: &'a FactStore, source_sha256: &str) -> ClipFacts<'a> {
    let mut clips = ClipFacts::new();
    for fact in store
        .facts
        .iter()
        .filter(|f| f.source_sha256 == source_sha256)
    {
        clips
            .entry((fact.source_range, &fact.clip_wav_sha256))
            .or_default()
            .push(fact);
    }
    clips
}

/// Facts that may replace another listening pass: independent, settled, and still proven by their
/// receipts. Every other entry is a cache miss.
pub(crate) fn reusable_facts(
    path: &Path,
    source_audio: &Path,
    source_sha256: &str,
) -> io::Result<BTreeMap<FactKey, FactClass>> {
    let store = load_store(path)?.1;
    let source_sha256 = normalized_hash(source_sha256)?;
    let receipts = receipt::root_for(path);
    let mut opened = BTreeMap::new();
    let mut proven = |fact: &DropFact| {
        let Some(id) = fact.receipt_sha256.as_ref() else {
            return false;
        };
        opened
            .entry(id.clone())
            .or_insert_with(|| {
                verified_drop_facts(&receipts, id, source_audio, &source_sha256).ok()
            })
            .as_ref()
            .is_some_and(|derived| states(derived, fact))
    };
    let mut out = BTreeMap::new();
    for facts in by_clip(&store, &source_sha256).into_values() {
        let Some(chosen) = deciding(facts.iter().copied()).filter(|fact| {
            fact.authority.is_independent() && fact.class != FactClass::Unknown && proven(fact)
        }) else {
            continue;
        };
        for fact in facts {
            if fact.authority.is_independent() && fact.class == chosen.class && proven(fact) {
                out.insert(fact.key(), fact.class);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::listening::test_support::sha;

    fn fact(class: FactClass, authority: Authority) -> DropFact {
        DropFact {
            source_sha256: sha('a'),
            source_range: [48_000, 96_000],
            context_range: [0, 144_000],
            clip_wav_sha256: sha('b'),
            class,
            heard_text: None,
            confidence: None,
            note: None,
            authority,
            model: None,
            pack_sha256: None,
            evidence_sha256: None,
            log_sha256s: vec![],
            receipt_sha256: None,
            history: vec![],
        }
    }

    #[test]
    fn only_the_owner_overrides_performance() {
        use Authority::{Attested, LogVerified, OwnerConfirmed};
        use FactClass::{Noise, Performance, Unknown};
        for (known, incoming, expected) in [
            (
                (Performance, LogVerified),
                (Noise, LogVerified),
                Performance,
            ),
            ((Performance, Attested), (Noise, LogVerified), Performance),
            ((Noise, LogVerified), (Performance, Attested), Performance),
            ((Performance, LogVerified), (Noise, OwnerConfirmed), Noise),
            ((Noise, OwnerConfirmed), (Performance, LogVerified), Noise),
            ((Noise, LogVerified), (Unknown, Attested), Noise),
            ((Unknown, LogVerified), (Noise, LogVerified), Noise),
        ] {
            let merged = merge_facts(
                vec![fact(known.0, known.1)],
                vec![fact(incoming.0, incoming.1)],
            );
            assert_eq!(merged.len(), 1);
            assert_eq!(merged[0].class, expected, "{known:?} then {incoming:?}");
            let [past] = merged[0].history.as_slice() else {
                panic!("{:?}", merged[0]);
            };
            let mut reports = [
                (merged[0].class, merged[0].authority),
                (past.class, past.authority),
            ];
            let mut given = [known, incoming];
            reports.sort();
            given.sort();
            assert_eq!(reports, given);
        }
    }

    #[test]
    fn merging_appends_each_replaced_attestation_once() {
        let attested = |class, authority, receipt: char| DropFact {
            receipt_sha256: Some(sha(receipt)),
            evidence_sha256: Some(sha(receipt)),
            ..fact(class, authority)
        };
        let first = attested(FactClass::Noise, Authority::LogVerified, '1');
        let second = attested(FactClass::Performance, Authority::LogVerified, '2');
        let owner = attested(FactClass::Noise, Authority::OwnerConfirmed, '3');
        let mut facts = vec![first.clone()];
        for incoming in [&second, &first, &second, &owner, &owner, &first] {
            facts = merge_facts(facts, vec![incoming.clone()]);
        }
        let [merged] = facts.as_slice() else {
            panic!("{facts:?}");
        };
        assert_eq!(merged.as_past(), owner.as_past());
        assert_eq!(merged.history, [first.as_past(), second.as_past()]);
        assert_eq!(
            merged.receipts().cloned().collect::<Vec<_>>(),
            [sha('3'), sha('1'), sha('2')]
        );
        let other = merge_facts(vec![second.clone()], vec![first.clone()]);
        assert_eq!(merge_facts(facts.clone(), other)[0].history.len(), 2);
    }

    #[test]
    fn another_context_is_another_fact() {
        let wide = fact(FactClass::Noise, Authority::LogVerified);
        let bare = DropFact {
            context_range: wide.source_range,
            log_sha256s: vec![sha('c')],
            ..wide.clone()
        };
        let mut store = FactStore {
            schema: FACTS_SCHEMA.into(),
            facts: merge_facts(vec![wide.clone()], vec![bare.clone()]),
        };
        store.validate().unwrap();
        assert_eq!(store.facts, [wide, bare]);
    }
}
