use super::{
    dialogue, isolate_source, observation_binding, restore_ctc, G2pInput, LiveEmission,
    ObservationInputs, RawG2p,
};
use crate::util::{invalid, InvalidResultExt};
use crate::{pass::dialogue::RecordedDialogue, workflow::observation_unavailable};
use otohane_io::work::PreparedTrack;
use otohane_perception::{
    asr_alignment::{aligner_identity, RawTranscript},
    cloud_asr,
    conditions::{conditions_from_worker, ctc_conditions_from_worker},
    observation::EMISSION_SCHEMA,
    observation_windows::{prepare_observation_input, PreparedObservationInput},
    replay::ReplayStore,
};
use otohane_plan::{
    observation::{MethodIdentity, MethodIdentityInput, ModelIdentity, Observation},
    snapshot::{AudioRole, ContentHash, VersionedContent},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    env, fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

pub(in crate::commands) mod native;

struct ExpectedModels {
    asr_backend: Value,
    ctc_sha256: String,
    g2p_sha256: String,
}
struct InferenceWindow {
    _permit: otohane_foundation::execution::SemaphorePermit<'static>,
    deadline: std::time::Instant,
}

impl InferenceWindow {
    fn acquire(timeout: Duration) -> io::Result<Self> {
        let permit = otohane_foundation::execution::cloud_inference_permit();
        let deadline = std::time::Instant::now()
            .checked_add(timeout)
            .ok_or_else(|| invalid("server 観測の timeout が大きすぎます"))?;
        Ok(Self {
            _permit: permit,
            deadline,
        })
    }
}
fn server_time_remaining(end: std::time::Instant) -> io::Result<Duration> {
    end.checked_duration_since(std::time::Instant::now())
        .filter(|time| !time.is_zero())
        .ok_or_else(|| {
            observation_unavailable("emission_job_timeout", "server 観測が timeout しました")
        })
}

fn known_model(sha: &str) -> io::Result<ModelIdentity> {
    ContentHash::parse_hex(sha)
        .map(|sha256| ModelIdentity::Known { sha256 })
        .or_invalid()
}

fn installed_asr_method(
    expected: &ExpectedModels,
    identity: &Value,
    client_ffmpeg_sha256: &str,
) -> io::Result<MethodIdentity> {
    let mut models = BTreeMap::new();
    for (name, sha) in [
        ("ctc", expected.ctc_sha256.as_str()),
        ("g2p", expected.g2p_sha256.as_str()),
        ("ffmpeg", client_ffmpeg_sha256),
    ] {
        models.insert(name.into(), known_model(sha)?);
    }
    installed_method(
        cloud_asr::ALIGNED_SCHEMA,
        (
            cloud_asr::CONDITION_PARAMETER,
            conditions_from_worker(identity).or_invalid()?,
        ),
        models,
    )
}

fn installed_ctc_method(expected: &ExpectedModels, identity: &Value) -> io::Result<MethodIdentity> {
    installed_method(
        EMISSION_SCHEMA,
        (
            otohane_perception::conditions::CTC_CONDITION_PARAMETER,
            ctc_conditions_from_worker(identity, 16_000).or_invalid()?,
        ),
        BTreeMap::from([("ctc".into(), known_model(&expected.ctc_sha256)?)]),
    )
}

fn installed_method(
    schema: &str,
    (parameter, conditions): (&str, Value),
    models: BTreeMap<String, ModelIdentity>,
) -> io::Result<MethodIdentity> {
    let runtime = cloud_asr::EXECUTION_CONTRACT;
    let parameters = conditions.to_string();
    MethodIdentity::new(MethodIdentityInput {
        implementation: VersionedContent::contract(schema, "v1").or_invalid()?,
        parameters_hash: ContentHash::of(parameters.as_bytes()),
        parameters: BTreeMap::from([
            (parameter.into(), parameters),
            ("preprocessing".into(), "mono-16k-v1".into()),
        ]),
        models,
        runtime: VersionedContent::contract(runtime, "v1").or_invalid()?,
        provider: "native".into(),
    })
    .or_invalid()
}

fn preparation_failed(ffmpeg: &Path, error: otohane_perception::Error) -> io::Error {
    let runs = std::process::Command::new(ffmpeg)
        .arg("-version")
        .output()
        .is_ok_and(|output| output.status.success());
    if runs {
        return observation_unavailable("server_observation_preparation_failed", error);
    }
    observation_unavailable(
        "ffmpeg_unusable",
        format!(
            "{} を実行できません。FFmpeg を入れ直すか OTOHANE_FFMPEG で実行できる FFmpeg を指定してください: {error}",
            ffmpeg.display()
        ),
    )
}

fn server_error(error: otohane_perception::Error) -> io::Error {
    observation_unavailable(error.kind.code(), &error)
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};
    #[test]
    fn server_job_budget_starts_after_the_inference_permit() {
        let timeout = Duration::from_millis(150);
        let held = [(); 2].map(|()| otohane_foundation::execution::cloud_inference_permit());
        let (queued_tx, queued_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        let worker = thread::spawn(move || {
            queued_tx.send(()).unwrap();
            let inference = InferenceWindow::acquire(timeout).unwrap();
            let end = inference.deadline;
            result_tx
                .send(
                    server_time_remaining(end)
                        .map_err(|error| crate::workflow::observation_unavailable_reason(&error)),
                )
                .unwrap();
            thread::sleep(timeout + Duration::from_millis(50));
            server_time_remaining(end)
                .map_err(|error| crate::workflow::observation_unavailable_reason(&error))
        });
        queued_rx.recv().unwrap();
        thread::sleep(timeout * 2);
        assert!(result_rx.try_recv().is_err(), "the permit is still held");
        drop(held);
        let after_queue = result_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let remaining = after_queue.expect("queue wait must not consume the job budget");
        assert!(remaining > timeout / 2, "{remaining:?}");
        assert_eq!(
            worker.join().unwrap().unwrap_err(),
            Some("emission_job_timeout")
        );
    }
}
