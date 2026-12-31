use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};
use std::{sync::mpsc, thread};

struct MockAsrServer {
    url: String,
    addr: SocketAddr,
    hits: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl MockAsrServer {
    fn start(status: u16, body: &'static str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let url = format!("http://{addr}");
        let hits = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let thread_hits = hits.clone();
        let thread_stop = stop.clone();
        let handle = std::thread::spawn(move || loop {
            let (mut stream, _) = listener.accept().unwrap();
            if thread_stop.load(Ordering::SeqCst) {
                break;
            }
            let mut reader = BufReader::new(&mut stream);
            let mut size = None;
            for line in reader.by_ref().lines() {
                let line = line.unwrap();
                if line.is_empty() {
                    break;
                }
                if let Some(n) = line.to_ascii_lowercase().strip_prefix("content-length: ") {
                    size = Some(n.parse::<usize>().unwrap());
                }
            }
            let mut request_body = vec![0; size.unwrap()];
            reader.read_exact(&mut request_body).unwrap();
            assert!(request_body.windows(4).any(|s| s == b"RIFF"));
            thread_hits.fetch_add(1, Ordering::SeqCst);
            write!(
                stream,
                "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        });
        Self {
            url,
            addr,
            hits,
            stop,
            handle: Some(handle),
        }
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }
}

impl Drop for MockAsrServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn sample_wav(dir: &Path) -> (PathBuf, ContentHash) {
    let wav = dir.join("voice.wav");
    let mut bytes = otohane_audio::output::wav::pcm24_wave_header(4800, 48000, 2).unwrap();
    bytes.resize(bytes.len() + 4800 * 6, 0);
    fs::write(&wav, &bytes).unwrap();
    let hash = ContentHash::of(&bytes);
    (wav, hash)
}

fn write_machine_config(
    home: &Path,
    first_url: &str,
    second_url: &str,
    when_unavailable: Option<&str>,
) {
    let policy = when_unavailable
        .map(|v| format!(r#"when_unavailable = "{v}""#))
        .unwrap_or_default();
    let config = format!(
        r#"schema = "otohane.machine.v1"

[asr]
order = ["first", "second"]
{policy}

[asr.providers.first]
provider = "openai-compatible"
model = "first"
base_url = "{first_url}"

[asr.providers.second]
provider = "openai-compatible"
model = "second"
base_url = "{second_url}"
"#
    );
    fs::write(
        home.join(otohane_foundation::config::MACHINE_CONFIG_FILE),
        config,
    )
    .unwrap();
}

#[test]
fn missing_machine_config_returns_clear_error() {
    let dir = tempfile::tempdir().unwrap();
    let error = routes_from(dir.path(), None, None, None).err().unwrap();
    assert_eq!(error.kind(), io::ErrorKind::NotFound);
    let message = error.to_string();
    assert!(message.contains("config.toml"), "{message}");
    assert!(message.contains("docs/setup.md"), "{message}");
}

#[test]
fn default_when_unavailable_does_not_fall_back_on_transient_error() {
    let dir = tempfile::tempdir().unwrap();
    let (wav, hash) = sample_wav(dir.path());
    let first = MockAsrServer::start(503, r#"{"error":{"message":"temporarily unavailable"}}"#);
    let second = MockAsrServer::start(200, r#"{"text":"test"}"#);
    write_machine_config(dir.path(), &first.url, &second.url, None);

    let routes = routes_from(dir.path(), None, Some(dir.path().join("cache")), None).unwrap();
    assert_eq!(routes.clients.len(), 1);
    let runtime = final_runtime(routes);
    assert!((runtime.transcribe)(&wav, hash, 48000, 4800, None).is_err());
    assert!(first.hits() >= 1);
    assert_eq!(second.hits(), 0);
}

#[test]
fn explicit_next_does_not_fall_back_on_auth_error() {
    let dir = tempfile::tempdir().unwrap();
    let (wav, hash) = sample_wav(dir.path());
    let first = MockAsrServer::start(
        401,
        r#"{"error":{"message":"unauthorized","code":"invalid_api_key"}}"#,
    );
    let second = MockAsrServer::start(200, r#"{"text":"test"}"#);
    write_machine_config(dir.path(), &first.url, &second.url, Some("next"));

    let routes = routes_from(dir.path(), None, Some(dir.path().join("cache")), None).unwrap();
    assert_eq!(routes.clients.len(), 2);
    let runtime = final_runtime(routes);
    assert!((runtime.transcribe)(&wav, hash, 48000, 4800, None).is_err());
    assert_eq!(first.hits(), 1);
    assert_eq!(second.hits(), 0);
}

#[test]
fn explicit_next_falls_back_on_transient_error_and_reuses_only_matching_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (wav, hash) = sample_wav(dir.path());
    let first = MockAsrServer::start(503, r#"{"error":{"message":"temporarily unavailable"}}"#);
    let second = MockAsrServer::start(200, r#"{"text":"test"}"#);
    write_machine_config(dir.path(), &first.url, &second.url, Some("next"));

    let routes = routes_from(dir.path(), None, Some(dir.path().join("cache")), None).unwrap();
    assert_eq!(routes.clients.len(), 2);
    let runtime = final_runtime(routes);
    let mut envelope = (runtime.transcribe)(&wav, hash, 48000, 4800, None).unwrap();
    assert!(first.hits() >= 1);
    assert_eq!(second.hits(), 1);
    let prep = &envelope["document"]["preparation"];
    let expected = json!({
        "input16k_sha256":envelope["prepared_blob_sha256"],
        "filter":prep["filter"],
        "ffmpeg_sha256":prep["ffmpeg_sha256"],
        "prepared_pcm_sha256":prep["prepared_pcm_sha256"],
        "samples_16k":prep["samples_16k"],
        "window_policy":prep["window_policy"]
    });
    assert_eq!(
        serde_json::to_vec(&envelope["document"]["audio_prep"]).unwrap(),
        serde_json::to_vec(&expected).unwrap()
    );
    assert_eq!(envelope["document"]["cloud_asr"]["model"], "second");
    assert_eq!(
        (runtime.transcribe)(&wav, hash, 48000, 4800, Some(&envelope)).unwrap(),
        envelope
    );
    assert_eq!(
        (runtime.transcribe)(&wav, hash, 48000, 4800, None).unwrap(),
        envelope,
        "an unchanged request reuses the paid response"
    );
    assert_eq!(second.hits(), 1);
    envelope["prepared_pcm_sha256"] = json!("0".repeat(64));
    assert!((runtime.transcribe)(&wav, hash, 48000, 4800, Some(&envelope)).is_err());
}

#[test]
fn installed_method_bytes_and_emission_replay() {
    use crate::pass::test_support::{dialogue_track, snapshot};
    use otohane_perception::observation::RawEmissions;
    use otohane_plan::time::{Clock, SampleRate};
    let ctc = json!({"model_file_digest":"2".repeat(64),"device":"cpu","batch_size":1,"precision":"fp32","dtype":"float32","attention_backend":"native","execution_version":"v1","batch_policy":"one","normalization_dtype":"float32","log_softmax_dtype":"float32","emission_dtype":"float32","core_frames_16k":100,"context_frames_16k":10,"stride_frames_16k":320,"receptive_field_frames_16k":3,"chunk_ownership":"center","resampler":"native","star_emission":"mean"});
    let g2p = json!({"g2p_dictionary_digest":"3".repeat(64),"g2p":"openjtalk","g2p_version":"1","g2p_options":{}});
    let backend = json!({"provider":"openai","model":"gpt-transcribe","base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null});
    let identity = json!({"cloud_asr":backend,"audio_prep":{"filter":otohane_perception::observation_windows::FILTER_STEREO,"window_policy":{"min_s":12.0,"max_s":24.0,"rms_win_ms":20,"smooth_ms":200}},"aligner":aligner_identity(&ctc,&g2p)});
    let model = |id: &str| known_model(&id.repeat(64)).unwrap();
    let emission_method = installed_ctc_method(model("2"), &ctc).unwrap();
    let method = installed_asr_method(model("2"), model("3"), model("4"), &identity).unwrap();
    for (m, expected) in [
        (
            &emission_method,
            "bb0c0021129aeaf86b9811780b742d8ca8a1c3dbc1ad887656e1257962b72610",
        ),
        (
            &method,
            "3dace170be49a716ce90f708f6643b1221babf4de285687876d250f073c7977e",
        ),
    ] {
        assert_eq!(
            crate::util::sha256_hex(serde_json::to_vec(m).unwrap()),
            expected
        );
    }
    let clock = Clock::new(1, SampleRate::new(48000).unwrap()).unwrap();
    let edit = ContentHash::of(b"source");
    let track = dialogue_track(snapshot(clock, 960, edit, None, None), &["声"]);
    let source = track.snapshot.audio(AudioRole::Edit).unwrap();
    let inputs = ObservationInputs::new(&track, source, &method, &emission_method).unwrap();
    let raw = RawEmissions {
        schema: EMISSION_SCHEMA.into(),
        labels: vec!["blank".into(), "a".into()],
        blank_index: 0,
        rows: vec![vec![0., 0.]],
        matrix_sha256: ContentHash::of([0; 8]),
        model_sha256: ContentHash::parse_hex(&"2".repeat(64)).unwrap(),
        source_sha256: edit,
        sample_rate: 48000,
        source_frames: 960,
        stride: 320,
        model_sample_rate: 16000,
        worker_identity: ctc,
    };
    let dir = tempfile::tempdir().unwrap();
    let store = &ReplayStore::new(dir.path());
    let (first, raw) = inputs.record_ctc(store, raw).unwrap();
    let (restored, replay) = inputs.restore_ctc(store).unwrap().unwrap();
    assert_eq!(restored.provenance(), first.provenance());
    assert_eq!(restored.state(), first.state());
    assert_eq!(replay.rows, raw.rows);
}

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
