use super::*;
use crate::observation_windows::{
    ObservationPreparation, FILTER_MONO, PREPARATION_SCHEMA, WINDOW_POLICY,
};
use std::{
    io::{BufRead, BufReader, Write},
    net::TcpListener,
    thread,
};

fn mock(status: u16, body: &'static str, wait: Duration) -> (String, thread::JoinHandle<Vec<u8>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}/v1", listener.local_addr().unwrap());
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
        let _ = write!(
            socket,
            "HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        request
    });
    (base, handle)
}

fn compatible(base: &str) -> Result<Client> {
    Client::new(
        &json!({"asr_provider":"openai-compatible","asr_model":"whisper","base_url":base}),
        None,
    )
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
    let input = ObservationInput {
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
    };
    let mut wav = [0; 46];
    wav[..4].copy_from_slice(b"RIFF");
    client.transcribe(responses, &input, &wav[..], budget)
}

fn key() -> tempfile::NamedTempFile {
    let mut file = tempfile::NamedTempFile::new().unwrap();
    writeln!(file, "mock-key").unwrap();
    file
}

#[test]
fn openai_and_compatible_multipart() {
    for (provider, model, expected_lang_field, official) in [
        ("openai", "gpt-transcribe", "name=\"languages[]\"", true),
        ("openai", "gpt-4o-transcribe", "name=\"language\"", true),
        ("openai-compatible", "whisper", "name=\"language\"", false),
    ] {
        let (base, handle) = mock(200, r#"{"text":"音声"}"#, Duration::ZERO);
        let key = key();
        let client = if official {
            let mut client = Client::new(
                &json!({"asr_provider":provider,"asr_model":model,"api_key_file":key.path()}),
                None,
            )
            .unwrap();
            assert_eq!(client.concurrency, 6);
            client.endpoint = format!("{base}/audio/transcriptions");
            client
        } else {
            compatible(&base).unwrap()
        };
        let envelope = transcribe(&client, Duration::from_secs(5)).unwrap();
        assert_eq!(envelope["document"]["windows"][0]["text"], "音声");
        crate::asr_alignment::RawTranscript::from_document(envelope["document"].clone()).unwrap();
        let request = String::from_utf8(handle.join().unwrap()).unwrap();
        assert!(request.starts_with("POST /v1/audio/transcriptions "));
        assert!(request.contains("filename=\"window.wav\"") && request.contains("RIFF"));
        assert!(request.contains(expected_lang_field), "{model}: {request}");
        assert_eq!(request.contains("Bearer mock-key"), official);
    }
}

#[test]
fn paid_responses_are_sent_once_for_the_same_audio_and_request() {
    let budget = Duration::from_secs(5);
    let directory = tempfile::tempdir().unwrap();
    let responses = ReplayStore::new(directory.path());
    let (base, handle) = mock(200, r#"{"text":"音声"}"#, Duration::ZERO);
    let first = transcribe_with(&compatible(&base).unwrap(), &responses, 'c', budget).unwrap();
    handle.join().unwrap();
    let repeated = transcribe_with(&compatible(&base).unwrap(), &responses, 'c', budget).unwrap();
    assert_eq!(repeated, first);

    let other_model = Client::new(
        &json!({"asr_provider":"openai-compatible","asr_model":"other","base_url":base}),
        None,
    )
    .unwrap();
    for (client, pcm) in [(compatible(&base).unwrap(), 'e'), (other_model, 'c')] {
        let error = transcribe_with(&client, &responses, pcm, budget).unwrap_err();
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
    ] {
        assert!(compatible(base).is_err(), "{base}")
    }
}

#[test]
fn gemini_prompt_is_bound_to_audio_and_cache_identity() {
    let key = key();
    let launch =
        json!({"asr_provider":"gemini","asr_model":"gemini-4-carbon","api_key_file":key.path()});
    let mut client = Client::new(&launch, Some("テスト\r\n")).unwrap();
    assert_eq!(client.concurrency, 4);
    assert_ne!(
        client.descriptor(),
        Client::new(&launch, Some("変更")).unwrap().descriptor()
    );
    assert_eq!(
        client.descriptor()["prompt_sha256"],
        format!("{:x}", Sha256::digest("テスト"))
    );
    let (base, handle) = mock(
        200,
        r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"答え"}]}}]}"#,
        Duration::ZERO,
    );
    client.endpoint = client
        .endpoint
        .replace("https://generativelanguage.googleapis.com", &base);
    let response = transcribe(&client, Duration::from_secs(5)).unwrap();
    assert_eq!(response["document"]["windows"][0]["text"], "答え");
    let request = String::from_utf8(handle.join().unwrap()).unwrap();
    assert!(
        request.contains("gemini-4-carbon:generateContent")
            && request.contains("テスト")
            && request.contains("inlineData")
            && request.contains(r#""thinkingLevel":"low""#)
    );
}

#[test]
fn gemini_2_requests_omit_the_unsupported_thinking_level() {
    let key = key();
    let mut launch =
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path()});
    let mut client = Client::new(&launch, None).unwrap();
    assert!(client.descriptor()["thinking_level"].is_null());
    let (base, handle) = mock(
        400,
        r#"{"error":{"code":400,"details":[{"reason":"API_KEY_INVALID"}]}}"#,
        Duration::ZERO,
    );
    client.endpoint = client
        .endpoint
        .replace("https://generativelanguage.googleapis.com", &base);
    let error = transcribe(&client, Duration::from_secs(5)).unwrap_err();
    assert_eq!(error.kind, AUTH_ERROR);
    let request = String::from_utf8(handle.join().unwrap()).unwrap();
    assert!(!request.contains("thinkingConfig"), "{request}");

    launch["thinking_level"] = json!("low");
    assert!(Client::new(&launch, None).is_err());
}

#[test]
fn gemini_safety_rejection_does_not_fall_back() {
    let key = key();
    let launch =
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path()});
    for body in [
        r#"{"promptFeedback":{"blockReason":"SAFETY"}}"#,
        r#"{"candidates":[{"finishReason":"SAFETY"}]}"#,
    ] {
        let mut client = Client::new(&launch, None).unwrap();
        let (base, handle) = mock(200, body, Duration::ZERO);
        client.endpoint = client
            .endpoint
            .replace("https://generativelanguage.googleapis.com", &base);
        let err = transcribe(&client, Duration::from_secs(5)).unwrap_err();
        assert_eq!(err.kind, REJECTED, "{body}");
        handle.join().unwrap();
    }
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
    let error = transcribe(&compatible(&base).unwrap(), Duration::from_secs(5)).unwrap_err();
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
fn launch_rejects_options_the_provider_does_not_use() {
    let key = key();
    for launch in [
        json!({"asr_provider":"openai","asr_model":"gpt-transcribe","api_key_file":key.path(),"base_url":"https://example.org"}),
        json!({"asr_provider":"openai","asr_model":"gpt-transcribe","api_key_file":"openai.key"}),
        json!({"asr_provider":"openai","asr_model":"-invalid","api_key_file":key.path()}),
        json!({"asr_provider":"openai-compatible","asr_model":"whisper"}),
        json!({"asr_provider":"openai-compatible","asr_model":"whisper","base_url":"https://example.org","api_key":"x"}),
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro"}),
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path(),"thinking_levle":"high"}),
        json!({"asr_provider":"gemini","asr_model":"gemini-2.5-pro","api_key_file":key.path(),"gemini_cli":"/usr/bin/true"}),
        json!({"asr_provider":"gemini","asr_model":"gemini?bad","api_key_file":key.path()}),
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
