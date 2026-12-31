use super::*;
use crate::observation_windows::{
    ObservationPreparation, FILTER_MONO, PREPARATION_SCHEMA, WINDOW_POLICY,
};
use otohane_foundation::config::{AsrProviderEntry, AsrProviderKind};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

const BUDGET: Duration = Duration::from_secs(5);

fn serve(response: Vec<u8>, wait: Duration) -> (String, thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let handle = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(&mut socket);
        let mut request = Vec::new();
        while !request.ends_with(b"\r\n\r\n") {
            assert_ne!(reader.read_until(b'\n', &mut request).unwrap(), 0);
        }
        let size = String::from_utf8_lossy(&request)
            .to_ascii_lowercase()
            .lines()
            .find_map(|line| {
                line.strip_prefix("content-length: ")
                    .and_then(|v| v.parse::<usize>().ok())
            })
            .unwrap();
        let mut bytes = vec![0; size];
        reader.read_exact(&mut bytes).unwrap();
        request.extend(bytes);
        thread::sleep(wait);
        let _ = socket.write_all(&response);
        request
    });
    (origin, handle)
}

fn response(status: u16, headers: &str, body: &str) -> Vec<u8> {
    format!(
        "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}",
        body.len()
    )
    .into_bytes()
}

fn mock(status: u16, body: &str, wait: Duration) -> (String, thread::JoinHandle<Vec<u8>>) {
    serve(response(status, "", body), wait)
}

fn entry(provider: AsrProviderKind, model: &str) -> AsrProviderEntry {
    AsrProviderEntry {
        provider,
        model: model.into(),
        api_key_file: None,
        base_url: None,
        thinking_level: None,
    }
}

fn new_client(
    entry: &AsrProviderEntry,
    key: Option<&Path>,
    prompt: Option<&str>,
) -> Result<Client> {
    let mut launch = json!({"asr_provider":entry.provider,"asr_model":entry.model});
    if let Some(key) = key {
        launch["api_key_file"] = json!(key);
    }
    if let Some(base_url) = &entry.base_url {
        launch["base_url"] = json!(base_url);
    }
    if let Some(level) = &entry.thinking_level {
        launch["thinking_level"] = json!(level);
    }
    Client::new(&launch, prompt)
}

fn compatible_entry(base: &str) -> AsrProviderEntry {
    AsrProviderEntry {
        base_url: Some(base.into()),
        ..entry(AsrProviderKind::OpenaiCompatible, "whisper")
    }
}

fn compatible(base: &str) -> Result<Client> {
    new_client(&compatible_entry(base), None, None)
}

fn redirect(client: &mut Client, origin: &str) {
    client.endpoint = client
        .endpoint
        .replace("https://generativelanguage.googleapis.com", origin)
        .replace("https://api.openai.com", origin);
}

fn input(pcm: char) -> ObservationInput {
    ObservationInput {
        blob_sha256: "a".repeat(64),
        prepared_blob_sha256: "b".repeat(64),
        preparation: ObservationPreparation {
            schema: PREPARATION_SCHEMA.into(),
            source_frames: 1,
            source_sample_rate: 16000,
            samples_16k: 1,
            prepared_pcm_sha256: pcm.to_string().repeat(64),
            ffmpeg_sha256: "d".repeat(64),
            filter: FILTER_MONO.into(),
            windows_16k: vec![(0, 1)],
            windows_source: vec![(0, 1)],
            window_policy: WINDOW_POLICY,
        },
    }
}

fn wav() -> [u8; 46] {
    let mut wav = [0; 46];
    wav[..4].copy_from_slice(b"RIFF");
    wav
}

fn transcribe(client: &Client, budget: Duration) -> Result<Value> {
    let responses = tempfile::tempdir()?;
    transcribe_with(client, &ReplayStore::new(responses.path()), 'c', budget)
}

fn transcribe_with(
    client: &Client,
    responses: &ReplayStore,
    pcm: char,
    budget: Duration,
) -> Result<Value> {
    client.transcribe(responses, &input(pcm), &wav()[..], budget)
}

fn key() -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "mock-key").unwrap();
    file
}

fn split_request(request: Vec<u8>) -> (String, String) {
    let request = String::from_utf8(request).unwrap();
    let (head, body) = request.split_once("\r\n\r\n").unwrap();
    (head.into(), body.into())
}

#[test]
fn descriptors_and_paid_response_keys_are_stable() {
    let key = key();
    let compatible = compatible_entry("https://example.org/v1/");
    let gemini = entry(AsrProviderKind::Gemini, "gemini-4-carbon");
    let high = AsrProviderEntry {
        thinking_level: Some("high".into()),
        ..gemini.clone()
    };
    for (entry, prompt, descriptor, response_key) in [
        (
            entry(AsrProviderKind::Openai, "gpt-transcribe"),
            None,
            r#"{"provider":"openai","model":"gpt-transcribe","base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null}"#,
            "4cd1f2ab178a7bc86beae7d1f23dcd69b65aa8fd044dfe097b64051ff3a5ba54",
        ),
        (
            entry(AsrProviderKind::Openai, "gpt-transcribe"),
            Some("固有語彙\r\n"),
            r#"{"provider":"openai","model":"gpt-transcribe","base_url":null,"language":"ja","prompt_sha256":null,"thinking_level":null}"#,
            "95da52e9cfff13db5607feb5d1c70cb8fb2ae6a071ac567988511520ed6800de",
        ),
        (
            compatible.clone(),
            None,
            r#"{"provider":"openai-compatible","model":"whisper","base_url":"https://example.org/v1","language":"ja","prompt_sha256":null,"thinking_level":null}"#,
            "53b33e7ae4b6e1bd21296e99c674eb858701b9d51ce2f04836a8db51876008ba",
        ),
        (
            compatible,
            Some("固有語彙"),
            r#"{"provider":"openai-compatible","model":"whisper","base_url":"https://example.org/v1","language":"ja","prompt_sha256":null,"thinking_level":null}"#,
            "cc63eee3bf32f28ca04df7d37f083a747e7878d9e1dbd2da4a767cc90b6b7fab",
        ),
        (
            gemini.clone(),
            None,
            r#"{"provider":"gemini","model":"gemini-4-carbon","base_url":null,"language":"ja","prompt_sha256":"95fcb9cb704759505af2463432fd17d82c58f54e1388550cdc39ca5376c23a98","thinking_level":"low"}"#,
            "a883177db48ad4273f58d9e2839f86b2a414088850af4d1dffae018fe6d4c614",
        ),
        (
            high,
            Some("固有語彙\r\n"),
            r#"{"provider":"gemini","model":"gemini-4-carbon","base_url":null,"language":"ja","prompt_sha256":"6a98e8e080869cefc312220c53b4e9c99c037cd582a9ddeae17e4556d9e33c6d","thinking_level":"high"}"#,
            "1fccccdc220ac1d095add69c3b7493d34a9bfbd36a32ebcd3a7c88abfdeedc32",
        ),
        (
            entry(AsrProviderKind::Gemini, "gemini-2.5-pro"),
            None,
            r#"{"provider":"gemini","model":"gemini-2.5-pro","base_url":null,"language":"ja","prompt_sha256":"95fcb9cb704759505af2463432fd17d82c58f54e1388550cdc39ca5376c23a98","thinking_level":null}"#,
            "1bf9961e5210e626bdbfca56772839bd78df57355c504b1bae27b10a578acbfb",
        ),
    ] {
        let client = new_client(&entry, Some(key.path()), prompt).unwrap();
        assert_eq!(client.descriptor().to_string(), descriptor);
        assert_eq!(client.response_key(&input('c')).unwrap(), response_key);
    }
}

#[test]
fn blank_prompts_are_rejected_and_trailing_newlines_are_dropped() {
    let key = key();
    for entry in [
        entry(AsrProviderKind::Openai, "gpt-transcribe"),
        compatible_entry("https://example.org/v1"),
        entry(AsrProviderKind::Gemini, "gemini-4-carbon"),
    ] {
        let client = |prompt| new_client(&entry, Some(key.path()), prompt);
        assert!(client(Some("   \r\n")).is_err());
        assert_eq!(client(Some(" 語彙\r\n")).unwrap().prompt(), Some(" 語彙"));
        assert_eq!(
            client(None).unwrap().prompt(),
            (entry.provider == AsrProviderKind::Gemini).then_some(PROMPT)
        );
    }
}

#[test]
fn openai_and_compatible_send_the_same_multipart_form() {
    let key = key();
    for (provider, model, language, prompt, concurrency) in [
        (
            AsrProviderKind::Openai,
            "gpt-transcribe",
            "languages[]",
            Some("固有語彙"),
            6,
        ),
        (
            AsrProviderKind::Openai,
            "gpt-4o-transcribe",
            "language",
            None,
            6,
        ),
        (
            AsrProviderKind::OpenaiCompatible,
            "whisper",
            "language",
            Some("固有語彙"),
            1,
        ),
    ] {
        let official = provider == AsrProviderKind::Openai;
        let (origin, handle) = mock(200, r#"{"text":"音声"}"#, Duration::ZERO);
        let entry = AsrProviderEntry {
            base_url: (!official).then(|| format!("{origin}/v1")),
            ..entry(provider, model)
        };
        let mut client = new_client(&entry, official.then_some(key.path()), prompt).unwrap();
        assert_eq!(client.concurrency, concurrency);
        redirect(&mut client, &origin);
        let envelope = transcribe(&client, BUDGET).unwrap();
        assert_eq!(envelope["document"]["windows"][0]["text"], "音声");
        crate::asr_alignment::RawTranscript::from_document(envelope["document"].clone()).unwrap();

        let (head, body) = split_request(handle.join().unwrap());
        assert!(head.starts_with("POST /v1/audio/transcriptions "));
        assert_eq!(head.contains("Bearer mock-key"), official);
        let boundary = body.lines().next().unwrap();
        let mut expected: String = [
            ("model", Some(model)),
            (language, Some("ja")),
            ("response_format", Some("json")),
            ("prompt", prompt),
        ]
        .into_iter()
        .filter_map(|(name, value)| {
            let value = value?;
            Some(format!(
                "{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"
            ))
        })
        .collect();
        expected.push_str(&format!(
            "{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"window.wav\"\r\nContent-Type: audio/wav\r\n\r\nRIFF{}\r\n{boundary}--\r\n",
            "\0".repeat(42)
        ));
        assert_eq!(body, expected);
    }
}

#[test]
fn paid_responses_are_sent_once_for_the_same_audio_and_request() {
    let directory = tempfile::tempdir().unwrap();
    let responses = ReplayStore::new(directory.path());
    let (base, handle) = mock(200, r#"{"text":"音声"}"#, Duration::ZERO);
    let first = transcribe_with(&compatible(&base).unwrap(), &responses, 'c', BUDGET).unwrap();
    handle.join().unwrap();
    let repeated = transcribe_with(&compatible(&base).unwrap(), &responses, 'c', BUDGET).unwrap();
    assert_eq!(repeated, first);

    let other_model = AsrProviderEntry {
        model: "other".into(),
        ..compatible_entry(&base)
    };
    let other_model = new_client(&other_model, None, None).unwrap();
    for (client, pcm) in [(compatible(&base).unwrap(), 'e'), (other_model, 'c')] {
        let error = transcribe_with(&client, &responses, pcm, BUDGET).unwrap_err();
        assert_eq!(
            error.kind, UNAVAILABLE,
            "a new request must reach the provider"
        );
    }
}

#[test]
fn only_loopback_can_use_plain_http() {
    for base in [
        "http://localhost",
        "http://127.0.0.1:8000",
        "http://[::1]",
        "https://example.org/v1",
    ] {
        assert!(compatible(base).is_ok(), "{base}")
    }
    for base in [
        "http://example.org",
        "http://localhost.example.org",
        "http://10.1.1.1",
        "http://localhost@evil.example",
        "https://localhost?secret",
        "https://localhost#fragment",
        "https://256.256.256.256",
    ] {
        assert!(compatible(base).is_err(), "{base}")
    }
}

#[test]
fn gemini_sends_the_prompt_and_only_a_supported_thinking_level() {
    let key = key();
    for (model, thinking) in [
        (
            "gemini-4-carbon",
            r#","generationConfig":{"thinkingConfig":{"thinkingLevel":"low"}}"#,
        ),
        ("gemini-2.5-pro", ""),
    ] {
        let entry = entry(AsrProviderKind::Gemini, model);
        let mut client = new_client(&entry, Some(key.path()), Some("テスト")).unwrap();
        assert_eq!(client.concurrency, 4);
        let (origin, handle) = mock(
            200,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"答え"}]}}]}"#,
            Duration::ZERO,
        );
        redirect(&mut client, &origin);
        let response = transcribe(&client, BUDGET).unwrap();
        assert_eq!(response["document"]["windows"][0]["text"], "答え");
        let (head, body) = split_request(handle.join().unwrap());
        assert!(head.starts_with(&format!("POST /v1beta/models/{model}:generateContent ")));
        assert!(head.contains("x-goog-api-key: mock-key"));
        assert_eq!(
            body,
            format!(
                r#"{{"contents":[{{"parts":[{{"text":"テスト"}},{{"inlineData":{{"mimeType":"audio/wav","data":"{}"}}}}]}}]{thinking}}}"#,
                STANDARD.encode(wav())
            )
        );
    }
}

#[test]
fn gemini_replies_are_classified() {
    let key = key();
    let entry = entry(AsrProviderKind::Gemini, "gemini-4-carbon");
    let reply = |status, body| {
        let mut client = new_client(&entry, Some(key.path()), None).unwrap();
        let (origin, handle) = mock(status, body, Duration::ZERO);
        redirect(&mut client, &origin);
        let reply = transcribe(&client, BUDGET);
        handle.join().unwrap();
        reply
    };
    for body in [
        r#"{"candidates":[{"finishReason":"STOP"}]}"#,
        r#"{"candidates":[{"finishReason":"STOP","content":{}}]}"#,
        r#"{"candidates":[{"finishReason":"STOP","content":{"parts":null}}]}"#,
        r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[]}}]}"#,
        r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"thought":true,"text":"silence"}]}}]}"#,
    ] {
        let envelope = reply(200, body).unwrap();
        assert_eq!(envelope["document"]["windows"][0]["text"], "", "{body}");
    }
    for (status, body, kind) in [
        (
            200,
            r#"{"candidates":[{"finishReason":"STOP","content":"bad"}]}"#,
            REQUEST_ERROR,
        ),
        (
            200,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":"bad"}}]}"#,
            REQUEST_ERROR,
        ),
        (
            200,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"inlineData":{}}]}}]}"#,
            REQUEST_ERROR,
        ),
        (
            200,
            r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"thought":false}]}}]}"#,
            REQUEST_ERROR,
        ),
        (
            200,
            r#"{"candidates":[{"finishReason":"MAX_TOKENS"}]}"#,
            REQUEST_ERROR,
        ),
        (
            200,
            r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#,
            REJECTED,
        ),
        (
            200,
            r#"{"candidates":[{"finishReason":"SAFETY"}]}"#,
            REJECTED,
        ),
        (
            400,
            r#"{"error":{"code":400,"details":[{"reason":"API_KEY_INVALID"}]}}"#,
            AUTH_ERROR,
        ),
    ] {
        assert_eq!(reply(status, body).unwrap_err().kind, kind, "{body}");
    }
}

#[test]
fn unusable_key_files_are_configuration_errors() {
    let entry = entry(AsrProviderKind::Openai, "gpt-transcribe");
    let missing = tempfile::tempdir().unwrap().path().join("missing.key");
    let client = new_client(&entry, Some(&missing), None).unwrap();
    let error = transcribe(&client, BUDGET).unwrap_err();
    assert_eq!(error.kind, CONFIG_ERROR);
    assert_eq!(
        error.message,
        "cloud ASR API key file is missing or unreadable"
    );
}

#[test]
fn terminal_errors_timeout_and_retry_budget() {
    for (status, body, wait, kind) in [
        (302, "{}", 0, "RuntimeError"),
        (401, "{}", 0, AUTH_ERROR),
        (403, "{}", 0, AUTH_ERROR),
        (400, "{}", 0, REQUEST_ERROR),
        (404, "{}", 0, REQUEST_ERROR),
        (200, "{}", 0, REQUEST_ERROR),
        (200, r#"{"refusal":"policy"}"#, 0, REJECTED),
        (
            200,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            0,
            REJECTED,
        ),
        (200, r#"{"error":{"code":"other"}}"#, 0, REQUEST_ERROR),
        (
            429,
            r#"{"error":{"code":"insufficient_quota"}}"#,
            0,
            REJECTED,
        ),
        (503, "{}", 0, UNAVAILABLE),
        (200, r#"{"text":"late"}"#, 400, UNAVAILABLE),
    ] {
        let (base, handle) = mock(status, body, Duration::from_millis(wait));
        let err = transcribe(&compatible(&base).unwrap(), Duration::from_millis(200)).unwrap_err();
        assert_eq!(err.kind, kind, "status={status} body={body}");
        handle.join().unwrap();
    }
}

#[test]
fn timeouts_and_gateway_failures_are_retried() {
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

fn request_once(raw_response: Vec<u8>) -> Result<Reply> {
    let (origin, handle) = serve(raw_response, Duration::ZERO);
    let client = compatible(&origin)?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let reply = runtime.block_on(async {
        let http = reqwest::Client::builder()
            .no_proxy()
            .build()
            .map_err(|_| invalid())?;
        client.request(&http, None, &wav()).await
    });
    let _ = handle.join();
    reply
}

#[test]
fn status_classification_survives_oversized_and_truncated_bodies() {
    let oversized = "x".repeat(LIMIT + 1024);
    assert!(matches!(
        request_once(response(503, "", &oversized)),
        Ok(Reply::Retry(_))
    ));
    assert!(matches!(
        request_once(response(429, "Retry-After: 5\r\n", &oversized)),
        Ok(Reply::Retry(delay)) if delay == Duration::from_secs(5)
    ));
    let truncated = |status| {
        format!(
            "HTTP/1.1 {status} Mock\r\nContent-Length: 4096\r\nConnection: close\r\n\r\n{{\"err\":"
        )
        .into_bytes()
    };
    for (raw_response, kind) in [
        (response(401, "", &oversized), AUTH_ERROR),
        (response(403, "", &oversized), AUTH_ERROR),
        (truncated(401), AUTH_ERROR),
        (truncated(403), AUTH_ERROR),
        (response(200, "", &oversized), REQUEST_ERROR),
        (truncated(200), UNAVAILABLE),
    ] {
        let error = request_once(raw_response).err().unwrap();
        assert_eq!(error.kind, kind);
    }
}

#[test]
fn refused_connection_allows_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let client = compatible(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
    drop(listener);
    assert_eq!(
        transcribe(&client, Duration::from_secs(2))
            .unwrap_err()
            .kind,
        UNAVAILABLE
    );
}

#[test]
fn tls_failure_does_not_allow_fallback() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("https://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        let mut hello = [0; 5];
        socket.read_exact(&mut hello).unwrap();
        assert_eq!(hello[0], 22);
        let _ = socket.write_all(b"HTTP/1.1 400 Bad Request\r\n\r\n");
        let _ = socket.shutdown(std::net::Shutdown::Write);
        let _ = std::io::copy(&mut socket, &mut std::io::sink());
    });
    let error = transcribe(&compatible(&base).unwrap(), BUDGET).unwrap_err();
    assert_eq!(error.message, "ASR TLS validation failed");
    assert_ne!(error.kind, UNAVAILABLE);
    server.join().unwrap();
}

#[test]
fn retry_after_beyond_budget_falls_back_without_waiting() {
    let (base, handle) = mock(503, "{}", Duration::ZERO);
    let started = std::time::Instant::now();
    let error = transcribe(&compatible(&base).unwrap(), Duration::from_secs(2)).unwrap_err();
    assert_eq!(error.kind, UNAVAILABLE);
    assert!(started.elapsed() < Duration::from_millis(1500));
    handle.join().unwrap();
}

#[test]
fn entries_the_provider_cannot_serve_are_rejected() {
    let key = key();
    let openai = entry(AsrProviderKind::Openai, "gpt-transcribe");
    let gemini = entry(AsrProviderKind::Gemini, "gemini-2.5-pro");
    let thinking = AsrProviderEntry {
        thinking_level: Some("low".into()),
        ..gemini.clone()
    };
    for (entry, key) in [
        (openai, None),
        (entry(AsrProviderKind::Openai, "-invalid"), Some(key.path())),
        (entry(AsrProviderKind::OpenaiCompatible, "whisper"), None),
        (gemini, None),
        (thinking, Some(key.path())),
        (
            entry(AsrProviderKind::Gemini, "gemini?bad"),
            Some(key.path()),
        ),
    ] {
        assert!(new_client(&entry, key, None).is_err(), "{entry:?}");
    }
}

#[test]
fn launch_rejects_options_the_provider_does_not_use() {
    let key = key();
    for launch in [
        json!({"asr_provider":"openai","asr_model":"gpt-transcribe","api_key_file":key.path(),"base_url":"https://example.org"}),
        json!({"asr_provider":"openai","asr_model":"gpt-transcribe","api_key_file":"openai.key"}),
        json!({"asr_provider":"openai-compatible","asr_model":"whisper","base_url":"https://example.org","api_key":"x"}),
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path(),"thinking_levle":"high"}),
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path(),"gemini_cli":"/usr/bin/true"}),
    ] {
        assert!(Client::new(&launch, None).is_err(), "{launch}");
    }
}

#[test]
fn clients_for_one_route_share_the_request_limit() {
    let base = "http://127.0.0.1:9/shared-limit";
    let (first, second) = (compatible(base).unwrap(), compatible(base).unwrap());
    let permit = first.requests.try_acquire().unwrap();
    assert!(second.requests.try_acquire().is_err());
    drop(permit);
    assert!(second.requests.try_acquire().is_ok());
}
