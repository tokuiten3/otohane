use super::{dialogue, isolate_source, G2pInput, ObservationInputs};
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

use otohane_foundation::{
    config::{FallbackPolicy, MachineConfig},
    product_code,
    tempspace::{expand_current_user, resolve_temp_root},
};
use otohane_perception::ctc::Model;
use otohane_perception::{cloud_asr::Client, g2p, setup, ErrorKind};
use otohane_render::cutcheck::script::CloudScriptMatch;
use std::{io::Seek, time::Instant};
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
    ctc: ModelIdentity,
    g2p: ModelIdentity,
    ffmpeg: ModelIdentity,
    identity: &Value,
) -> io::Result<MethodIdentity> {
    let models = BTreeMap::from([
        ("ctc".into(), ctc),
        ("g2p".into(), g2p),
        ("ffmpeg".into(), ffmpeg),
    ]);
    installed_method(
        cloud_asr::ALIGNED_SCHEMA,
        (
            cloud_asr::CONDITION_PARAMETER,
            conditions_from_worker(identity).or_invalid()?,
        ),
        models,
    )
}

fn installed_ctc_method(ctc: ModelIdentity, identity: &Value) -> io::Result<MethodIdentity> {
    installed_method(
        EMISSION_SCHEMA,
        (
            otohane_perception::conditions::CTC_CONDITION_PARAMETER,
            ctc_conditions_from_worker(identity, 16_000).or_invalid()?,
        ),
        BTreeMap::from([("ctc".into(), ctc)]),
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

struct Routes {
    clients: Vec<Client>,
    runtime: Runtime,
}
struct Runtime {
    ffmpeg: Option<PathBuf>,
    cache: PathBuf,
}

fn path_var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn routes(prompt: Option<&str>) -> io::Result<Routes> {
    let home = expand_current_user(&crate::commands::lifecycle::default_machine_home()?)?;
    let pinned = env::var("OTOHANE_PERCEPTION_SERVER")
        .ok()
        .filter(|name| !name.is_empty());
    let cache = path_var("OTOHANE_PERCEPTION_CACHE_DIR");
    routes_from(&home, pinned, cache, prompt)
}

fn routes_from(
    home: &Path,
    pinned: Option<String>,
    cache: Option<PathBuf>,
    prompt: Option<&str>,
) -> io::Result<Routes> {
    let Some(machine) = MachineConfig::load_from_home(home).or_invalid()? else {
        let path = home.join(otohane_foundation::config::MACHINE_CONFIG_FILE);
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!(
                "文字起こし設定 {} が見つかりません。docs/setup.md に従って設定するか、オフラインの pack asr + --asr-transcript を使用してください",
                path.display()
            ),
        ));
    };
    let fallback = matches!(machine.asr.when_unavailable, FallbackPolicy::Next);
    let order = match pinned {
        Some(name) => vec![name],
        None => machine.asr.order.clone(),
    };
    let mut clients = Vec::new();
    for name in order {
        let entry = machine
            .asr
            .providers
            .get(&name)
            .ok_or_else(|| invalid(format!("unknown ASR provider {name:?}")))?;
        let key = entry.api_key_file_path(home).or_invalid()?;
        clients.push(Client::new(entry, key, prompt).or_invalid()?);
        if !fallback {
            break;
        }
    }
    if clients.is_empty() {
        return Err(invalid("no native ASR providers"));
    }
    let runtime = Runtime::new(home, machine.ffmpeg_path(home).or_invalid()?, cache);
    Ok(Routes { clients, runtime })
}

impl Runtime {
    fn new(home: &Path, ffmpeg: Option<PathBuf>, cache: Option<PathBuf>) -> Self {
        Self {
            ffmpeg,
            cache: cache.unwrap_or_else(|| home.join("perception-state").join("replay")),
        }
    }

    fn ffmpeg(&self) -> io::Result<PathBuf> {
        if path_var("OTOHANE_FFMPEG").is_none() {
            if let Some(path) = &self.ffmpeg {
                return Ok(path.clone());
            }
        }
        setup::local_ffmpeg().or_invalid()
    }
}

fn send(
    client: &Client,
    responses: &ReplayStore,
    prepared: &PreparedObservationInput,
    end: Instant,
) -> io::Result<Value> {
    let mut windows = tempfile::tempfile_in(
        prepared
            .wav_path
            .parent()
            .ok_or_else(|| invalid("missing ASR workspace"))?,
    )?;
    cloud_asr::windows::write_windows(&prepared.wav_path, &prepared.input, &mut windows)
        .or_invalid()?;
    windows.rewind()?;
    client
        .transcribe(
            responses,
            &prepared.input,
            windows,
            server_time_remaining(end)?,
        )
        .map_err(server_error)
}

impl Runtime {
    fn responses(&self) -> ReplayStore {
        ReplayStore::new(self.cache.join("cloud-asr-responses"))
    }

    fn derived(&self) -> ReplayStore {
        ReplayStore::new(self.cache.join("derived").join(product_code::current()))
    }
}
impl Routes {
    fn attempt<T>(&self, mut run: impl FnMut(&Client) -> io::Result<T>) -> io::Result<T> {
        let mut last = invalid("no ASR route");
        for client in &self.clients {
            match run(client) {
                Err(e)
                    if crate::workflow::observation_unavailable_reason(&e)
                        == Some(ErrorKind::CloudAsrUnavailable.code()) =>
                {
                    last = e
                }
                other => return other,
            }
        }
        Err(last)
    }
}

pub(in crate::commands) fn final_asr(prompt: Option<&str>) -> io::Result<CloudScriptMatch> {
    Ok(final_runtime(routes(prompt)?))
}

fn final_runtime(routes: Routes) -> CloudScriptMatch {
    let providers: Vec<_> = routes
        .clients
        .iter()
        .map(|client| client.descriptor().clone())
        .collect();
    let provider = if providers.len() == 1 {
        providers[0].clone()
    } else {
        Value::Array(providers)
    };
    CloudScriptMatch {
        provider,
        transcribe: Box::new(move |path, hash, rate, frames, saved| {
            let scratch = resolve_temp_root()?;
            fs::create_dir_all(&scratch)?;
            let dir = tempfile::tempdir_in(scratch)?;
            let source = isolate_source(dir.path(), path, hash)?;
            let responses = routes.runtime.responses();
            let _permit = otohane_foundation::execution::cloud_inference_permit();
            routes.attempt(|client| {
                let ffmpeg = routes.runtime.ffmpeg()?;
                let prepared = prepare_observation_input(
                    &source,
                    &hash.to_hex(),
                    u64::from(rate),
                    frames as u64,
                    &ffmpeg,
                    dir.path(),
                )
                .map_err(|e| preparation_failed(&ffmpeg, e))?;
                let envelope = match saved {
                    Some(value) if value["document"]["cloud_asr"] != *client.descriptor() => {
                        return Err(observation_unavailable(
                            ErrorKind::CloudAsrUnavailable.code(),
                            "different saved provider",
                        ))
                    }
                    Some(value) => value.clone(),
                    None => send(
                        client,
                        &responses,
                        &prepared,
                        Instant::now() + Duration::from_secs(900),
                    )?,
                };
                let document = &envelope["document"];
                RawTranscript::from_document(document.clone()).or_invalid()?;
                prepared.check_document(document).or_invalid()?;
                if envelope["blob_sha256"] != hash.to_hex()
                    || envelope["prepared_blob_sha256"] != prepared.input.prepared_blob_sha256
                    || envelope["prepared_pcm_sha256"]
                        != prepared.input.preparation.prepared_pcm_sha256
                    || document["cloud_asr"] != *client.descriptor()
                {
                    return Err(invalid("final ASR identity mismatch"));
                }
                Ok(envelope)
            })
        }),
    }
}

#[cfg(test)]
mod tests;

enum Backend<'a> {
    Cloud(&'a Client),
    External(&'a crate::pass::pack::asr::Response),
}

pub(in crate::commands::observation) fn acquire(
    track: &PreparedTrack,
    edit: &Path,
    external: Option<&crate::pass::pack::asr::Response>,
) -> io::Result<(Observation, RecordedDialogue)> {
    let scratch = resolve_temp_root()?;
    fs::create_dir_all(&scratch)?;
    let directory = tempfile::tempdir_in(scratch)?;
    let path = directory.path();
    let snapshot = &track.snapshot;
    let source = snapshot
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("missing edit audio"))?;
    let isolated = isolate_source(path, edit, source.sha256())?;
    if let Some(response) = external {
        let home = expand_current_user(&crate::commands::lifecycle::default_machine_home()?)?;
        let ffmpeg = otohane_foundation::config::configured_ffmpeg(&home).or_invalid()?;
        let local = Runtime::new(&home, ffmpeg, path_var("OTOHANE_PERCEPTION_CACHE_DIR"));
        return acquire_route(
            track,
            source,
            &isolated,
            path,
            &local,
            Backend::External(response),
        );
    }
    let routes = routes(track.project.analysis.asr_prompt.as_deref())?;
    routes.attempt(|client| {
        acquire_route(
            track,
            source,
            &isolated,
            path,
            &routes.runtime,
            Backend::Cloud(client),
        )
    })
}

fn acquire_route(
    track: &PreparedTrack,
    source: &otohane_plan::snapshot::AudioIdentity,
    isolated: &Path,
    path: &Path,
    runtime: &Runtime,
    backend: Backend<'_>,
) -> io::Result<(Observation, RecordedDialogue)> {
    let store = &runtime.derived();
    let frames = u64::try_from(source.media().frames()).or_invalid()?;
    let rate = u64::from(source.clock().rate().hz());
    let window = InferenceWindow::acquire(Duration::from_secs(900 + frames / rate))?;
    let ffmpeg = runtime.ffmpeg()?;
    let prepared = prepare_observation_input(
        isolated,
        &source.sha256().to_hex(),
        rate,
        frames,
        &ffmpeg,
        path,
    )
    .map_err(|e| preparation_failed(&ffmpeg, e))?;
    let prep = &prepared.input.preparation;
    enum Transcript<'a> {
        Loaded(Box<RawTranscript>),
        Request(&'a Client),
    }
    let (asr_backend, transcript) = match backend {
        Backend::Cloud(client) => (client.descriptor().clone(), Transcript::Request(client)),
        Backend::External(response) => {
            let (descriptor, raw) = response.load(&prepared.input)?;
            (descriptor, Transcript::Loaded(Box::new(raw)))
        }
    };
    let root = setup::model_root().or_invalid()?;
    let model = Model::load(root)?;
    let ctc = &model.identity;
    let g2p = g2p::identity();
    let identity = json!({"cloud_asr":asr_backend,"audio_prep":{"filter":prep.filter,"window_policy":prep.window_policy},"aligner":aligner_identity(ctc,&g2p)});
    let model_id = known_model(ctc["model_file_digest"].as_str().unwrap_or_default())?;
    let emission_method = installed_ctc_method(model_id.clone(), ctc)?;
    let method = installed_asr_method(
        model_id,
        known_model(g2p["g2p_dictionary_digest"].as_str().unwrap_or_default())?,
        known_model(&prep.ffmpeg_sha256)?,
        &identity,
    )?;
    let inputs = ObservationInputs::new(track, source, &method, &emission_method)?;
    if let Some((voice, emissions)) = inputs.replay_audio(store)? {
        let readings = match inputs.replay_g2p(store, &voice)? {
            Some(readings) => readings,
            None => {
                let input = G2pInput::from_observation(track, &voice)?;
                let data = input.bind(&voice, &input.readings()?, inputs.dictionary)?;
                inputs.g2p_binding(&voice)?.publish(store, &data)?;
                data
            }
        };
        return dialogue(voice, emissions, readings, inputs.dictionary);
    }
    let emission = match inputs.restore_ctc(store)? {
        Some(cached) => cached,
        None => inputs.record_ctc(
            store,
            model.infer(isolated, path, source.sha256(), window.deadline)?,
        )?,
    };
    let raw = match transcript {
        Transcript::Loaded(raw) => *raw,
        Transcript::Request(client) => {
            let envelope = send(client, &runtime.responses(), &prepared, window.deadline)?;
            RawTranscript::from_document(envelope["document"].clone()).or_invalid()?
        }
    };
    let (voice, emissions, readings) = inputs.finish(store, &raw, emission, &g2p)?;
    dialogue(voice, emissions, readings, inputs.dictionary)
}

#[cfg(test)]
mod machine_config_tests {
    use super::*;
    use otohane_foundation::config::MACHINE_CONFIG_FILE;

    #[test]
    fn config_toml_loads_routes_and_missing_config_fails() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();

        let err = routes_from(home, None, Some(home.join("cache")), None)
            .err()
            .expect("missing config.toml must fail");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);

        let ffmpeg = home.join("bin/ffmpeg");
        let config_toml = format!(
            r#"
schema = "otohane.machine.v1"

[paths]
ffmpeg = '{}'

[asr]
order = ["primary", "backup"]
when_unavailable = "next"

[asr.providers.primary]
provider = "openai-compatible"
model = "toml-primary"
base_url = "http://127.0.0.1:9002/v1"

[asr.providers.backup]
provider = "gemini"
model = "toml-backup"
api_key_file = "secrets/gemini.key"
"#,
            ffmpeg.display()
        );
        fs::write(home.join(MACHINE_CONFIG_FILE), config_toml).expect("write config.toml");

        let routes = routes_from(
            home,
            None,
            Some(home.join("cache")),
            Some("作品固有プロンプト"),
        )
        .expect("config.toml routes");
        assert_eq!(routes.clients.len(), 2);
        assert_eq!(routes.clients[0].descriptor()["model"], "toml-primary");
        assert_eq!(routes.clients[1].descriptor()["model"], "toml-backup");
        assert_eq!(
            routes.clients[1].descriptor()["prompt_sha256"],
            ContentHash::of("作品固有プロンプト".as_bytes()).to_hex()
        );
        assert_eq!(routes.runtime.ffmpeg, Some(ffmpeg));
    }

    #[test]
    fn invalid_config_toml_errors() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        fs::write(home.join(MACHINE_CONFIG_FILE), "schema = 'bad'").expect("write bad config");
        assert!(routes_from(home, None, None, None).is_err());
    }
}
