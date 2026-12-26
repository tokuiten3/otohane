use super::*;
use otohane_foundation::{
    config::{FallbackPolicy, MachineConfig},
    product_code,
    tempspace::{expand_current_user, resolve_temp_root},
};
use otohane_perception::ctc::Model;
use otohane_perception::{
    cloud_asr::Client,
    g2p,
    observation::{live_ctc_emissions, publish_ctc_replay},
    setup,
};
use otohane_render::cutcheck::script::CloudScriptMatch;
use std::{io::Seek, time::Instant};
struct Route {
    client: Client,
    runtime: Option<PathBuf>,
}
struct Routes {
    entries: Vec<Route>,
    ffmpeg: Option<PathBuf>,
    cache: PathBuf,
}

fn expand(value: &Value) -> io::Result<PathBuf> {
    expand_current_user(Path::new(
        value
            .as_str()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| invalid("invalid ASR path"))?,
    ))
}

fn path_var(name: &str) -> Option<PathBuf> {
    env::var_os(name)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

fn readings(input: &G2pInput<'_>, identity: &Value) -> io::Result<RawG2p> {
    input.readings(identity, |text| g2p::morphemes(text).or_invalid())
}

fn routes(prompt: Option<&str>) -> io::Result<Routes> {
    let home = expand_current_user(&crate::commands::lifecycle::default_machine_home()?)?;
    let configured = path_var("OTOHANE_PERCEPTION_CONFIG");
    let pinned = env::var("OTOHANE_PERCEPTION_SERVER")
        .ok()
        .filter(|name| !name.is_empty());
    let cache = path_var("OTOHANE_PERCEPTION_CACHE_DIR");
    routes_from(&home, configured.as_deref(), pinned, cache, prompt)
}

fn routes_from_machine_config(
    home: &Path,
    machine: &MachineConfig,
    pinned: Option<String>,
    cache: Option<PathBuf>,
    prompt: Option<&str>,
) -> io::Result<Routes> {
    let fallback = matches!(machine.asr.when_unavailable, FallbackPolicy::Next);
    let order = match pinned {
        Some(name) => vec![name],
        None => machine.asr.order.clone(),
    };
    let mut entries = Vec::new();
    for name in order {
        let entry = machine
            .asr
            .providers
            .get(&name)
            .ok_or_else(|| invalid(format!("unknown ASR provider {name:?}")))?;
        let mut launch = serde_json::Map::from_iter([
            ("kind".into(), json!("cloud-asr")),
            ("asr_provider".into(), json!(entry.provider.as_str())),
            ("asr_model".into(), json!(entry.model)),
        ]);
        if let Some(key_path) = entry.resolve_api_key_file(home) {
            launch.insert(
                "api_key_file".into(),
                json!(key_path.to_string_lossy().into_owned()),
            );
        }
        if let Some(base_url) = &entry.base_url {
            launch.insert("base_url".into(), json!(base_url));
        }
        if let Some(thinking_level) = &entry.thinking_level {
            launch.insert("thinking_level".into(), json!(thinking_level));
        }
        let client = Client::new(&Value::Object(launch), prompt).or_invalid()?;
        let runtime = path_var("OTOHANE_ALIGNMENT_RUNTIME");
        entries.push(Route { client, runtime });
        if !fallback {
            break;
        }
    }
    if entries.is_empty() {
        return Err(invalid("no native ASR providers"));
    }
    let cache = cache.unwrap_or_else(|| home.join("perception-state").join("replay"));
    let ffmpeg = machine.resolve_ffmpeg(home);
    Ok(Routes {
        entries,
        cache,
        ffmpeg,
    })
}

fn routes_from(
    home: &Path,
    configured: Option<&Path>,
    pinned: Option<String>,
    cache: Option<PathBuf>,
    prompt: Option<&str>,
) -> io::Result<Routes> {
    if configured.is_none() {
        if let Some(machine) = MachineConfig::load_from_home(home).or_invalid()? {
            return routes_from_machine_config(home, &machine, pinned, cache, prompt);
        }
    }
    let path = configured
        .map(expand_current_user)
        .transpose()?
        .unwrap_or_else(|| home.join("perception.json"));
    let config: Value = match fs::read(&path) {
        Ok(bytes) => {
            let text = std::str::from_utf8(&bytes).or_invalid()?;
            serde_json::from_str(text.strip_prefix('\u{feff}').unwrap_or(text)).or_invalid()?
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "文字起こし設定 {} が見つかりません。docs/setup.md に従って設定するか、オフラインの pack asr + --asr-transcript を使用してください",
                    path.display()
                ),
            ));
        }
        Err(e) => return Err(e),
    };
    if config["schema_version"] != "otohane.perception-servers.v1" {
        return Err(invalid("invalid perception config"));
    }
    let fallback = match config.get("when_unavailable").map(Value::as_str) {
        None | Some(Some("fail")) => false,
        Some(Some("next")) => true,
        _ => return Err(invalid("invalid ASR fallback policy")),
    };
    let mut entries = Vec::new();
    let order = match pinned {
        Some(name) => vec![Value::String(name)],
        None => config["order"]
            .as_array()
            .ok_or_else(|| invalid("missing ASR order"))?
            .clone(),
    };
    for name in order {
        let entry = &config["servers"][name.as_str().ok_or_else(|| invalid("invalid ASR name"))?];
        let launch = &entry["launch"];
        if launch["kind"] != "cloud-asr" || entry.get("auth").is_some() {
            return Err(invalid(
                "native ASR requires local cloud-asr launch entries",
            ));
        }
        let client = Client::new(launch, prompt).or_invalid()?;
        let runtime = launch
            .get("runtime")
            .map(expand)
            .transpose()?
            .or_else(|| path_var("OTOHANE_ALIGNMENT_RUNTIME"));
        if launch.get("align_device").is_some_and(|v| v != "cpu") {
            return Err(invalid("only CPU ONNX alignment is supported"));
        }
        entries.push(Route { client, runtime });
        if !fallback {
            break;
        }
    }
    if entries.is_empty() {
        return Err(invalid("no native ASR providers"));
    }
    let cache = cache.unwrap_or_else(|| home.join("perception-state").join("replay"));
    let ffmpeg = config.get("local_ffmpeg").map(expand).transpose()?;
    Ok(Routes {
        entries,
        cache,
        ffmpeg,
    })
}

fn send(
    client: &Client,
    responses: &ReplayStore,
    prepared: &PreparedObservationInput,
    end: Instant,
) -> io::Result<Value> {
    let request = serde_json::to_vec(
        &json!({"prepared_blob_sha256":prepared.input.prepared_blob_sha256,"preparation":prepared.input.preparation}),
    )?;
    let mut windows = tempfile::tempfile_in(
        prepared
            .wav_path
            .parent()
            .ok_or_else(|| invalid("missing ASR workspace"))?,
    )?;
    cloud_asr::windows::write_windows(&prepared.wav_path, &request[..], &mut windows)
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

impl Routes {
    fn responses(&self) -> ReplayStore {
        ReplayStore::new(self.cache.join("cloud-asr-responses"))
    }

    fn derived(&self) -> ReplayStore {
        ReplayStore::new(self.cache.join("derived").join(product_code::current()))
    }

    fn attempt<T>(&self, mut run: impl FnMut(&Route) -> io::Result<T>) -> io::Result<T> {
        let mut last = invalid("no ASR route");
        for route in &self.entries {
            match run(route) {
                Err(e)
                    if crate::workflow::observation_unavailable_reason(&e).as_deref()
                        == Some(cloud_asr::UNAVAILABLE) =>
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
        .entries
        .iter()
        .map(|route| route.client.descriptor().clone())
        .collect();
    let provider = if providers.len() == 1 {
        providers[0].clone()
    } else {
        Value::Array(providers)
    };
    CloudScriptMatch {
        provider,
        transcribe: Box::new(move |path, hash, rate, frames, saved| {
            let scratch = resolve_temp_root(None)?;
            fs::create_dir_all(&scratch)?;
            let dir = tempfile::tempdir_in(scratch)?;
            let source = isolate_source(dir.path(), path, hash)?;
            let responses = routes.responses();
            let _permit = otohane_foundation::execution::cloud_inference_permit();
            routes.attempt(|route| {
                let ffmpeg = match &routes.ffmpeg {
                    Some(path) => path.clone(),
                    None => setup::local_ffmpeg().or_invalid()?,
                };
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
                    Some(value) if value["document"]["cloud_asr"] != *route.client.descriptor() => {
                        return Err(observation_unavailable(
                            cloud_asr::UNAVAILABLE,
                            "different saved provider",
                        ))
                    }
                    Some(value) => value.clone(),
                    None => send(
                        &route.client,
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
                    || document["cloud_asr"] != *route.client.descriptor()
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
    Cloud(&'a Route),
    External(&'a crate::pass::pack::asr::Response),
}

pub(in crate::commands::observation) fn acquire(
    track: &PreparedTrack,
    edit: &Path,
    external: Option<&crate::pass::pack::asr::Response>,
) -> io::Result<(Observation, RecordedDialogue)> {
    let scratch = resolve_temp_root(None)?;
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
        let ffmpeg = MachineConfig::load_from_home(&home)
            .or_invalid()?
            .and_then(|machine| machine.resolve_ffmpeg(&home));
        let local = Routes {
            entries: vec![],
            ffmpeg,
            cache: path_var("OTOHANE_PERCEPTION_CACHE_DIR")
                .unwrap_or_else(|| home.join("perception-state").join("replay")),
        };
        return acquire_route(
            track,
            source,
            &isolated,
            path,
            &local,
            Backend::External(response),
        );
    }
    let routes = routes(track.project.settings.gemini_prompt.as_deref())?;
    routes.attempt(|route| {
        acquire_route(
            track,
            source,
            &isolated,
            path,
            &routes,
            Backend::Cloud(route),
        )
    })
}

fn acquire_route(
    track: &PreparedTrack,
    source: &otohane_plan::snapshot::AudioIdentity,
    isolated: &Path,
    path: &Path,
    routes: &Routes,
    backend: Backend<'_>,
) -> io::Result<(Observation, RecordedDialogue)> {
    let snapshot = &track.snapshot;
    let store = &routes.derived();
    let frames = u64::try_from(source.media().frames()).or_invalid()?;
    let rate = u64::from(source.clock().rate().hz());
    let window = InferenceWindow::acquire(Duration::from_secs(900 + frames / rate))?;
    let fallback;
    let ffmpeg = match &routes.ffmpeg {
        Some(f) => f,
        None => {
            fallback = setup::local_ffmpeg().or_invalid()?;
            &fallback
        }
    };
    let prepared = prepare_observation_input(
        isolated,
        &source.sha256().to_hex(),
        rate,
        frames,
        ffmpeg,
        path,
    )
    .map_err(|e| preparation_failed(ffmpeg, e))?;
    let prep = &prepared.input.preparation;
    let (asr_backend, raw, runtime) = match backend {
        Backend::Cloud(route) => (
            route.client.descriptor().clone(),
            None,
            route.runtime.clone(),
        ),
        Backend::External(response) => {
            let (descriptor, raw) = response.load(&prepared.input)?;
            (descriptor, Some(raw), path_var("OTOHANE_ALIGNMENT_RUNTIME"))
        }
    };
    let root = setup::model_root(runtime.as_deref()).or_invalid()?;
    let model = Model::load(root)?;
    let ctc = &model.identity;
    let g2p = g2p::identity();
    let models = ExpectedModels {
        asr_backend,
        ctc_sha256: ctc["model_file_digest"].as_str().unwrap_or_default().into(),
        g2p_sha256: g2p["g2p_dictionary_digest"]
            .as_str()
            .unwrap_or_default()
            .into(),
    };
    let identity = json!({"cloud_asr":models.asr_backend,"audio_prep":{"filter":prep.filter,"window_policy":prep.window_policy},"aligner":aligner_identity(ctc,&g2p)});
    let emission_method = installed_ctc_method(&models, ctc)?;
    let method = installed_asr_method(&models, &identity, &prep.ffmpeg_sha256)?;
    let inputs = ObservationInputs::new(track, source, &method, &emission_method)?;
    if let Some((voice, emissions)) = inputs.replay_audio(store)? {
        let readings = match inputs.replay_g2p(store, &voice)? {
            Some(readings) => readings,
            None => {
                let input = G2pInput::from_observation(track, &voice)?;
                let raw = readings(&input, &g2p)?;
                let data = input.bind(&voice, raw, inputs.dictionary)?;
                inputs.g2p_binding(&voice)?.publish(store, &data)?;
                data
            }
        };
        return dialogue(voice, emissions, readings, inputs.dictionary);
    }
    let cached = restore_ctc(
        store,
        snapshot,
        &observation_binding(snapshot, source, "ctc-emissions"),
        &emission_method,
    )?;
    let emission = match cached {
        None => {
            let raw = model.infer(isolated, path, source.sha256(), window.deadline)?;
            let observed =
                live_ctc_emissions(snapshot, inputs.ctc.clone(), emission_method.clone(), &raw)
                    .map_err(|e| unavailable("server_emission_identity_mismatch", e))?;
            publish_ctc_replay(store, snapshot, &inputs.ctc, &observed, &raw)
                .map_err(|e| observation_unavailable("emission_replay_invalid", e))?;
            LiveEmission::Computed(raw)
        }
        Some(cached) => cached,
    };
    let raw = match backend {
        Backend::External(_) => raw.expect("validated transcript"),
        Backend::Cloud(route) => {
            let envelope = send(
                &route.client,
                &routes.responses(),
                &prepared,
                window.deadline,
            )?;
            RawTranscript::from_document(envelope["document"].clone()).or_invalid()?
        }
    };
    let (voice, emissions, readings) =
        inputs.finish(store, &raw, emission, |input| readings(input, &g2p))?;
    dialogue(voice, emissions, readings, inputs.dictionary)
}

#[cfg(test)]
mod machine_config_tests {
    use super::*;
    use otohane_foundation::config::MACHINE_CONFIG_FILE;

    #[test]
    fn config_toml_takes_precedence_over_perception_json() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();

        fs::write(
            home.join("perception.json"),
            json!({
                "schema_version": "otohane.perception-servers.v1",
                "order": ["legacy"],
                "servers": {
                    "legacy": {
                        "launch": {
                            "kind": "cloud-asr",
                            "asr_provider": "openai-compatible",
                            "asr_model": "legacy-model",
                            "base_url": "http://127.0.0.1:9001/v1"
                        }
                    }
                }
            })
            .to_string(),
        )
        .expect("write perception.json");

        let fallback =
            routes_from(home, None, None, Some(home.join("cache")), None).expect("fallback routes");
        assert_eq!(fallback.entries.len(), 1);
        assert_eq!(
            fallback.entries[0].client.descriptor()["model"],
            "legacy-model"
        );

        let config_toml = r#"
schema = "otohane.machine.v1"

[paths]
ffmpeg = "/opt/homebrew/bin/ffmpeg"

[asr]
order = ["primary", "backup"]
when_unavailable = "next"

[asr.providers.primary]
provider = "openai-compatible"
model = "toml-primary"
base_url = "http://127.0.0.1:9002/v1"

[asr.providers.backup]
provider = "openai-compatible"
model = "toml-backup"
base_url = "http://127.0.0.1:9003/v1"
"#;
        fs::write(home.join(MACHINE_CONFIG_FILE), config_toml).expect("write config.toml");

        let routes = routes_from(
            home,
            None,
            None,
            Some(home.join("cache")),
            Some("作品固有プロンプト"),
        )
        .expect("config.toml routes");
        assert_eq!(routes.entries.len(), 2);
        assert_eq!(
            routes.entries[0].client.descriptor()["model"],
            "toml-primary"
        );
        assert_eq!(
            routes.entries[1].client.descriptor()["model"],
            "toml-backup"
        );
        assert_eq!(
            routes.entries[0].client.prompt(),
            Some("作品固有プロンプト")
        );
        assert_eq!(
            routes.ffmpeg,
            Some(PathBuf::from("/opt/homebrew/bin/ffmpeg"))
        );
    }

    #[test]
    fn invalid_config_toml_errors_instead_of_falling_back() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        fs::write(
            home.join("perception.json"),
            json!({
                "schema_version": "otohane.perception-servers.v1",
                "order": ["legacy"],
                "servers": {
                    "legacy": {
                        "launch": {
                            "kind": "cloud-asr",
                            "asr_provider": "openai-compatible",
                            "asr_model": "legacy-model",
                            "base_url": "http://127.0.0.1:9001/v1"
                        }
                    }
                }
            })
            .to_string(),
        )
        .expect("write perception.json");
        fs::write(home.join(MACHINE_CONFIG_FILE), "schema = 'bad'").expect("write bad config");
        assert!(routes_from(home, None, None, None, None).is_err());
    }
}
