use super::support::*;
use std::{ffi::OsStr, fs, path::Path};

use serde_json::{json, Value};

const FRAMES: i64 = 8 * 48_000;

fn setup(root: &Path, script: &str, segments: &[(&str, i64, i64, bool)]) -> std::path::PathBuf {
    let work = root.join("analysis-work");
    fs::create_dir(&work).unwrap();
    synthetic_work(&work, "finished.wav");
    fs::write(work.join("script.txt"), script).unwrap();
    fs::write(root.join("profile.json"), "{}").unwrap();
    write_stereo_frames(&work.join("finished.wav"), FRAMES, |frame| {
        if (48_000..336_000).contains(&frame) {
            120
        } else {
            0
        }
    });
    let sha = file_sha(&work.join("finished.wav"));
    save_json(
        root.join("asr.json"),
        &recorded_asr_frames(sha, FRAMES, recorded_segments(segments)),
    );
    save_json(
        root.join("recording.json"),
        &profile_recording("synthetic", json!({"Tr1": {"asr": "asr.json"}})),
    );
    work
}

fn run(root: &Path, work: &Path, out: &Path) -> Value {
    run_audio(root, work, &work.join("finished.wav"), out, 0)
}

fn run_audio(root: &Path, work: &Path, audio: &Path, out: &Path, code: i32) -> Value {
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap();
    let command = recording_env_command(root.join("recording.json"));
    let args: &[&OsStr] = &cli_args!["--track", "Tr1", "--audio", audio, "--out", out];
    cli_report(command, &home, work, "transcript", args, code)
}

fn listing(dir: &Path) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut entries = fs::read_dir(dir)
        .unwrap()
        .map(|entry| {
            let path = entry.unwrap().path();
            let bytes = fs::read(&path).unwrap_or_default();
            (path, bytes)
        })
        .collect::<Vec<_>>();
    entries.sort();
    entries
}

#[test]
fn transcript_reads_only_the_given_audio_and_the_script() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(root, "おはよう。\n", &[("おはよう", 48_000, 96_000, true)]);
    let delivered = root.join("delivered.wav");
    fs::rename(work.join("finished.wav"), &delivered).unwrap();
    fs::write(
        work.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\n\
         se: {labels: missing-labels.json}\n\
         audio: {edit: missing-edit.wav, processed: missing-processed.wav}\n",
    )
    .unwrap();
    let before = listing(&work);
    let out = root.join("transcript");
    let report = run_audio(root, &work, &delivered, &out, 0);
    assert_eq!(report["status"], "complete");
    let document = load_json(out.join("transcript.json"));
    assert_eq!(
        document["source"]["sha256"],
        otohane_io::snapshot::hash_path(&delivered)
            .unwrap()
            .to_hex()
    );
    assert_eq!(document["rows"][0]["binding"], "matched");
    assert_eq!(listing(&work), before, "the work directory is not written");
    assert_eq!(
        fs::read_dir(&out).unwrap().count(),
        1,
        "only transcript.json is published"
    );
}

#[test]
fn transcript_without_any_timed_dialogue_is_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(root, "おはよう。\n", &[("おはよう", 48_000, 96_000, false)]);
    let out = root.join("transcript");
    let report = run_audio(root, &work, &work.join("finished.wav"), &out, 2);
    assert_eq!(report["status"], "incomplete");
    let document = load_json(out.join("transcript.json"));
    assert_eq!(document["summary"]["timed_rows"], 0);
    assert_eq!(
        document["script_lines"][0]["position_status"],
        "unpositioned"
    );
    assert_eq!(document["unplaced"][0]["reason"], "position_unverified");
}

#[test]
fn transcript_keeps_asr_text_bindings_and_unverified_windows() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(
        root,
        "おはよう。\n[SE: bell]\nこっちに来てね。\n",
        &[
            ("おはよう", 48_000, 96_000, true),
            ("こっちに来てね", 192_000, 240_000, true),
            ("あ、そうだ", 288_000, 336_000, false),
        ],
    );
    let out = root.join("transcript");
    let report = run(root, &work, &out);
    assert_fields(
        &report,
        json!({"stage": "transcript", "status": "complete"}),
    );
    let path = out.join("transcript.json");
    assert_eq!(report["tracks"][0]["artifacts"][0], path.to_str().unwrap());
    let document = load_json(&path);
    assert_eq!(document["schema"], "otohane.transcript.v1");
    assert_eq!(document["source"]["sample_rate"], i64::from(RATE));
    assert_eq!(document["source"]["frames"], FRAMES);
    assert_eq!(
        document["source"]["sha256"],
        otohane_io::snapshot::hash_path(&work.join("finished.wav"))
            .unwrap()
            .to_hex()
    );
    assert_eq!(document["provenance"]["alignment_mode"], "coarse_only");
    assert_fields(
        &document["summary"],
        json!({"timed_rows": 2, "matched_rows": 2}),
    );

    let rows = array(&document["rows"]);
    assert_fields(
        &rows[0],
        json!({"text": "おはよう", "frames": [48_000, 96_000], "binding": "matched"}),
    );
    assert_fields(
        &rows[1],
        json!({"text": "こっちに来てね", "frames": [192_000, 240_000]}),
    );
    let line_number = |row: &Value| -> Option<i64> {
        let id = row["line_id"].as_str()?;
        document["script_lines"]
            .as_array()?
            .iter()
            .find(|line| line["line_id"] == id)
            .and_then(|line| line["line_number"].as_i64())
    };
    assert_eq!(line_number(&rows[0]), Some(1));
    assert_eq!(line_number(&rows[1]), Some(3));

    let lines = array(&document["script_lines"]);
    assert_eq!(
        lines.len(),
        2,
        "SE and other non-dialogue lines are not timed"
    );
    assert!(lines.iter().all(|line| array(&line["readings"]).len() == 1));
    let unplaced = array(&document["unplaced"]);
    assert_eq!(unplaced.len(), 1);
    assert_fields(
        &unplaced[0],
        json!({"text": "あ、そうだ", "reason": "position_unverified", "asr_index": 2, "window_frames": [288_000, 336_000]}),
    );
}

#[test]
fn split_read_keeps_the_pause_inside_one_script_line() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(
        root,
        "こっちに来てね。\n",
        &[
            ("こっちに", 48_000, 96_000, true),
            ("来てね", 192_000, 240_000, true),
        ],
    );
    let out = root.join("transcript");
    run(root, &work, &out);
    let document = load_json(out.join("transcript.json"));
    let rows = array(&document["rows"]);
    assert_eq!(rows.len(), 2);
    assert_fields(
        &rows[0],
        json!({"text": "こっちに", "frames": [48_000, 96_000]}),
    );
    assert_fields(
        &rows[1],
        json!({"text": "来てね", "frames": [192_000, 240_000]}),
    );
    assert!(!rows
        .iter()
        .any(|row| row["frames"] == json!([48_000, 240_000])));
}

#[test]
fn repeated_script_text_keeps_distinct_line_ids() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(
        root,
        "同じ台詞。\n同じ台詞。\n",
        &[
            ("同じ台詞", 48_000, 96_000, true),
            ("同じ台詞", 192_000, 240_000, true),
        ],
    );
    let out = root.join("transcript");
    run(root, &work, &out);
    let document = load_json(out.join("transcript.json"));
    let lines = array(&document["script_lines"]);
    assert_eq!(lines.len(), 2);
    let ids = lines
        .iter()
        .map(|line| line["line_id"].as_str().unwrap().to_owned())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(ids.len(), 2);
    assert_eq!(lines[0]["line_number"], 1);
    assert_eq!(lines[1]["line_number"], 2);
}

#[test]
fn transcript_publication_is_idempotent_and_keeps_existing_bytes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(root, "おはよう。\n", &[("おはよう", 48_000, 96_000, true)]);
    let out = root.join("transcript");
    let first_path = run(root, &work, &out)["tracks"][0]["artifacts"][0]
        .as_str()
        .unwrap()
        .to_owned();
    let first = fs::read(first_path).unwrap();
    let second = run(root, &work, &out);
    assert_eq!(second["status"], "complete");
    assert_eq!(fs::read(out.join("transcript.json")).unwrap(), first);

    fs::write(out.join("transcript.json"), b"not a transcript").unwrap();
    run_audio(root, &work, &work.join("finished.wav"), &out, 4);
    assert_eq!(
        fs::read(out.join("transcript.json")).unwrap(),
        b"not a transcript"
    );
}

#[test]
fn transcript_refuses_a_replaced_audio_file() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = setup(root, "おはよう。\n", &[("おはよう", 48_000, 96_000, true)]);
    let out = root.join("transcript");
    run(root, &work, &out);
    let before = fs::read(out.join("transcript.json")).unwrap();

    let replaced = work.join("replaced.wav");
    write_stereo_frames(&replaced, FRAMES, |frame| {
        if (48_000..96_000).contains(&frame) {
            400
        } else {
            0
        }
    });
    run_audio(root, &work, &replaced, &out, 4);
    assert_eq!(fs::read(out.join("transcript.json")).unwrap(), before);
}
