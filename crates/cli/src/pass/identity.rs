use crate::util::InvalidResultExt;
use std::{collections::BTreeMap, io};

use sha2::{Digest, Sha256};

use otohane_plan::{decisions::Id, edit_v3::DropProof, snapshot::ContentHash};

use super::{checks::required_names, digest, work_gain::GainReceipt, ScriptMatchSource};

pub(super) fn bound_hash(domain: &[u8], parts: &[&[u8]]) -> ContentHash {
    let mut digest = Sha256::new();
    digest.update(domain);
    for part in parts {
        digest.update(part);
    }
    ContentHash::from(<[u8; 32]>::from(digest.finalize()))
}

pub(super) fn script_match_contract(
    source: Option<&ScriptMatchSource<'_>>,
    unmeasured: Option<&str>,
) -> io::Result<ContentHash> {
    let contract = match source {
        Some(ScriptMatchSource::Live(runtime)) => {
            serde_json::to_vec(&(required_names(), &runtime.provider, unmeasured))
        }
        Some(ScriptMatchSource::Recorded(recorded)) => {
            serde_json::to_vec(&(required_names(), recorded.sha256().to_hex()))
        }
        None => serde_json::to_vec(&(required_names(), None::<String>)),
    };
    digest(&contract.or_invalid()?)
}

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

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_render::cutcheck::script::{CloudScriptMatch, RecordedScriptMatch};
    use serde_json::json;

    #[test]
    fn script_match_source_binds_the_check_contract() {
        let sha = "ab".repeat(32);
        let evidence = json!({
            "schema": "otohane.cutcheck-transcript-evidence.v1",
            "snapshot_sha256": sha, "timeline_sha256": sha, "script_sha256": sha,
            "edit_sha256": sha, "voice_pcm_sha256": sha, "provider": "recorded",
            "script_kana": {},
            "raw": {"text": "", "times": []}, "output": {"text": "", "times": []},
        })
        .to_string();
        let recorded = RecordedScriptMatch::decode(evidence.as_bytes()).unwrap();
        let live = ScriptMatchSource::Live(CloudScriptMatch {
            provider: json!({"name": "cloud"}),
            transcribe: Box::new(|_, _, _, _, _| Ok(json!(null))),
        });
        let names = r#"["mix.geometry","voice.geometry","mix.saturation","mix.true_peak","voice.cutcheck.alignment","voice.cutcheck.source-ctc-boundary","voice.script_check"]"#;
        let evidence_sha256 = digest(evidence.as_bytes()).unwrap().to_hex();
        for (source, unmeasured, binding) in [
            (None, Some("offline"), "null".to_owned()),
            (
                Some(&ScriptMatchSource::Recorded(&recorded)),
                Some("offline"),
                format!(r#""{evidence_sha256}""#),
            ),
            (Some(&live), None, r#"{"name":"cloud"},null"#.into()),
            (
                Some(&live),
                Some("offline"),
                r#"{"name":"cloud"},"offline""#.into(),
            ),
        ] {
            assert_eq!(
                script_match_contract(source, unmeasured).unwrap(),
                digest(format!("[{names},{binding}]").as_bytes()).unwrap()
            );
        }
    }
}
