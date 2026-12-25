use crate::commands::util::InvalidResultExt;
use std::{collections::BTreeMap, io};

use sha2::{Digest, Sha256};

use otohane_plan::{decisions::Id, edit_v3::DropProof, snapshot::ContentHash};
use otohane_render::cutcheck::script::RecordedScriptMatch;

use super::{checks::required_names, digest, work_gain::GainReceipt, VoicePassOptions};

pub(super) fn bound_hash(domain: &[u8], parts: &[&[u8]]) -> ContentHash {
    let mut digest = Sha256::new();
    digest.update(domain);
    for part in parts {
        digest.update(part);
    }
    ContentHash::from(<[u8; 32]>::from(digest.finalize()))
}

pub(super) fn script_match_contract(
    options: &VoicePassOptions<'_>,
    unmeasured: Option<&str>,
) -> io::Result<ContentHash> {
    let recorded = options
        .recorded_script_match
        .map(RecordedScriptMatch::sha256);
    let live = options
        .live_script_match
        .as_ref()
        .filter(|_| recorded.is_none());
    let contract = if let Some(runtime) = live {
        serde_json::to_vec(&(required_names(), &runtime.provider, unmeasured))
    } else {
        serde_json::to_vec(&(required_names(), recorded.map(ContentHash::to_hex)))
    };
    digest(&contract.or_invalid()?)
}

/// Binds what proved each drop, so stronger or weaker proof makes another build.
pub(super) fn drop_proof_contract(
    existing: ContentHash,
    proofs: &BTreeMap<Id, DropProof>,
) -> io::Result<ContentHash> {
    if proofs.is_empty() {
        return Ok(existing);
    }
    digest(
        &serde_json::to_vec(&("otohane.drop-proofs.v1", existing.to_hex(), proofs)).or_invalid()?,
    )
}

pub(super) fn build_decisions_binding(
    decisions: ContentHash,
    gain: &GainReceipt,
    settings: ContentHash,
) -> io::Result<ContentHash> {
    let receipt = serde_json::to_vec(gain).or_invalid()?;
    Ok(bound_hash(
        b"otohane.decision-work-gain-and-build-settings.v1\0",
        &[decisions.as_bytes(), settings.as_bytes(), &receipt],
    ))
}
