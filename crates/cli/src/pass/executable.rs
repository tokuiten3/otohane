use std::{io, sync::OnceLock};

use otohane_io::{build_artifacts::BuildCheckout, snapshot::hash_path};
use otohane_plan::snapshot::ContentHash;
use otohane_provenance::attestation::EmbeddedAttestation;
use serde::{Deserialize, Serialize};

pub(crate) const PRODUCT_CODE: &str = env!("OTOHANE_PRODUCT_CODE_SHA256");
const ATTESTATION_JSON: &str = include_str!(concat!(env!("OUT_DIR"), "/checkout-attestation.json"));

fn embedded() -> &'static EmbeddedAttestation {
    static ATTESTATION: OnceLock<EmbeddedAttestation> = OnceLock::new();
    ATTESTATION.get_or_init(|| {
        serde_json::from_str(ATTESTATION_JSON).expect("embedded build attestation is valid JSON")
    })
}

pub(crate) fn prepare_resources() -> io::Result<()> {
    let _ = embedded();
    Ok(())
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ExecutableIdentity {
    pub(super) binary_sha256: String,
    pub(super) source_commit: Option<String>,
}

impl ExecutableIdentity {
    pub(crate) fn current() -> io::Result<Self> {
        let source_commit = match embedded() {
            EmbeddedAttestation::Unverified => None,
            EmbeddedAttestation::Checkout { commit } => Some(commit.clone()),
        };
        Ok(Self {
            binary_sha256: hash_path(&std::env::current_exe()?)?.to_hex(),
            source_commit,
        })
    }

    pub(super) fn product_code_sha() -> ContentHash {
        ContentHash::parse_hex(PRODUCT_CODE).expect("product code SHA-256")
    }

    pub(super) fn checkout(&self) -> BuildCheckout {
        if self.source_commit.is_some() {
            BuildCheckout::VerifiedClean
        } else {
            BuildCheckout::UncommittedOrUnknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compile_time_commit_is_not_a_runtime_input() {
        let identity = ExecutableIdentity {
            binary_sha256: "a".repeat(64),
            source_commit: None,
        };
        assert_eq!(identity.checkout(), BuildCheckout::UncommittedOrUnknown);
        assert_eq!(
            serde_json::to_value(&identity).unwrap(),
            serde_json::json!({"binary_sha256": "a".repeat(64), "source_commit": null})
        );
    }
}
