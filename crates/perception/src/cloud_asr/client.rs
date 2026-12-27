use crate::{observation_windows::ObservationInput, replay::ReplayStore, Error, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{
    header::HeaderValue,
    multipart::{Form, Part},
    redirect::Policy,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, SystemTime},
};
use tokio::{
    sync::Semaphore,
    task::JoinSet,
    time::{sleep, timeout_at, Instant},
};

pub const UNAVAILABLE: &str = "cloud_asr_unavailable";
pub const AUTH_ERROR: &str = "cloud_asr_auth_error";
pub const CONFIG_ERROR: &str = "cloud_asr_config_error";
pub const REJECTED: &str = "cloud_asr_rejected";
pub const REQUEST_ERROR: &str = "cloud_asr_request_error";
const RESPONSE_SCHEMA: &str = "otohane.cloud-asr-response.v1";
const LIMIT: usize = 1024 * 1024;
const PROMPT:&str="この日本語音声を聞こえた通りに文字起こししてください。言い直し、合図、囁き、吐息や非語彙発声の間の言葉も含め、文の区切りに句読点（。？！…）を付けて、文字起こしテキストのみを出力してください。話者ラベル・タイムスタンプ・解説は一切不要です。発話が無い場合は空文字のみを返してください。";

fn unavailable() -> Error {
    Error::new(UNAVAILABLE, "cloud ASR unavailable")
}
fn auth_error(message: impl Into<String>) -> Error {
    Error::new(AUTH_ERROR, message)
}
fn config_error(message: impl Into<String>) -> Error {
    Error::new(CONFIG_ERROR, message)
}
fn rejected(message: impl Into<String>) -> Error {
    Error::new(REJECTED, message)
}
fn request_error(message: impl Into<String>) -> Error {
    Error::new(REQUEST_ERROR, message)
}
fn invalid() -> Error {
    Error::value("invalid cloud ASR configuration")
}

#[derive(Clone)]
pub struct Client {
    descriptor: Value,
    endpoint: String,
    prompt: Option<String>,
    key: Option<PathBuf>,
    concurrency: usize,
    requests: Arc<Semaphore>,
}

type RequestLimits = BTreeMap<(String, String, usize), Arc<Semaphore>>;

fn request_limit(endpoint: &str, model: &str, concurrency: usize) -> Arc<Semaphore> {
    static LIMITS: LazyLock<Mutex<RequestLimits>> = LazyLock::new(Mutex::default);
    LIMITS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .entry((endpoint.into(), model.into(), concurrency))
        .or_insert_with(|| Arc::new(Semaphore::new(concurrency)))
        .clone()
}

fn is_tls_failure(error: &reqwest::Error) -> bool {
    let mut cause: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = cause {
        if err.is::<rustls::Error>() {
            return true;
        }
        cause = match err.downcast_ref::<io::Error>().and_then(io::Error::get_ref) {
            Some(inner) => Some(inner),
            None => err.source(),
        };
    }
    false
}

fn read_key(path: &Path) -> Result<String> {
    if !path.is_absolute() {
        return Err(config_error("cloud ASR API key path must be absolute"));
    }
    let meta = fs::symlink_metadata(path)
        .map_err(|_| config_error("cloud ASR API key file is missing or unreadable"))?;
    if !meta.is_file() || otohane_foundation::platform::link(&meta) {
        return Err(config_error(
            "cloud ASR API key path must be a regular non-symlink file",
        ));
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    let file = {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
            .map_err(|_| config_error("cloud ASR API key file could not be opened"))?
    };
    #[cfg(windows)]
    let file = otohane_foundation::windows::open(&mut options, path)
        .map_err(|_| config_error("cloud ASR API key file could not be opened"))?;
    let metadata = file
        .metadata()
        .map_err(|_| config_error("cloud ASR API key file metadata could not be read"))?;
    if !metadata.is_file() || otohane_foundation::platform::link(&metadata) || metadata.len() > 4096
    {
        return Err(config_error(
            "cloud ASR API key file must be a regular file within 4096 bytes",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(config_error(
                "cloud ASR API key file must be owned by the current user with mode 0400 or 0600",
            ));
        }
    }
    let mut key = String::new();
    file.take(4097)
        .read_to_string(&mut key)
        .map_err(|_| config_error("cloud ASR API key file could not be read"))?;
    if key.len() > 4096 {
        return Err(config_error("cloud ASR API key file exceeds 4096 bytes"));
    }
    let key = key
        .strip_prefix('\u{feff}')
        .unwrap_or(&key)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(config_error("cloud ASR API key file contains invalid data"));
    }
    Ok(key)
}

impl Client {
    pub fn new(launch: &Value, prompt: Option<&str>) -> Result<Self> {
        let provider = launch["asr_provider"].as_str().ok_or_else(invalid)?;
        let model = launch["asr_model"].as_str().ok_or_else(invalid)?;
        let gemini = provider == "gemini";
        let compatible = provider == "openai-compatible";
        let options: &[&str] = match provider {
            "openai" => &["api_key_file"],
            "openai-compatible" => &["base_url", "api_key_file"],
            "gemini" => &["api_key_file", "thinking_level"],
            _ => return Err(invalid()),
        };
        if if gemini {
            !super::valid_gemini_model_name(model)
        } else {
            !super::valid_model_name(model)
        } {
            return Err(invalid());
        }
        let known = |key: &str| {
            matches!(
                key,
                "kind"
                    | "asr_provider"
                    | "asr_model"
                    | "align_device"
                    | "runtime"
                    | "max_concurrency"
            ) || options.contains(&key)
        };
        if !launch
            .as_object()
            .is_some_and(|launch| launch.keys().all(|key| known(key)))
        {
            return Err(invalid());
        }
        let mut descriptor = json!({"provider":provider,"model":model,"base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null});
        let client_prompt = if gemini {
            let trimmed = prompt
                .unwrap_or(PROMPT)
                .trim_end_matches(['\r', '\n'])
                .to_owned();
            if trimmed.trim().is_empty() {
                return Err(invalid());
            }
            Some(trimmed)
        } else {
            match prompt {
                Some(raw) => {
                    let trimmed = raw.trim_end_matches(['\r', '\n']).to_owned();
                    if trimmed.trim().is_empty() {
                        return Err(invalid());
                    }
                    Some(trimmed)
                }
                None => None,
            }
        };
        let (endpoint, default) = if gemini {
            let text = client_prompt.as_deref().ok_or_else(invalid)?;
            descriptor["prompt_sha256"] = json!(format!("{:x}", Sha256::digest(text.as_bytes())));
            let default = super::accepts_thinking_level(model).then_some("low");
            descriptor["thinking_level"] = launch
                .get("thinking_level")
                .cloned()
                .unwrap_or(json!(default));
            (format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"),4)
        } else if compatible {
            let base = launch["base_url"].as_str().ok_or_else(invalid)?;
            if !base.bytes().all(|b| b.is_ascii_graphic())
                || base.contains(['@', '\\', '?', '#', '%'])
            {
                return Err(invalid());
            }
            let url = reqwest::Url::parse(base).map_err(|_| invalid())?;
            let base = url.as_str().trim_end_matches('/');
            descriptor["base_url"] = json!(base);
            (format!("{base}/audio/transcriptions"), 1)
        } else {
            ("https://api.openai.com/v1/audio/transcriptions".into(), 6)
        };
        super::validate_descriptor(&descriptor)?;
        let path = |v: &Value| -> Result<PathBuf> {
            let raw = v.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?;
            let path = otohane_foundation::tempspace::expand_current_user(Path::new(raw))
                .map_err(|_| invalid())?;
            path.is_absolute().then_some(path).ok_or_else(invalid)
        };
        let key = launch.get("api_key_file").map(path).transpose()?;
        if matches!(provider, "openai" | "gemini") && key.is_none() {
            return Err(invalid());
        }
        let concurrency = launch
            .get("max_concurrency")
            .map_or(Some(default), Value::as_u64)
            .filter(|n| (1..=12).contains(n))
            .ok_or_else(invalid)? as usize;
        Ok(Self {
            requests: request_limit(&endpoint, model, concurrency),
            descriptor,
            endpoint,
            prompt: client_prompt,
            key,
            concurrency,
        })
    }

    pub fn descriptor(&self) -> &Value {
        &self.descriptor
    }

    pub fn prompt(&self) -> Option<&str> {
        self.prompt.as_deref()
    }

    fn response_key(&self, input: &ObservationInput) -> Result<String> {
        let prep = &input.preparation;
        let mut request = json!({"schema":RESPONSE_SCHEMA,"cloud_asr":self.descriptor,
            "prepared_pcm_sha256":prep.prepared_pcm_sha256,"windows_16k":prep.windows_16k});
        if self.descriptor["provider"] != "gemini" {
            if let Some(prompt) = &self.prompt {
                request["prompt_sha256"] =
                    json!(format!("{:x}", Sha256::digest(prompt.as_bytes())));
            }
        }
        Ok(format!(
            "{:x}",
            Sha256::digest(serde_json::to_vec(&request)?)
        ))
    }

    /// Returns the saved response for the same audio and request, and sends only without one.
    pub fn transcribe(
        &self,
        responses: &ReplayStore,
        input: &ObservationInput,
        verified_windows: impl Read,
        budget: Duration,
    ) -> Result<Value> {
        input.validate()?;
        let key = self.response_key(input)?;
        let windows: Vec<Value> = match responses.restore(&key)? {
            Some((saved, _)) => serde_json::from_slice(&saved)?,
            None => {
                let windows = self.request_windows(input, verified_windows, budget)?;
                let provenance = json!({"format":RESPONSE_SCHEMA,"cloud_asr":self.descriptor});
                match responses.publish_or_restore(
                    &key,
                    &serde_json::to_vec(&windows)?,
                    provenance,
                )? {
                    Some(first) => serde_json::from_slice(&first)?,
                    None => windows,
                }
            }
        };
        let prep = &input.preparation;
        Ok(
            json!({"blob_sha256":input.blob_sha256,"prepared_blob_sha256":input.prepared_blob_sha256,"prepared_pcm_sha256":prep.prepared_pcm_sha256,
            "document":{"schema":super::TRANSCRIPT_SCHEMA,"cloud_asr":self.descriptor,
            "source_frames":prep.source_frames,"source_sample_rate":prep.source_sample_rate,"preparation":prep,
            "audio_prep":{"input16k_sha256":input.prepared_blob_sha256,"filter":prep.filter,"ffmpeg_sha256":prep.ffmpeg_sha256,"prepared_pcm_sha256":prep.prepared_pcm_sha256,"samples_16k":prep.samples_16k,"window_policy":prep.window_policy},"windows":windows}}),
        )
    }

    fn request_windows(
        &self,
        input: &ObservationInput,
        mut verified_windows: impl Read,
        budget: Duration,
    ) -> Result<Vec<Value>> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        runtime.block_on(async {
            let deadline = Instant::now() + budget.min(Duration::from_secs(600));
            timeout_at(
                deadline,
                self.collect(
                    &input.preparation.windows_16k,
                    &mut verified_windows,
                    deadline,
                ),
            )
            .await
            .map_err(|_| unavailable())?
        })
    }

    async fn collect(
        &self,
        cuts: &[(u64, u64)],
        windows: &mut impl Read,
        deadline: Instant,
    ) -> Result<Vec<Value>> {
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .build()
            .map_err(|_| invalid())?;
        let key = Arc::new(self.key.as_deref().map(read_key).transpose()?);
        let mut pending = JoinSet::new();
        let mut results = vec![Value::Null; cuts.len()];
        let mut cuts = cuts.iter().enumerate();
        loop {
            while pending.len() < self.concurrency {
                let Some((index, &(start, end))) = cuts.next() else {
                    break;
                };
                if end - start > 24 * 16000 {
                    return Err(Error::value("oversized ASR window"));
                }
                let mut wav = vec![0; 44 + 2 * (end - start) as usize];
                windows.read_exact(&mut wav)?;
                let (client, http, key) = (self.clone(), http.clone(), key.clone());
                pending.spawn(async move {
                    let text = client.send(&http, key.as_deref(), &wav, deadline).await?;
                    let row =
                        json!({"window":index,"start_sample":start,"end_sample":end,"text":text});
                    Ok::<_, Error>((index, row))
                });
            }
            let Some(result) = pending.join_next().await else {
                break;
            };
            let (index, window) = result.map_err(|_| Error::runtime("ASR task failed"))??;
            results[index] = window;
        }
        Ok(results)
    }

    async fn send(
        &self,
        http: &reqwest::Client,
        key: Option<&str>,
        wav: &[u8],
        deadline: Instant,
    ) -> Result<String> {
        for attempt in 0..3 {
            let permit = self.requests.acquire().await.map_err(|_| unavailable())?;
            let result = self.request(http, key, wav).await?;
            drop(permit);
            match result {
                Reply::Text(text) => return Ok(text),
                Reply::Retry(delay) if attempt < 2 => {
                    let delay = delay.max(Duration::from_secs(2 << attempt));
                    if delay >= deadline.saturating_duration_since(Instant::now()) {
                        return Err(unavailable());
                    }
                    sleep(delay).await
                }
                Reply::Retry(_) => return Err(unavailable()),
            }
        }
        Err(unavailable())
    }

    async fn request(
        &self,
        http: &reqwest::Client,
        key: Option<&str>,
        wav: &[u8],
    ) -> Result<Reply> {
        let gemini = self.descriptor["provider"] == "gemini";
        let mut req = http.post(&self.endpoint);
        if gemini {
            let mut key = HeaderValue::from_str(key.ok_or_else(invalid)?).map_err(|_| invalid())?;
            key.set_sensitive(true);
            let prompt = self.prompt.as_deref().ok_or_else(invalid)?;
            let mut body = json!({
                "contents":[{"parts":[{"text":prompt},{"inlineData":{"mimeType":"audio/wav","data":STANDARD.encode(wav)}}]}]
            });
            let level = &self.descriptor["thinking_level"];
            if !level.is_null() {
                body["generationConfig"] = json!({"thinkingConfig":{"thinkingLevel":level}});
            }
            req = req.header("x-goog-api-key", key).json(&body);
        } else {
            let model = self.descriptor["model"].as_str().ok_or_else(invalid)?;
            let language = if model == "gpt-transcribe" {
                "languages[]"
            } else {
                "language"
            };
            if let Some(key) = key {
                req = req.bearer_auth(key)
            }
            let mut form = Form::new()
                .text("model", model.to_owned())
                .text(language, "ja")
                .text("response_format", "json");
            if let Some(prompt) = &self.prompt {
                form = form.text("prompt", prompt.clone());
            }
            req = req.multipart(
                form.part(
                    "file",
                    Part::bytes(wav.to_owned())
                        .file_name("window.wav")
                        .mime_str("audio/wav")
                        .map_err(|_| invalid())?,
                ),
            );
        }
        let mut response = req.send().await.map_err(|e| {
            if is_tls_failure(&e) {
                Error::runtime("ASR TLS validation failed")
            } else {
                unavailable()
            }
        })?;
        if response.status().is_redirection() {
            return Err(Error::runtime("ASR redirect rejected"));
        }
        let delay = response
            .headers()
            .get("retry-after")
            .and_then(|v| v.to_str().ok())
            .and_then(|v| {
                v.parse::<u64>().ok().map(Duration::from_secs).or_else(|| {
                    httpdate::parse_http_date(v)
                        .ok()?
                        .duration_since(SystemTime::now())
                        .ok()
                })
            })
            .unwrap_or_default()
            .min(Duration::from_secs(600));
        let status = response.status().as_u16();
        if status != 200 {
            let mut bytes = Vec::new();
            let mut complete = true;
            loop {
                match response.chunk().await {
                    Ok(Some(chunk)) => {
                        if bytes.len().saturating_add(chunk.len()) > LIMIT {
                            complete = false;
                            break;
                        }
                        bytes.extend_from_slice(&chunk);
                    }
                    Ok(None) => break,
                    Err(_) => {
                        complete = false;
                        break;
                    }
                }
            }
            let body: Value = if complete {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            } else {
                Value::Null
            };
            return failure(status, &body, delay);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len().saturating_add(chunk.len()) > LIMIT {
                return Err(request_error("cloud ASR response exceeded size limit"));
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        if !body["error"].is_null() {
            if is_quota_error(&body) {
                return Err(rejected("cloud ASR quota exceeded"));
            }
            return Err(request_error("cloud ASR returned an error payload"));
        }
        if !body["refusal"].is_null() {
            return Err(rejected("cloud ASR refused the request"));
        }
        let text = if gemini {
            if !body["promptFeedback"]["blockReason"].is_null() {
                return Err(rejected("cloud ASR blocked prompt due to safety policy"));
            }
            let candidate = &body["candidates"][0];
            match candidate["finishReason"].as_str() {
                Some("STOP") => {
                    let content = &candidate["content"];
                    if !content.is_null() && !content.is_object() {
                        return Err(request_error("cloud ASR returned malformed content"));
                    }
                    texts(&content["parts"])?
                }
                Some(
                    "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII"
                    | "IMAGE_SAFETY",
                ) => return Err(rejected("cloud ASR output rejected by safety policy")),
                _ => return Err(request_error("cloud ASR returned an incomplete response")),
            }
        } else {
            body["text"]
                .as_str()
                .ok_or_else(|| request_error("cloud ASR returned a malformed response"))?
                .to_owned()
        };
        Ok(Reply::Text(text))
    }
}

enum Reply {
    Text(String),
    Retry(Duration),
}

fn is_quota_error(body: &Value) -> bool {
    matches!(
        body["error"]["code"].as_str(),
        Some("insufficient_quota" | "billing_hard_limit_reached")
    )
}

fn failure(status: u16, body: &Value, delay: Duration) -> Result<Reply> {
    if is_quota_error(body) {
        return Err(rejected("cloud ASR quota exceeded"));
    }
    let invalid_key = body["error"]["details"]
        .as_array()
        .is_some_and(|details| details.iter().any(|d| d["reason"] == "API_KEY_INVALID"));
    if invalid_key {
        return Err(auth_error(format!(
            "cloud ASR authentication failed (HTTP {status})"
        )));
    }
    match status {
        401 | 403 => Err(auth_error(format!(
            "cloud ASR authentication failed (HTTP {status})"
        ))),
        408 | 429 | 500 | 502 | 503 | 504 | 520..=524 => Ok(Reply::Retry(delay)),
        400..=499 => Err(request_error(format!(
            "cloud ASR request rejected (HTTP {status})"
        ))),
        _ => Err(request_error(format!(
            "cloud ASR returned unexpected status (HTTP {status})"
        ))),
    }
}

fn texts(parts: &Value) -> Result<String> {
    if parts.is_null() {
        return Ok(String::new());
    }
    let mut result = String::new();
    for part in parts
        .as_array()
        .ok_or_else(|| request_error("cloud ASR returned malformed content parts"))?
    {
        if part["thought"] == true {
            continue;
        }
        result.push_str(
            part["text"]
                .as_str()
                .ok_or_else(|| request_error("cloud ASR returned non-text content part"))?,
        );
    }
    Ok(result)
}

#[cfg(test)]
mod key_tests {
    use super::*;

    #[test]
    fn read_key_accepts_crlf_and_utf8_bom() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("openai.key");
        std::fs::write(&path, "\u{feff}sk-test-key-12345\r\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(read_key(&path).unwrap(), "sk-test-key-12345");
    }

    #[test]
    fn read_key_returns_config_error_on_missing_or_insecure_files() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.key");
        assert_eq!(read_key(&missing).unwrap_err().kind, CONFIG_ERROR);
        assert_eq!(
            read_key(Path::new("relative.key")).unwrap_err().kind,
            CONFIG_ERROR
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let open = dir.path().join("open.key");
            std::fs::write(&open, "sk-secret-value\n").unwrap();
            std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o644)).unwrap();
            let err = read_key(&open).unwrap_err();
            assert_eq!(err.kind, CONFIG_ERROR);
            assert!(!err.message.contains("sk-secret-value"));

            let link = dir.path().join("link.key");
            #[expect(
                clippy::disallowed_methods,
                reason = "test symlink rejection in read_key"
            )]
            std::os::unix::fs::symlink(&open, &link).unwrap();
            assert_eq!(read_key(&link).unwrap_err().kind, CONFIG_ERROR);
        }
    }
}
#[cfg(test)]
mod prompt_tests {
    use super::*;
    use crate::observation_windows::{
        ObservationPreparation, FILTER_MONO, PREPARATION_SCHEMA, WINDOW_POLICY,
    };
    use std::{
        io::{BufRead, BufReader, Write},
        net::TcpListener,
        thread,
    };

    fn start_mock(body: &'static str) -> Result<(String, thread::JoinHandle<Vec<u8>>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}/v1", listener.local_addr()?);
        let handle = thread::spawn(move || {
            let Ok((mut socket, _)) = listener.accept() else {
                return Vec::new();
            };
            let mut reader = BufReader::new(&mut socket);
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match reader.read_until(b'\n', &mut request) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let size = String::from_utf8_lossy(&request)
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| {
                    line.strip_prefix("content-length: ")
                        .and_then(|v| v.parse::<usize>().ok())
                })
                .unwrap_or(0);
            let mut bytes = vec![0; size];
            let _ = reader.read_exact(&mut bytes);
            request.extend(bytes);
            let _ = write!(
                socket,
                "HTTP/1.1 200 Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            request
        });
        Ok((base, handle))
    }

    fn sample_input() -> ObservationInput {
        ObservationInput {
            blob_sha256: "a".repeat(64),
            prepared_blob_sha256: "b".repeat(64),
            preparation: ObservationPreparation {
                schema: PREPARATION_SCHEMA.into(),
                source_frames: 1,
                source_sample_rate: 16000,
                samples_16k: 1,
                prepared_pcm_sha256: "c".repeat(64),
                ffmpeg_sha256: "d".repeat(64),
                filter: FILTER_MONO.into(),
                windows_16k: vec![(0, 1)],
                windows_source: vec![(0, 1)],
                window_policy: WINDOW_POLICY,
            },
        }
    }

    #[test]
    fn openai_and_compatible_send_prompt_form_field_and_bind_cache_key() {
        let mut key_file = tempfile::NamedTempFile::new().expect("key file");
        writeln!(key_file, "mock-openai-key").expect("write key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(key_file.path(), fs::Permissions::from_mode(0o600))
                .expect("chmod key");
        }

        for (provider, model, with_key) in [
            ("openai", "gpt-transcribe", true),
            ("openai-compatible", "whisper", false),
        ] {
            let (base, handle) = start_mock(r#"{"text":"文字起こし"}"#).expect("start mock");
            let launch = if with_key {
                json!({
                    "asr_provider": provider,
                    "asr_model": model,
                    "api_key_file": key_file.path()
                })
            } else {
                json!({
                    "asr_provider": provider,
                    "asr_model": model,
                    "base_url": base
                })
            };

            assert!(Client::new(&launch, Some("   \r\n")).is_err());

            let unprompted = Client::new(&launch, None).expect("unprompted client");
            let mut prompted =
                Client::new(&launch, Some("固有語彙プロンプト\r\n")).expect("prompted client");
            let other_prompted =
                Client::new(&launch, Some("別プロンプト")).expect("other prompted client");
            assert_eq!(unprompted.prompt(), None);
            assert_eq!(prompted.prompt(), Some("固有語彙プロンプト"));

            let input = sample_input();
            assert_ne!(
                unprompted.response_key(&input).expect("unprompted key"),
                prompted.response_key(&input).expect("prompted key")
            );
            assert_ne!(
                prompted.response_key(&input).expect("prompted key"),
                other_prompted
                    .response_key(&input)
                    .expect("other prompted key")
            );

            if with_key {
                prompted.endpoint = format!("{base}/audio/transcriptions");
            }
            let store_dir = tempfile::tempdir().expect("store dir");
            let store = ReplayStore::new(store_dir.path());
            let mut wav = [0; 46];
            wav[..4].copy_from_slice(b"RIFF");
            let response = prompted
                .transcribe(&store, &input, &wav[..], Duration::from_secs(5))
                .expect("transcribe");
            assert_eq!(response["document"]["windows"][0]["text"], "文字起こし");
            let request_bytes = handle.join().expect("mock server thread");
            let request = String::from_utf8_lossy(&request_bytes);
            assert!(
                request.contains("name=\"prompt\"") && request.contains("固有語彙プロンプト"),
                "{provider}: {request}"
            );
        }
    }

    #[test]
    fn gemini_silent_windows_and_malformed_parts_handling() {
        let mut key_file = tempfile::NamedTempFile::new().expect("key file");
        writeln!(key_file, "mock-gemini-key").expect("write key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(key_file.path(), fs::Permissions::from_mode(0o600))
                .expect("chmod key");
        }
        let launch = json!({
            "asr_provider": "gemini",
            "asr_model": "gemini-4-carbon",
            "api_key_file": key_file.path()
        });
        for silent_body in [
            r#"{"candidates":[{"finishReason":"STOP"}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{}}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":null}}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[]}}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"thought":true,"text":"silence"}]}}]}"#,
        ] {
            let (base, handle) = start_mock(silent_body).expect("start mock");
            let mut client = Client::new(&launch, None).expect("gemini client");
            client.endpoint = format!("{base}/models/gemini-4-carbon:generateContent");
            let store_dir = tempfile::tempdir().expect("store dir");
            let store = ReplayStore::new(store_dir.path());
            let mut wav = [0; 46];
            wav[..4].copy_from_slice(b"RIFF");
            let response = client
                .transcribe(&store, &sample_input(), &wav[..], Duration::from_secs(5))
                .expect("silent window succeeds");
            assert_eq!(
                response["document"]["windows"][0]["text"], "",
                "{silent_body}"
            );
            handle.join().expect("mock thread");
        }

        for malformed_body in [
            r#"{"candidates":[{"finishReason":"STOP","content":"bad"}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":"bad"}}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"inlineData":{}}]}}]}"#,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"thought":false}]}}]}"#,
        ] {
            let (base, handle) = start_mock(malformed_body).expect("start mock");
            let mut client = Client::new(&launch, None).expect("gemini client");
            client.endpoint = format!("{base}/models/gemini-4-carbon:generateContent");
            let store_dir = tempfile::tempdir().expect("store dir");
            let store = ReplayStore::new(store_dir.path());
            let mut wav = [0; 46];
            wav[..4].copy_from_slice(b"RIFF");
            let err = client
                .transcribe(&store, &sample_input(), &wav[..], Duration::from_secs(5))
                .expect_err("malformed body must error");
            assert_eq!(err.kind, REQUEST_ERROR, "{malformed_body}");
            handle.join().expect("mock thread");
        }
    }

    #[test]
    fn gemini_rejects_slash_in_model_name_and_retries_408_and_52x() {
        let mut key_file = tempfile::NamedTempFile::new().expect("key file");
        writeln!(key_file, "mock-gemini-key").expect("write key");
        let bad_gemini = json!({
            "asr_provider": "gemini",
            "asr_model": "models/gemini-4-carbon",
            "api_key_file": key_file.path()
        });
        assert!(Client::new(&bad_gemini, None).is_err());

        for status in [408, 520, 521, 522, 523, 524] {
            assert!(
                matches!(
                    failure(status, &Value::Null, Duration::ZERO),
                    Ok(Reply::Retry(_))
                ),
                "expected retry for HTTP {status}"
            );
        }
    }

    fn start_raw_mock(raw_response: Vec<u8>) -> Result<(String, thread::JoinHandle<()>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let base = format!("http://{}/v1", listener.local_addr()?);
        let handle = thread::spawn(move || {
            let Ok((mut socket, _)) = listener.accept() else {
                return;
            };
            let mut reader = BufReader::new(&mut socket);
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                match reader.read_until(b'\n', &mut request) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
            }
            let size = String::from_utf8_lossy(&request)
                .to_ascii_lowercase()
                .lines()
                .find_map(|line| {
                    line.strip_prefix("content-length: ")
                        .and_then(|v| v.parse::<usize>().ok())
                })
                .unwrap_or(0);
            let mut bytes = vec![0; size];
            let _ = reader.read_exact(&mut bytes);
            let _ = socket.write_all(&raw_response);
            let _ = socket.flush();
        });
        Ok((base, handle))
    }

    fn send_mock_request(raw_response: Vec<u8>) -> Result<Reply> {
        let (base, handle) = start_raw_mock(raw_response)?;
        let launch = json!({
            "asr_provider": "openai-compatible",
            "asr_model": "whisper",
            "base_url": base
        });
        let client = Client::new(&launch, None)?;
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let result = runtime.block_on(async {
            let http = reqwest::Client::builder()
                .no_proxy()
                .redirect(Policy::none())
                .build()
                .expect("http client");
            let mut wav = [0; 46];
            wav[..4].copy_from_slice(b"RIFF");
            client.request(&http, None, &wav).await
        });
        let _ = handle.join();
        result
    }

    #[test]
    fn non_200_status_classification_survives_oversized_and_truncated_bodies() {
        let oversized = vec![b'x'; LIMIT + 1024];

        let mut resp_503 = format!(
            "HTTP/1.1 503 Service Unavailable\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            oversized.len()
        )
        .into_bytes();
        resp_503.extend_from_slice(&oversized);
        assert!(matches!(
            send_mock_request(resp_503).expect("503 should retry"),
            Reply::Retry(_)
        ));

        let mut resp_429 = format!(
            "HTTP/1.1 429 Too Many Requests\r\nRetry-After: 5\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            oversized.len()
        )
        .into_bytes();
        resp_429.extend_from_slice(&oversized);
        assert!(matches!(
            send_mock_request(resp_429).expect("429 should retry"),
            Reply::Retry(delay) if delay == Duration::from_secs(5)
        ));

        for status in [401_u16, 403_u16] {
            let mut resp_oversized = format!(
                "HTTP/1.1 {status} Auth Error\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                oversized.len()
            )
            .into_bytes();
            resp_oversized.extend_from_slice(&oversized);
            let err = send_mock_request(resp_oversized).err().expect("auth error");
            assert_eq!(err.kind, AUTH_ERROR, "oversized HTTP {status}");

            let resp_truncated = format!(
                "HTTP/1.1 {status} Auth Error\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{{\"err\":"
            )
            .into_bytes();
            let err = send_mock_request(resp_truncated).err().expect("auth error");
            assert_eq!(err.kind, AUTH_ERROR, "truncated HTTP {status}");
        }

        let mut resp_200 = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            oversized.len()
        )
        .into_bytes();
        resp_200.extend_from_slice(&oversized);
        let err = send_mock_request(resp_200)
            .err()
            .expect("oversized 200 error");
        assert_eq!(err.kind, REQUEST_ERROR);
    }
}

#[cfg(test)]
mod tests;
