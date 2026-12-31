use crate::{Error, Result};
use otohane_plan::{
    observation::{
        MethodIdentity, Observation, ObservationInput, ObservationOrigin, ObservationProvenance,
        ObservationProvenanceInput, ObservationState, ObservationSubject, ObservationValue,
    },
    snapshot::{AudioIdentity, ContentHash, InputSnapshot},
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

mod alignment;
mod asr;
mod ctc;
pub mod dialogue;
pub mod gaps;
mod line_reading;
pub use alignment::align_ctc;
pub use asr::{live_asr, load_replay, publish_replay, replay_key};
pub use ctc::{
    ctc_replay_key, live_ctc_emissions, load_ctc_replay, publish_ctc_replay, RawEmissions,
};
pub use line_reading::{check_line_reading, LineReadingCheck, LineReadingMatch};

#[derive(Clone)]
pub struct Binding {
    pub id: String,
    pub subject: ObservationSubject,
}

impl Binding {
    fn audio<'a>(&self, snapshot: &'a InputSnapshot) -> Result<&'a AudioIdentity> {
        snapshot
            .audio(self.subject.role)
            .ok_or_else(|| Error::value("source audio missing"))
    }

    fn observed(
        &self,
        snapshot: &InputSnapshot,
        method: &MethodIdentity,
        origin: ObservationOrigin,
        provenance: ObservationProvenance,
        value: ObservationValue,
    ) -> Result<Observation> {
        Observation::new(
            ObservationInput {
                id: self.id.clone(),
                snapshot_id: snapshot.identity(),
                subject: self.subject.clone(),
                method: Some(method.clone()),
                origin: Some(origin),
                state: ObservationState::Observed(value),
                provenance: Some(provenance),
            },
            snapshot,
        )
        .map_err(Error::from)
    }

    fn replay_key(
        &self,
        snapshot: &InputSnapshot,
        method_projection: Option<Value>,
        schema: &str,
    ) -> Result<Option<ContentHash>> {
        let Some(method_projection) = method_projection else {
            return Ok(None);
        };
        let audio = self.audio(snapshot)?;
        let range = self.subject.range;
        if self.subject.media_id.as_ref() != Some(audio.media().id())
            || !snapshot.bundle().extent().contains(range)?
        {
            return Err(Error::value("source binding mismatch"));
        }
        let identity = serde_json::json!({"schema":schema, "source_sha256":audio.sha256().to_hex(), "source_range":[range.start().value(),range.end().value()], "sample_rate":audio.clock().rate().hz(), "method":method_projection});
        let digest = Sha256::digest(serde_json::to_vec(&identity)?);
        Ok(Some(ContentHash::from(<[u8; 32]>::from(digest))))
    }
}

fn worker_provenance(identity: &Value) -> Result<ObservationProvenance> {
    let aligner = &identity["aligner"];
    let mut environment = BTreeMap::new();
    for (section, object, fields) in [
        (
            "aligner",
            aligner,
            &["ctc_threads", "torch", "numpy", "python"][..],
        ),
        (
            "emission",
            &aligner["emission"],
            &[
                "runtime_os_build",
                "device",
                "batch_size",
                "threads",
                "torch_build_digest",
                "cuda_version",
                "cudnn_version",
                "gpu_name",
                "gpu_capability",
                "gpu_total_memory",
                "cuda_identity",
            ][..],
        ),
    ] {
        for field in fields {
            if let Some(value) = object.get(*field) {
                let display = value
                    .as_str()
                    .map_or_else(|| value.to_string(), str::to_owned);
                if !display.trim().is_empty() {
                    environment.insert(format!("{section}.{field}"), display);
                }
            }
        }
    }
    let mut output_hashes = BTreeMap::new();
    for (name, value) in [
        ("emission_sha256", &aligner["emission_sha256"]),
        (
            "input16k_sha256",
            &identity["audio_prep"]["input16k_sha256"],
        ),
        (
            "prepared_pcm_sha256",
            &identity["audio_prep"]["prepared_pcm_sha256"],
        ),
    ] {
        if !value.is_null() {
            let digest = value
                .as_str()
                .ok_or_else(|| Error::value("invalid output digest"))?;
            output_hashes.insert(name.into(), ContentHash::parse_hex(digest)?);
        }
    }
    ObservationProvenance::new(ObservationProvenanceInput {
        environment,
        output_hashes,
        raw_identity: Some(serde_json::to_string(identity)?),
    })
    .map_err(Error::from)
}
