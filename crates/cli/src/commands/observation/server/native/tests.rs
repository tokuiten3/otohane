use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
};

#[test]
fn native_final_asr_falls_back_and_reuses_only_matching_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("voice.wav");
    let mut bytes = otohane_audio::output::wav::pcm24_wave_header(4800, 48000, 2).unwrap();
    bytes.resize(bytes.len() + 4800 * 6, 0);
    fs::write(&wav, &bytes).unwrap();
    let hash = digest(&bytes).unwrap();
    let ffmpeg = env::split_paths(&env::var_os("PATH").unwrap())
        .map(|p| p.join("ffmpeg"))
        .find(|p| p.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let mock = std::thread::spawn(move || {
        for status in [401, 200] {
            let (mut stream, _) = listener.accept().unwrap();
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
            let mut body = vec![0; size.unwrap()];
            reader.read_exact(&mut body).unwrap();
            assert!(body.windows(4).any(|s| s == b"RIFF"));
            let response = r#"{"text":"test"}"#;
            write!(stream,"HTTP/1.1 {status} Mock\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",response.len()).unwrap();
        }
    });
    let entries = ["first", "second"]
        .into_iter()
        .map(|model| Route {
            client: Client::new(
                &json!({"asr_provider":"openai-compatible","asr_model":model,"base_url":url}),
                None,
            )
            .unwrap(),
            runtime: None,
        })
        .collect();
    let runtime = final_runtime(Routes {
        entries,
        ffmpeg: Some(ffmpeg),
        cache: dir.path().to_owned(),
    });
    let mut envelope = (runtime.transcribe)(&wav, hash, 48000, 4800, None).unwrap();
    mock.join().unwrap();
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
    envelope["prepared_pcm_sha256"] = json!("0".repeat(64));
    assert!((runtime.transcribe)(&wav, hash, 48000, 4800, Some(&envelope)).is_err());
}
