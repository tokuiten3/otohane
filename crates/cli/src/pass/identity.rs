use crate::util::InvalidResultExt;
use std::{collections::BTreeMap, io};

use sha2::{Digest, Sha256};

use otohane_io::build_artifacts::{BuildId, BuildInputs};
use otohane_plan::{decisions::Id, edit_v3::DropProof, snapshot::ContentHash};

use super::{
    checks::required_names, work_gain::GainReceipt, ExecutableIdentity, ScriptMatchSource,
};

pub(super) fn bound_hash(domain: &[u8], parts: &[&[u8]]) -> ContentHash {
    let mut digest = Sha256::new();
    digest.update(domain);
    for part in parts {
        digest.update(part);
    }
    ContentHash::from(digest)
}

pub(super) struct VoiceBuildIdentity<'a> {
    pub snapshot: ContentHash,
    pub timeline: ContentHash,
    pub renderer: ContentHash,
    pub analysis_id: ContentHash,
    pub decisions: ContentHash,
    pub settings: ContentHash,
    pub gain: &'a GainReceipt,
    pub drop_proofs: &'a BTreeMap<Id, DropProof>,
    pub local_voice_diff_lu: f64,
}

impl VoiceBuildIdentity<'_> {
    pub(super) fn build_id(&self, script_match: ContentHash) -> io::Result<BuildId> {
        let contract = drop_proof_contract(script_match, self.drop_proofs)?;
        let contract = qc_policy_contract(contract, self.local_voice_diff_lu)?;
        Ok(BuildId::from_inputs(BuildInputs {
            snapshot: self.snapshot,
            timeline: self.timeline,
            renderer: self.renderer,
            product_code_sha: ExecutableIdentity::product_code_sha(),
            check_contract: contract,
            analysis: self.analysis_id,
            decisions: build_decisions_binding(self.decisions, self.gain, self.settings)?,
        }))
    }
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
    Ok(ContentHash::of(contract.or_invalid()?))
}

fn drop_proof_contract(
    existing: ContentHash,
    proofs: &BTreeMap<Id, DropProof>,
) -> io::Result<ContentHash> {
    if proofs.is_empty() {
        return Ok(existing);
    }
    Ok(ContentHash::of(
        serde_json::to_vec(&("otohane.drop-proofs.v1", existing.to_hex(), proofs)).or_invalid()?,
    ))
}

fn qc_policy_contract(existing: ContentHash, local_voice_diff_lu: f64) -> io::Result<ContentHash> {
    let limit = if local_voice_diff_lu == 0.0 {
        0.0
    } else {
        local_voice_diff_lu
    };
    Ok(ContentHash::of(
        serde_json::to_vec(&("otohane.qc-policy.v1", existing.to_hex(), limit.to_bits()))
            .or_invalid()?,
    ))
}

fn build_decisions_binding(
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
        let evidence_sha256 = ContentHash::of(&evidence).to_hex();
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
                ContentHash::of(format!("[{names},{binding}]"))
            );
        }
    }

    #[test]
    fn qc_policy_contract_changes_with_local_voice_diff_lu_only() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Tr1.txt"), "こんにちは\n").unwrap();
        std::fs::write(root.join("Tr1.wav"), b"").unwrap();
        let write_work = |qc: &str| {
            std::fs::write(
                root.join("otohane.yaml"),
                format!(
                    "schema: otohane.work.v1\nwork_id: demo\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\ntracks: [Tr1]\n{qc}"
                ),
            )
            .unwrap();
            otohane_io::work::Work::load(root).unwrap()
        };
        let base_work = write_work("qc: { local_voice_diff_lu: 6.0 }\n");
        let tighter_work = write_work("qc: { local_voice_diff_lu: 2.0 }\n");
        assert_eq!(
            base_work.stage_hashes.build,
            tighter_work.stage_hashes.build
        );
        let seed = ContentHash::from([7; 32]);
        let base_contract =
            qc_policy_contract(seed, base_work.resolved_settings.qc.local_voice_diff_lu).unwrap();
        let tighter_contract =
            qc_policy_contract(seed, tighter_work.resolved_settings.qc.local_voice_diff_lu)
                .unwrap();
        assert_ne!(base_contract, tighter_contract);
    }
}
