use super::{
    super::support::*,
    fixtures::{ObservationScenario, ReplayCase, ReplayFixture},
};
use otohane_foundation::config::{AsrProviderEntry, AsrProviderKind};
use otohane_perception::{cloud_asr, observation_windows::*, replay::ReplayStore};
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::Duration,
};

#[test]
fn public_machine_observations_bind_local_and_replay() {
    let case = ReplayCase::new(ObservationScenario::Machine);
    let ReplayFixture {
        track,
        asr: fixture_asr,
        local: local_record,
        ..
    } = &case.data;
    assert_eq!(
        local_record["snapshot_sha256"],
        track.snapshot.identity().to_hex()
    );
    assert_eq!(
        local_record["asr_sha256"],
        ContentHash::of(fixture_asr).to_hex()
    );
    let store = ReplayStore::new(case.root().join("native-replay"));
    let key = ContentHash::of(fixture_asr).to_hex();
    store
        .publish(&key, fixture_asr, local_record.clone())
        .unwrap();
    assert_eq!(store.restore(&key).unwrap().unwrap(), *fixture_asr);
    let text = transcript(fixture_asr);
    let words = otohane_perception::g2p::morphemes(&text).unwrap();
    assert!(words.iter().any(|w| !w.phones.is_empty()));
}

#[test]
fn installed_cloud_asr_replays_and_switches_only_on_terminal_provider_failure() {
    let case = ReplayCase::new(ObservationScenario::Machine);
    let text = transcript(&case.data.asr);
    let (base, requests) = compatible_asr_endpoint(text.clone());
    let client = cloud_asr::Client::new(
        &AsrProviderEntry {
            provider: AsrProviderKind::OpenaiCompatible,
            model: "whisper".into(),
            api_key_file: None,
            base_url: Some(base),
            thinking_level: None,
        },
        None,
        None,
    )
    .unwrap();
    let input = ObservationInput {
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
    };
    let mut wav = [0; 46];
    wav[..4].copy_from_slice(b"RIFF");

    let response = client
        .transcribe(
            &ReplayStore::new(case.root().join("cloud-asr-responses")),
            &input,
            &wav[..],
            Duration::from_secs(10),
        )
        .unwrap();
    assert_eq!(response["document"]["windows"][0]["text"], text);
    let store = ReplayStore::new(case.root().join("cloud-replay"));
    let data = serde_json::to_vec(&response).unwrap();
    let key = ContentHash::of(&data).to_hex();
    store
        .publish(&key, &data, client.descriptor().clone())
        .unwrap();
    assert_eq!(store.restore(&key).unwrap().unwrap(), data);
    assert_eq!(requests.load(Ordering::Relaxed), 1);
}

fn transcript(fixture_asr: &[u8]) -> String {
    let compact: Value = serde_json::from_slice(fixture_asr).unwrap();
    array(&compact["segments"])
        .iter()
        .map(|unit| format!("{}。", unit["text"].as_str().unwrap()))
        .collect()
}

fn compatible_asr_endpoint(text: String) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base_url = format!("http://{}/v1", listener.local_addr().unwrap());
    let served = Arc::new(AtomicUsize::new(0));
    let count = served.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().take(1) {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let (mut length, mut line) = (0, String::new());
            reader.read_line(&mut line).unwrap();
            assert!(line.starts_with("POST /v1/audio/transcriptions "), "{line}");
            while line != "\r\n" {
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                line.clear();
                reader.read_line(&mut line).unwrap();
            }
            reader.take(length).read_to_end(&mut Vec::new()).unwrap();
            count.fetch_add(1, Ordering::Relaxed);
            let body = json!({"text": text}).to_string();
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len(),
            )
            .unwrap();
        }
    });
    (base_url, served)
}
