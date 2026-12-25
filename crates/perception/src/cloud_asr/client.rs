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
    time::{sleep, timeout, timeout_at, Instant},
};

pub const UNAVAILABLE: &str = "cloud_asr_unavailable";
const RESPONSE_SCHEMA: &str = "otohane.cloud-asr-response.v1";
const LIMIT: usize = 1024 * 1024;
const PROMPT:&str="この日本語音声を聞こえた通りに文字起こししてください。言い直し、合図、囁き、吐息や非語彙発声の間の言葉も含め、文の区切りに句読点（。？！…）を付けて、文字起こしテキストのみを出力してください。話者ラベル・タイムスタンプ・解説は一切不要です。発話が無い場合は空文字のみを返してください。";

fn unavailable() -> Error {
    Error::new(UNAVAILABLE, "cloud ASR unavailable")
}
fn invalid() -> Error {
    Error::value("invalid cloud ASR configuration")
}

#[derive(Clone)]
pub struct Client {
    descriptor: Value,
    endpoint: String,
    prompt: String,
    key: Option<PathBuf>,
    cli: Option<PathBuf>,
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
    if !path.is_absolute()
        || !fs::symlink_metadata(path)
            .map_err(|_| unavailable())?
            .is_file()
    {
        return Err(unavailable());
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).map_err(|_| unavailable())?;
    let metadata = file.metadata().map_err(|_| unavailable())?;
    if !metadata.is_file() || metadata.len() > 4096 {
        return Err(unavailable());
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !matches!(metadata.mode() & 0o7777, 0o400 | 0o600)
            || metadata.uid() != rustix::process::geteuid().as_raw()
        {
            return Err(unavailable());
        }
    }
    let mut key = String::new();
    file.take(4097)
        .read_to_string(&mut key)
        .map_err(|_| unavailable())?;
    if key.len() > 4096 {
        return Err(unavailable());
    }
    let key = key
        .strip_prefix('\u{feff}')
        .unwrap_or(&key)
        .trim_end_matches(['\r', '\n'])
        .to_owned();
    if key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(unavailable());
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
            "gemini" => &["gemini_cli", "api_key_file", "thinking_level"],
            _ => return Err(invalid()),
        };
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
        let prompt = prompt
            .unwrap_or(PROMPT)
            .trim_end_matches(['\r', '\n'])
            .to_owned();
        let (endpoint, default) = if gemini {
            if prompt.trim().is_empty() {
                return Err(invalid());
            }
            descriptor["prompt_sha256"] = json!(format!("{:x}", Sha256::digest(prompt.as_bytes())));
            descriptor["thinking_level"] = launch
                .get("thinking_level")
                .cloned()
                .unwrap_or(json!("low"));
            (format!("https://generativelanguage.googleapis.com/v1beta/models/{model}:generateContent"),4)
        } else if compatible {
            let base = launch["base_url"].as_str().ok_or_else(invalid)?;
            if !base.bytes().all(|b| b.is_ascii_graphic())
                || base.contains(['@', '\\', '?', '#', '%'])
                || !regex::Regex::new(r"^[A-Za-z0-9][A-Za-z0-9._:/@+\-]{0,199}$")
                    .map_err(|_| invalid())?
                    .is_match(model)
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
            let path = Path::new(v.as_str().filter(|s| !s.is_empty()).ok_or_else(invalid)?);
            let path = match path.strip_prefix("~") {
                Ok(relative) => std::env::home_dir().ok_or_else(invalid)?.join(relative),
                Err(_) => path.to_owned(),
            };
            path.is_absolute().then_some(path).ok_or_else(invalid)
        };
        let key = launch.get("api_key_file").map(path).transpose()?;
        if provider == "openai" && key.is_none() {
            return Err(invalid());
        }
        let cli = if gemini && key.is_none() {
            Some(path(
                launch
                    .get("gemini_cli")
                    .unwrap_or(&json!("~/.local/bin/gemini-api")),
            )?)
        } else {
            None
        };
        let concurrency = launch
            .get("max_concurrency")
            .map_or(Some(default), Value::as_u64)
            .filter(|n| (1..=12).contains(n))
            .ok_or_else(invalid)? as usize;
        Ok(Self {
            requests: request_limit(&endpoint, model, concurrency),
            descriptor,
            endpoint,
            prompt,
            key,
            cli,
            concurrency,
        })
    }

    pub fn descriptor(&self) -> &Value {
        &self.descriptor
    }

    /// The key names only what the provider receives. Hashing any product code into it would make
    /// source edits resend paid requests.
    fn response_key(&self, input: &ObservationInput) -> Result<String> {
        let prep = &input.preparation;
        let request = json!({"schema":RESPONSE_SCHEMA,"cloud_asr":self.descriptor,
            "prepared_pcm_sha256":prep.prepared_pcm_sha256,"windows_16k":prep.windows_16k});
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
        if let Some(cli) = &self.cli {
            check_auth(cli).await?;
        }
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
            let result = if let Some(cli) = &self.cli {
                self.gemini_cli(cli, wav).await?
            } else {
                self.request(http, key, wav).await?
            };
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
            req=req.header("x-goog-api-key",key).json(&json!({
                "contents":[{"parts":[{"text":self.prompt},{"inlineData":{"mimeType":"audio/wav","data":STANDARD.encode(wav)}}]}],
                "generationConfig":{"thinkingConfig":{"thinkingLevel":self.descriptor["thinking_level"]}}
            }));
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
            req = req.multipart(
                Form::new()
                    .text("model", model.to_owned())
                    .text(language, "ja")
                    .text("response_format", "json")
                    .part(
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
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| unavailable())? {
            if bytes.len() + chunk.len() > LIMIT {
                return Err(unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
        let status = response.status().as_u16();
        if status != 200 {
            return failure(status, &body, delay);
        }
        if !body["error"].is_null() || !body["refusal"].is_null() {
            return Err(unavailable());
        }
        let text = if gemini {
            let candidate = &body["candidates"][0];
            if candidate["finishReason"] != "STOP"
                || !body["promptFeedback"]["blockReason"].is_null()
            {
                return Err(unavailable());
            }
            texts(&candidate["content"]["parts"], false)?
        } else {
            body["text"].as_str().ok_or_else(unavailable)?.to_owned()
        };
        Ok(Reply::Text(text))
    }
}

enum Reply {
    Text(String),
    Retry(Duration),
}

fn failure(status: u16, body: &Value, delay: Duration) -> Result<Reply> {
    if matches!(status, 429 | 500 | 502 | 503 | 504)
        && !matches!(
            body["error"]["code"].as_str(),
            Some("insufficient_quota" | "billing_hard_limit_reached")
        )
    {
        Ok(Reply::Retry(delay))
    } else {
        Err(unavailable())
    }
}

fn texts(parts: &Value, cli: bool) -> Result<String> {
    let mut result = None;
    for part in parts.as_array().ok_or_else(unavailable)? {
        if cli && part["type"] != "text" {
            return Err(unavailable());
        }
        if part["thought"] == true {
            continue;
        }
        result
            .get_or_insert_with(String::new)
            .push_str(part["text"].as_str().ok_or_else(unavailable)?);
    }
    result.ok_or_else(unavailable)
}

mod gemini;
use gemini::check_auth;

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
}
#[cfg(test)]
mod tests;
