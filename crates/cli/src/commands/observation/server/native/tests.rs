use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    },
};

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
    let policy = when_unavailable.unwrap_or("fail");
    let config = format!(
        r#"schema = "otohane.machine.v1"

[asr]
order = ["first", "second"]
when_unavailable = "{policy}"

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
    assert_eq!(routes.entries.len(), 1);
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
    assert_eq!(routes.entries.len(), 2);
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
    assert_eq!(routes.entries.len(), 2);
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
