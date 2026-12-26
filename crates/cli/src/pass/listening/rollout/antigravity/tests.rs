use super::*;
use crate::pass::listening::log_check::{verify_log, LogReport, MediaSpec};
use serde_json::json;
use std::io::Write;

const ANSWER: &str = r#"{"pack_sha256":"fixture"}"#;
fn planner(tokens: u64) -> Value {
    json!({"source":"MODEL","type":"PLANNER_RESPONSE","status":"DONE","model":"listener","input_tokens":tokens,"cache_read_tokens":50,"output_tokens":10,"content":ANSWER})
}
fn events() -> Vec<Value> {
    let mut read = planner(100);
    read["tool_calls"] = json!([{"name":"read_file","args":{"Path":"never-open.wav","AudioOptions":{"StartTime":0,"EndTime":11000}}}]);
    vec![
        json!({"source":"SYSTEM","type":"SYSTEM_MESSAGE","status":"DONE","content":"sender=parent priority=normal"}),
        read,
        json!({"source":"MODEL","type":"GENERIC","status":"DONE","content":"Showing 0–10000 ms of 10000 ms.","media":[{"mime_type":"audio/wav","uri":"/brain/11111111-2222-3333-4444-555555555555/media_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa.wav"}]}),
        planner(410),
    ]
}
fn check(mut events: Vec<Value>) -> io::Result<LogReport> {
    let mut file = tempfile::NamedTempFile::new()?;
    for (i, event) in events.iter_mut().enumerate() {
        event
            .as_object_mut()
            .unwrap()
            .entry("step_index")
            .or_insert(json!(i));
        writeln!(file, "{event}")?;
    }
    verify_log(
        file.path(),
        &[MediaSpec {
            id: "reel".into(),
            wav: "absent.wav".into(),
            wav_sha256: "a".repeat(64),
            names: vec![],
            duration_seconds: 10.,
            mp4_duration_seconds: None,
        }],
        0.99,
    )
}
#[test]
fn matches_only_the_hash_and_reuses_session_identity() {
    let report = check(events()).unwrap();
    assert!(report.problems().is_empty());
    assert!(report.covers("reel"));
    assert_eq!(report.waveform_basis, "media_sha256_prefix128");
    assert_eq!(report.final_answer.as_deref(), Some(ANSWER));
    let mut other = events();
    other[0]["content"] = json!("other");
    let other = check(other).unwrap();
    assert_ne!(report.log_sha256, other.log_sha256);
    assert!(report
        .listener_keys()
        .any(|k| k.starts_with("session:") && other.listener_keys().any(|id| id == k)));
    let mut wrong = events();
    let uri = &mut wrong[2]["media"][0]["uri"];
    *uri = json!(uri.as_str().unwrap().replace("aaaa", "bbbb"));
    assert!(!check(wrong).unwrap().covers("reel"));
}
#[test]
fn excludes_parallel_or_unmeasured_audio() {
    let mut batch = events();
    let call = batch[1]["tool_calls"][0].clone();
    batch[1]["tool_calls"].as_array_mut().unwrap().push(call);
    batch.insert(3, batch[2].clone());
    batch[4]["input_tokens"] = json!(900);
    let result = check(batch).unwrap();
    assert_eq!(result.undelivered_views, 2);
    assert!(!result.covers("reel"));
    for key in ["input_tokens", "output_tokens", "cache_read_tokens"] {
        let mut log = events();
        log[3][key] = Value::Null;
        assert_eq!(check(log).unwrap().undelivered_views, 1);
    }
    let mut log = events();
    log[3] = planner(409);
    assert!(!check(log).unwrap().covers("reel"));
    let mut log = events();
    log[2]["content"] = json!("Showing 0–500 ms of 10000 ms.");
    log[1]["tool_calls"][0]["args"]["AudioOptions"]["EndTime"] = json!(500);
    assert_eq!(check(log).unwrap().undelivered_views, 1);
}
#[test]
fn refuses_compaction_compact_unknown_and_missing_steps() {
    let mut log = events();
    log.insert(1, json!({"source":"SYSTEM","type":"CHECKPOINT"}));
    assert!(check(log)
        .unwrap()
        .problems()
        .iter()
        .any(|s| s.contains("compaction_detected")));
    for (key, value, reason) in [
        ("step_index", json!(4), "step_index"),
        ("type", json!("NEW"), "unknown_transcript_event"),
        ("truncated_fields", json!([]), "compact_transcript"),
    ] {
        let mut log = events();
        log[1][key] = value;
        assert!(check(log).unwrap_err().to_string().contains(reason));
    }
    let mut log = events();
    log[1]["tool_calls"][0]["args"] = json!("{}");
    assert!(check(log)
        .unwrap_err()
        .to_string()
        .contains("compact_transcript"));
    let mut log = events();
    log[1]["tool_calls"][0]["args"]["AudioOptions"] = json!("{\"StartTime\":0,\"EndTime\":10000}");
    assert!(check(log)
        .unwrap_err()
        .to_string()
        .contains("compact_transcript"));
    let mut log = events();
    log[1]["tool_calls"][0]["args"]["Path"] = json!("\"never-open.wav\"");
    log[1]["tool_calls"][0]["args"]
        .as_object_mut()
        .unwrap()
        .remove("AudioOptions");
    assert!(check(log)
        .unwrap_err()
        .to_string()
        .contains("compact_transcript"));
}
#[test]
fn validates_window_and_result_count() {
    let mut log = events();
    log[2]["content"] = json!("Showing 0–10000 ms.");
    assert!(check(log.clone())
        .unwrap_err()
        .to_string()
        .contains("unsupported_client_version"));
    log[2]["content"] = json!("Showing 0–10000 ms of 10000 ms. (default window)");
    assert!(check(log.clone()).unwrap().covers("reel"));
    log[2]["content"] = json!("Showing 0–9998 ms of 9998 ms.");
    assert!(!check(log.clone()).unwrap().covers("reel"));
    log[2]["content"] = json!("Showing 1–10000 ms of 10000 ms.");
    assert!(check(log.clone()).is_err());
    log.remove(2);
    assert!(check(log).is_err());
}
#[test]
fn binds_successful_message_before_later_audio() {
    let mut log = events();
    let mut send = planner(100);
    send["tool_calls"] =
        json!([{"name":"send_message","args":{"Recipient":"parent","Message":ANSWER}}]);
    log.insert(1, send);
    log.insert(2,json!({"source":"MODEL","type":"GENERIC","status":"DONE","content":"Message sent to \"parent\"."}));
    log[5]["content"] = json!("done");
    let result = check(log.clone()).unwrap();
    assert_eq!(result.final_answer.as_deref(), Some(ANSWER));
    assert!(!result.covers("reel"));
    log[5]["content"] = json!("{\"pack_sha256\":\"other\"}");
    assert!(check(log.clone()).is_err());
    log[5]["status"] = json!("CANCELED");
    log[2]["status"] = json!("ERROR");
    assert!(check(log).unwrap().final_answer.is_none());
}
