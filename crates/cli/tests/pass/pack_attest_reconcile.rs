use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use crate::support::{
    delivered, file_sha, pcm16, read_json as read, recorded_segments, recorded_tracks,
    recording_command, returned_wav, write_frames, write_json as write, Rollout, View, RATE,
};
use otohane_plan::snapshot::ContentHash;
use serde_json::{json, Value};

fn write_stereo_f32_wav(path: &Path, rate: u32, samples: &[f32]) {
    let frames = (samples.len() / 2) as i64;
    let mut bytes = otohane_audio::output::wav::float_wave_header(2, rate, frames).unwrap();
    for &s in samples {
        bytes.extend(s.to_le_bytes());
    }
    fs::write(path, bytes).unwrap();
}

fn synthetic_sealed_build(
    parent: &Path,
    build_id: &str,
    mix_samples: &[f32],
    script_text: &str,
    se_placements: Value,
) -> std::path::PathBuf {
    let dir = parent.join(build_id);
    fs::create_dir_all(&dir).unwrap();
    let mix_path = dir.join("mix.wav");
    write_stereo_f32_wav(&mix_path, RATE, mix_samples);
    let mix_sha = file_sha(&mix_path);
    let program_frames = (mix_samples.len() / 2) as i64;
    let timeline_doc = json!({
        "program_frames": program_frames,
        "items": [{
            "kind": "voice",
            "id": "seg-1",
            "program": [0, program_frames],
            "source": [0, program_frames]
        }],
        "seams": [],
        "se": se_placements,
    });
    let timeline_bytes = serde_json::to_vec_pretty(&timeline_doc).unwrap();
    fs::write(dir.join("timeline.json"), &timeline_bytes).unwrap();
    let timeline_sha = ContentHash::of(&timeline_bytes).to_hex();
    fs::write(dir.join("script.txt"), script_text).unwrap();
    let placements_doc = json!({
        "schema": "otohane.se-placements.v2",
        "timeline_sha256": timeline_sha,
        "placements": timeline_doc["se"],
        "stops": [],
    });
    write(dir.join("se-placements.json"), &placements_doc);
    let report = json!({
        "build_id": build_id,
        "snapshot_sha256": "11".repeat(32),
        "analysis_id": "22".repeat(32),
        "decisions_sha256": "33".repeat(32),
        "timeline_sha256": timeline_sha,
        "status": "complete",
        "gain": {"median_lufs": -16.0, "common_gain_db": 0.0, "tracks": {}},
        "reasons": [],
        "checks": {
            "se.placement.level.se:1:door": {
                "check_id": "se.placement.level",
                "target": "se:se:1:door",
                "snapshot_sha256": "11".repeat(32),
                "timeline_sha256": timeline_sha,
                "pcm_sha256": "44".repeat(32),
                "method": {},
                "required": true,
                "conditions": {},
                "state": "measured",
                "value": {
                    "eligible_windows": 6,
                    "assessed_windows": 6,
                    "active_windows": 5,
                    "expected_active_windows": 5,
                    "assessed_expected_windows": 5,
                    "buried_windows": 0,
                    "digital_zero": false,
                    "with_voice": {"basis": "median", "windows": 4, "lu": -20.0},
                    "voice_reference_lufs": -16.0,
                    "activity_gate_lufs": -40.0
                },
                "findings": []
            }
        },
        "output_wav_sha256": {"mix": mix_sha},
    });
    let report_bytes = serde_json::to_vec_pretty(&report).unwrap();
    let report_path = dir.join("build-report.json");
    fs::write(&report_path, &report_bytes).unwrap();
    fs::write(
        dir.join("build-report.sha256"),
        ContentHash::of(&report_bytes).to_hex(),
    )
    .unwrap();
    report_path
}

fn stereo_tone(frames: usize, freq: f64) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames * 2);
    for i in 0..frames {
        let s = (std::f64::consts::TAU * freq * i as f64 / f64::from(RATE)).sin() as f32 * 0.25;
        out.push(s);
        out.push(s);
    }
    out
}

struct Listening {
    root: tempfile::TempDir,
    report: PathBuf,
    earlier: PathBuf,
    pack_sha256: String,
}

impl Listening {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let original = stereo_tone(RATE as usize * 10, 330.0);
        let mut changed = original.clone();
        for i in RATE as usize * 4..RATE as usize * 5 {
            let seconds = i as f64 / f64::from(RATE);
            let sample = (std::f64::consts::TAU * 660.0 * seconds).sin() as f32 * 0.35;
            changed[i * 2..i * 2 + 2].fill(sample);
        }
        let build = |name: &str, id: &str, samples: &[f32]| {
            synthetic_sealed_build(
                &root.path().join(name),
                &id.repeat(32),
                samples,
                "最初の台詞です\nドアが開きます\n最後の台詞です\n",
                json!([{
                    "id": "se:1:door", "asset_id": "door-asset", "program": [RATE * 4, RATE * 5],
                    "playback": "once", "gain_db": -6.0, "fade_in_frames": 0, "fade_out_frames": 480
                }]),
            )
        };
        let earlier = build("build-v1", "aa", &original);
        let report = build("build-v2", "bb", &changed);
        let mut case = Self {
            root,
            report,
            earlier,
            pack_sha256: String::new(),
        };
        let packed = case.pack(&["--section-sec", "6", "--overlap-sec", "2"], "mix-pack");
        assert_eq!(packed["sections"], 2);
        case.pack_sha256 = packed["pack_sha256"].as_str().unwrap().into();
        case
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn run(&self, args: &[&str]) -> (bool, Value) {
        let out = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .current_dir(self.root.path())
            .env("HOME", self.root.path())
            .env("OTOHANE_HOME", self.path(".otohane"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        (out.status.success(), report)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (success, report) = self.run(args);
        assert!(success, "{report}");
        report
    }

    fn refused(&self, args: &[&str], reason: &str) {
        let (success, report) = self.run(args);
        assert!(!success, "{report}");
        let error = report["error"].as_str().unwrap();
        assert!(error.contains(reason), "expected {reason}: {error}");
    }

    fn pack(&self, extra: &[&str], out: &str) -> Value {
        let mut args = vec![
            "pack",
            "mix",
            "--build-report",
            self.report.to_str().unwrap(),
        ];
        args.extend(extra);
        args.extend(["--out", out]);
        self.ok(&args)
    }

    fn answer(&self) -> Value {
        json!({
            "pack_sha256": self.pack_sha256,
            "sections": [
                {"section_id": "section-001", "status": "findings", "findings": [
                    {"time_seconds": 4.5, "category": "se", "severity": "mid", "detail": "ドア音が小さい"}
                ]},
                {"section_id": "section-002", "status": "pass", "findings": []}
            ]
        })
    }

    fn heard(&self) -> Rollout {
        let pack = read(self.path("mix-pack/pack.json"));
        let mut log = Rollout::new("session-1", "listener-a");
        for section in pack["sections"].as_array().unwrap() {
            let name = section["wav"].as_str().unwrap();
            log.metadata(name, section["duration_seconds"].as_f64().unwrap());
            let media = self.path("mix-pack").join(name);
            let [first, second] = [[0.0, 4.0], [3.0, 6.0]].map(|window| View {
                name,
                window,
                wav: returned_wav(&media, window),
            });
            log.rate_limited(name, [0.0, 4.0]);
            log.views(&[first, second]);
            log.listen(name, &media, &[[1.0, 3.0]]);
        }
        log
    }

    fn save_log(&self, name: &str, edit: impl FnOnce(&mut Rollout)) {
        let mut log = self.heard();
        edit(&mut log);
        log.save(self.path(name));
    }

    fn attest<'a>(&self, log: &'a str, out: &'a str) -> [&'a str; 7] {
        ["attest", "--pack", "mix-pack", "--log", log, "--out", out]
    }
}

#[test]
fn a_two_layer_rollout_verifies_the_mix_and_reconcile_maps_its_findings() {
    let case = Listening::new();
    let pack = read(case.path("mix-pack/pack.json"));
    for (index, range) in [[0, RATE * 6], [RATE * 4, RATE * 10]].iter().enumerate() {
        assert_eq!(pack["sections"][index]["program_range"], json!(range));
    }
    assert!(pack["sections"][0]["script_excerpt"].is_string());

    case.save_log("ok.jsonl", |log| {
        log.answer(&format!("```json\n{}\n```", case.answer()));
    });
    let attested = case.ok(&case.attest("ok.jsonl", "attestation.json"));
    assert_eq!(attested["authority"], "log_verified");
    assert_eq!(attested["models"], json!(["listener-a"]));
    let [log] = attested["verification"]["logs"]
        .as_array()
        .unwrap()
        .as_slice()
    else {
        panic!("{attested}");
    };
    assert_eq!(log["compaction_count"], 0);
    assert_eq!(log["rate_limited_calls"], 2);
    assert!(log["ncc_min"].as_f64().unwrap() > 0.99, "{log}");
    for media in log["media"].as_array().unwrap() {
        assert_eq!(media["coverage_ratio"], 1.0);
        assert_eq!(media["chunks_verified"], 3);
    }

    let report = case.report.to_str().unwrap();
    let reconcile = |findings: &[&str]| {
        let mut args = vec!["reconcile", "--build-report", report];
        for path in findings {
            args.extend(["--findings", path]);
        }
        args.extend(["--out", "reconcile.json"]);
        case.ok(&args)
    };
    let reconciled = reconcile(&["attestation.json", "attestation.json"]);
    assert_eq!(reconciled["complete"], true);
    let finding = &reconciled["findings"][0];
    assert_eq!(finding["mapping_status"], "mapped");
    assert_eq!(finding["matching_runs"], 1);
    assert_eq!(finding["bucket"], "mechanical_check_required");
    let se = &finding["se_reconciliation"];
    assert_eq!(se["status"], "placement_signal_observed");
    assert_eq!(se["candidates"][0]["placement_id"], "se:1:door");
    assert_eq!(
        se["candidates"][0]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        [
            "placement_id",
            "asset_id",
            "program",
            "distance_frames",
            "playback",
            "measurement",
            "qc_findings",
        ]
    );
    assert!(!finding["timeline_hits"].as_array().unwrap().is_empty());

    let earlier = case.earlier.to_str().unwrap();
    case.refused(
        &[
            "reconcile",
            "--build-report",
            earlier,
            "--findings",
            "attestation.json",
        ],
        "another build",
    );
    let mut forged = read(case.path("attestation.json"));
    forged["findings"][0]["detail"] = json!("別の指摘");
    write(case.path("attestation.forged.json"), &forged);
    fs::rename(
        case.path("attestation.receipts"),
        case.path("attestation.forged.receipts"),
    )
    .unwrap();
    for name in ["attestation.forged.json", "attestation.json"] {
        let (success, refused) =
            case.run(&["reconcile", "--build-report", report, "--findings", name]);
        assert!(!success, "{refused}");
    }
}

#[test]
fn a_rollout_that_does_not_prove_the_whole_answer_is_refused() {
    let case = Listening::new();
    let answer = case.answer().to_string();
    let silence = pcm16(&vec![0; 72_000]);
    type Edit<'a> = Box<dyn Fn(&mut Rollout) + 'a>;
    let cases: Vec<(&str, Edit)> = vec![
        (
            "compaction",
            Box::new(|log| {
                log.compacted();
                log.answer(&answer);
            }),
        ),
        ("missing_final_answer", Box::new(|_| {})),
        (
            "unbound_answer",
            Box::new(|log| log.answer(&answer.replace(&case.pack_sha256, &"0".repeat(64)))),
        ),
        (
            "unbound_answer",
            Box::new(|log| log.answer("part1 | 0:04.5 | se | mid | ドア音が小さい")),
        ),
        (
            "audio_count_mismatch",
            Box::new(|log| {
                log.edit_outputs(|parts| {
                    if parts.len() == 3 {
                        parts.pop();
                    }
                });
                log.answer(&answer);
            }),
        ),
        (
            "audio_binding_mismatch",
            Box::new(|log| {
                log.edit_outputs(|parts| {
                    if parts.len() == 3 {
                        parts[2] = parts[1].clone();
                    }
                });
                log.answer(&answer);
            }),
        ),
        (
            "audio_binding_mismatch",
            Box::new(|log| {
                log.edit_outputs(|parts| {
                    if parts.len() == 3 {
                        parts[2] = delivered(&silence);
                    }
                });
                log.answer(&answer);
            }),
        ),
        (
            "no_verified_audio",
            Box::new(|log| {
                log.edit_outputs(|parts| parts.truncate(1));
                log.answer(&answer);
            }),
        ),
    ];
    for (reason, edit) in cases {
        case.save_log("bad.jsonl", edit);
        case.refused(&case.attest("bad.jsonl", "bad.json"), reason);
        assert!(!case.path("bad.json").exists());
        assert!(!case.path("bad.receipts").exists());
    }

    let name = read(case.path("mix-pack/pack.json"))["sections"][0]["wav"]
        .as_str()
        .unwrap()
        .to_owned();
    let media = case.path("mix-pack").join(&name);
    for (windows, wav, reason) in [
        (
            [0.0, 5.0],
            returned_wav(&media, [0.0, 5.0]),
            "incomplete_coverage",
        ),
        ([0.0, 6.0], pcm16(&vec![0; 144_000]), "rejected_chunks"),
        (
            [0.0, 6.0],
            returned_wav(&case.report.with_file_name("mix.wav"), [4.0, 10.0]),
            "rejected_chunks",
        ),
    ] {
        let mut log = Rollout::new("session-2", "listener-a");
        log.metadata(&name, 6.0);
        log.views(&[View {
            name: &name,
            window: windows,
            wav,
        }]);
        log.answer(&answer);
        log.save(case.path("bad.jsonl"));
        case.refused(&case.attest("bad.jsonl", "bad.json"), reason);
    }
}

#[test]
fn verdicts_must_be_the_answer_recorded_in_the_supplied_log() {
    let case = Listening::new();
    case.save_log("ok.jsonl", |log| log.answer(&case.answer().to_string()));
    let mut args = case.attest("ok.jsonl", "attestation.json").to_vec();
    args.extend(["--verdicts", "verdicts.json"]);
    let mut altered = case.answer();
    altered["sections"][0] = json!({"section_id":"section-001","status":"pass","findings":[]});
    write(case.path("verdicts.json"), &altered);
    case.refused(&args, "not the final answer");
    let mut renamed = case.answer();
    renamed["model"] = json!("listener-b");
    write(case.path("verdicts.json"), &renamed);
    case.refused(&args, "differs from the model");
    write(case.path("verdicts.json"), &case.answer());
    assert_eq!(case.ok(&args)["authority"], "log_verified");

    let mut contradictory = case.answer();
    contradictory["sections"][0]["status"] = json!("pass");
    write(case.path("verdicts.json"), &contradictory);
    let by_hand = [
        "attest",
        "--pack",
        "mix-pack",
        "--verdicts",
        "verdicts.json",
        "--out",
        "x.json",
    ];
    case.refused(&by_hand, "pass must have no findings");
    let mut unknown = case.answer();
    unknown["sections"][1]["status"] = json!("unknown");
    write(case.path("verdicts.json"), &unknown);
    let recorded = case.ok(&by_hand);
    assert_eq!(recorded["authority"], "attested");
    assert_eq!(recorded["unknown_sections"], json!(["section-002"]));
    let (success, reconciled) = case.run(&[
        "reconcile",
        "--build-report",
        case.report.to_str().unwrap(),
        "--findings",
        "x.json",
    ]);
    assert!(!success, "{reconciled}");
    assert_eq!(reconciled["complete"], false);
    assert_eq!(
        reconciled["incomplete_sections"],
        json!([{"run": 1, "section_id": "section-002"}])
    );
}

fn quiet_gap(case: &Listening, detail: &str) -> Value {
    json!({
        "pack_sha256": case.pack_sha256,
        "sections": [
            {"section_id": "section-001", "status": "findings", "findings": [
                {"time_seconds": 1.5, "category": "gap", "severity": "mid", "detail": detail}
            ]},
            {"section_id": "section-002", "status": "pass", "findings": []}
        ]
    })
}

fn listened(case: &Listening, session: &str, answer: &Value) -> String {
    let pack = read(case.path("mix-pack/pack.json"));
    let mut log = Rollout::new(session, session);
    for section in pack["sections"].as_array().unwrap() {
        let name = section["wav"].as_str().unwrap();
        let seconds = section["duration_seconds"].as_f64().unwrap();
        log.metadata(name, seconds);
        log.listen(name, &case.path("mix-pack").join(name), &[[0.0, seconds]]);
    }
    log.answer(&answer.to_string());
    let path = format!("{session}.jsonl");
    log.save(case.path(&path));
    let out = format!("{session}.json");
    case.ok(&case.attest(&path, &out));
    out
}

fn reconcile(case: &Listening, extra: &[&str], findings: &[&str]) -> (bool, Value) {
    let mut args = vec!["reconcile", "--build-report", case.report.to_str().unwrap()];
    args.extend(extra);
    for path in findings {
        args.extend(["--findings", path]);
    }
    case.run(&args)
}

#[test]
fn only_independently_proven_reviews_vote_for_a_consensus() {
    let case = Listening::new();
    let answer = quiet_gap(&case, "間が 長い");
    let first = listened(&case, "listener-a", &answer);
    let votes = |findings: &[&str]| {
        let (success, report) = reconcile(&case, &[], findings);
        assert!(success, "{report}");
        report
    };

    write(case.path("verdicts.json"), &answer);
    let claimed = |out: &str, extra: &[&str]| {
        let mut args = vec![
            "attest",
            "--pack",
            "mix-pack",
            "--verdicts",
            "verdicts.json",
        ];
        args.extend(extra);
        args.extend(["--out", out]);
        case.ok(&args);
    };
    claimed("claimed.json", &[]);
    write(
        case.path("generic.json"),
        &json!({"model": "listener-z", "findings": [{
            "time_seconds": 1.5, "category": "gap", "severity": "mid", "detail": "間が長い"
        }]}),
    );
    fs::write(
        case.path("notes.txt"),
        "part1 | 0:01.5 | gap | mid | 間が長い\n\n",
    )
    .unwrap();
    let references = ["claimed.json", "generic.json", "notes.txt"];
    let (unproven_ok, unproven) = reconcile(&case, &[], &references);
    assert!(!unproven_ok, "{unproven}");
    assert_eq!(unproven["runs"], 0);
    assert_eq!(unproven["reference_inputs"], 3);
    assert_eq!(unproven["independent_models"], 0);
    assert_eq!(unproven["complete"], false);
    assert_eq!(unproven["uncovered_ranges"], json!([[0, RATE * 10]]));
    for finding in unproven["findings"].as_array().unwrap() {
        assert_eq!(finding["independent"], false);
        assert_eq!(finding["matching_runs"], 0);
        assert_eq!(finding["bucket"], "awaiting_consensus");
    }

    let assisted = votes(&[&references[..], &[first.as_str()]].concat());
    assert_eq!(
        (&assisted["runs"], &assisted["complete"]),
        (&json!(1), &json!(true))
    );
    for finding in assisted["findings"].as_array().unwrap() {
        if finding["independent"] == true {
            assert_eq!(finding["matching_runs"], 1);
            assert_eq!(finding["matching_models"], 1);
        } else {
            assert_eq!(finding["matching_runs"], 0);
            assert_eq!(finding["matching_models"], 0);
        }
        assert_eq!(finding["bucket"], "awaiting_consensus");
    }

    let mut second_ans = quiet_gap(&case, "少し間延びする");
    second_ans["sections"][0]["findings"][0]["time_seconds"] = json!(3.3);
    let disjoint = listened(&case, "listener-d", &second_ans);
    write(
        case.path("bridge.json"),
        &json!({"model": "listener-z", "findings": [{
            "time_seconds": 2.4, "category": "gap", "severity": "mid", "detail": "間が長い"
        }]}),
    );
    let bridged = votes(&[&first, &disjoint, "bridge.json"]);
    for finding in bridged["findings"].as_array().unwrap() {
        assert_ne!(finding["bucket"], "subjective_consensus");
        if finding["independent"] == false {
            assert_eq!(finding["matching_runs"], 0);
            assert_eq!(finding["matching_models"], 0);
        }
    }

    let second = listened(&case, "listener-b", &quiet_gap(&case, "少し間延びする"));
    let agreed = votes(&[&first, &second]);
    assert_eq!(
        (&agreed["runs"], &agreed["independent_models"]),
        (&json!(2), &json!(2))
    );
    for finding in agreed["findings"].as_array().unwrap() {
        assert_eq!(finding["matching_runs"], 2);
        assert_eq!(finding["bucket"], "subjective_consensus");
    }

    claimed("owner-1.json", &["--owner-confirm"]);
    write(case.path("verdicts.json"), &quiet_gap(&case, "別の言い方"));
    claimed("owner-2.json", &["--owner-confirm"]);
    let owned = votes(&["owner-1.json", "owner-2.json"]);
    assert_eq!(
        (&owned["runs"], &owned["independent_models"]),
        (&json!(1), &json!(0))
    );
    assert_eq!(owned["findings"].as_array().unwrap().len(), 2);
    assert_eq!(owned["findings"][0]["bucket"], "awaiting_consensus");
}

#[test]
fn copies_of_one_review_are_one_vote_whatever_their_bytes() {
    let case = Listening::new();
    let original = listened(&case, "listener-a", &quiet_gap(&case, "間が 長い"));
    let copy = |name: &str, edit: &dyn Fn(String) -> String| {
        let log = fs::read_to_string(case.path("listener-a.jsonl")).unwrap();
        let (source, out) = (format!("{name}.jsonl"), format!("{name}.json"));
        fs::write(case.path(&source), edit(log)).unwrap();
        case.ok(&case.attest(&source, &out));
        out
    };
    let respaced = copy("respaced", &|log| log.replace('\n', "\n\n"));
    let renamed = copy("renamed", &|log| {
        log.replace("\"id\":\"listener-a\"", "\"id\":\"other-session\"")
            .replace("間が 長い", "間が  長い")
    });
    let compact = case.path("compact.json");
    let document = read(case.path(&original));
    fs::write(&compact, document.to_string()).unwrap();
    fs::rename(
        case.path("listener-a.receipts"),
        case.path("compact.receipts"),
    )
    .unwrap();
    let (success, report) = reconcile(
        &case,
        &[],
        &["compact.json", "compact.json", &respaced, &renamed],
    );
    assert!(success, "{report}");
    assert_eq!(report["runs"], 1);
    assert_eq!(report["findings"].as_array().unwrap().len(), 1);
    assert_eq!(report["findings"][0]["matching_runs"], 1);
    assert_eq!(report["findings"][0]["bucket"], "awaiting_consensus");

    write(
        case.path("one.json"),
        &json!({"findings": [
            {"time_seconds": 1.5, "category": "gap", "severity": "mid", "detail": "間が長い"}
        ]}),
    );
    fs::write(
        case.path("two.json"),
        "{\"findings\":[{\"detail\":\" 間が 長い \",\"severity\":\"mid\",\"category\":\"gap\",\"time_seconds\":1.5}]}",
    )
    .unwrap();
    let (_, references) = reconcile(&case, &[], &["one.json", "two.json"]);
    assert_eq!(references["reference_inputs"], 1);
    assert_eq!(references["findings"].as_array().unwrap().len(), 1);
}

#[test]
fn a_reconcile_is_complete_only_when_everything_was_heard_and_placed() {
    let case = Listening::new();
    let proven = listened(&case, "listener-a", &quiet_gap(&case, "間が長い"));
    for (line, status) in [
        (
            "part2 | 0:01.0 | cut | high | 語頭欠け",
            "unmapped_findings",
        ),
        (
            "part1 | 9:00.0 | cut | high | 語頭欠け",
            "out_of_range_findings",
        ),
    ] {
        fs::write(case.path("notes.txt"), line).unwrap();
        let (success, report) = reconcile(&case, &[], &[&proven, "notes.txt"]);
        assert!(!success, "{report}");
        assert_eq!(report[status], 1, "{report}");
        assert_eq!(report["complete"], false);
    }
    let (_, alone) = reconcile(&case, &["--pack", "mix-pack"], &[&proven]);
    assert_eq!(alone["complete"], true, "{alone}");

    write(
        case.path("edge-in.json"),
        &json!({"findings": [{
            "section_id": "section-001", "time_seconds": 5.99,
            "category": "gap", "severity": "low", "detail": "端の指摘"
        }]}),
    );
    write(
        case.path("edge-out.json"),
        &json!({"findings": [{
            "section_id": "section-001", "time_seconds": 6.01,
            "category": "gap", "severity": "low", "detail": "端の指摘"
        }]}),
    );
    let (success, edge) = reconcile(
        &case,
        &["--pack", "mix-pack"],
        &[&proven, "edge-in.json", "edge-out.json"],
    );
    assert!(!success, "{edge}");
    assert_eq!(edge["out_of_range_findings"], 1, "{edge}");
    assert_eq!(edge["complete"], false, "{edge}");

    write(
        case.path("bad-section.json"),
        &json!({"findings": [{
            "section_id": "no-such-section", "program_time_seconds": 1.5,
            "category": "gap", "severity": "low", "detail": "未知セクション"
        }]}),
    );
    let (success, bad_sec) = reconcile(
        &case,
        &["--pack", "mix-pack"],
        &[&proven, "bad-section.json"],
    );
    assert!(!success, "{bad_sec}");
    assert_eq!(bad_sec["unmapped_findings"], 1, "{bad_sec}");
    assert_eq!(bad_sec["complete"], false, "{bad_sec}");

    let mut unknown = quiet_gap(&case, "間が長い");
    unknown["sections"][1]["status"] = json!("unknown");
    let partly = listened(&case, "listener-b", &unknown);
    let (_, report) = reconcile(&case, &["--pack", "mix-pack"], &[&partly]);
    assert_eq!(report["complete"], false);
    assert_eq!(report["uncovered_ranges"], json!([[RATE * 6, RATE * 10]]));
    assert_eq!(
        report["incomplete_sections"],
        json!([{"run": 1, "section_id": "section-002"}])
    );

    for (text, reason) in [
        (
            "part1 | 0:01.0 | cut | high | 語頭欠け\npart1 | 0:61.0 | cut | high | 語尾欠け\n",
            "line 2",
        ),
        ("指摘は以上です\n", "line 1"),
        ("part1 | 0:01.0 | cut | high |\n", "line 1"),
        ("part1 | 0:01.0 | cut | severe | 語頭欠け\n", "line 1"),
        ("\n", "no finding"),
    ] {
        fs::write(case.path("notes.txt"), text).unwrap();
        let (success, report) = reconcile(&case, &[], &[&proven, "notes.txt"]);
        assert!(!success, "{report}");
        assert!(
            report["error"].as_str().unwrap().contains(reason),
            "{report}"
        );
    }
}

#[test]
fn a_mix_pack_cannot_declare_another_sample_rate() {
    let case = Listening::new();
    let answer = case.answer();
    write(case.path("verdicts.json"), &answer);
    let by_owner = |out: &str| {
        let args = [
            "attest",
            "--pack",
            "mix-pack",
            "--verdicts",
            "verdicts.json",
            "--owner-confirm",
            "--out",
            out,
        ];
        case.run(&args)
    };
    let seal = |pack: &Value| {
        let bytes = serde_json::to_vec_pretty(pack).unwrap();
        fs::write(case.path("mix-pack/pack.json"), &bytes).unwrap();
        fs::write(
            case.path("mix-pack/pack.sha256"),
            ContentHash::of(&bytes).to_hex(),
        )
        .unwrap();
        let mut bound = answer.clone();
        bound["pack_sha256"] = json!(ContentHash::of(&bytes).to_hex());
        bound["sections"][0] =
            json!({"section_id": "section-001", "status": "pass", "findings": []});
        write(case.path("verdicts.json"), &bound);
    };
    let genuine = read(case.path("mix-pack/pack.json"));
    let mut faster = genuine.clone();
    faster["sample_rate"] = json!(RATE * 2);
    for section in faster["sections"].as_array_mut().unwrap() {
        section["duration_seconds"] = json!(section["duration_seconds"].as_f64().unwrap() / 2.0);
    }
    seal(&faster);
    let (success, report) = by_owner("faster.json");
    assert!(!success);
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("does not match the section-001 audio"));

    let mut longer = genuine;
    longer["program_frames"] = json!(RATE * 20);
    seal(&longer);
    assert!(by_owner("longer.json").0);
    let (success, report) = reconcile(&case, &[], &["longer.json"]);
    assert!(!success);
    assert!(report["error"]
        .as_str()
        .unwrap()
        .contains("does not match the mix audio"));
    let (success, report) = reconcile(&case, &["--pack", "mix-pack"], &["longer.json"]);
    assert!(!success, "{report}");
}

#[test]
fn a_relaxed_waveform_threshold_only_diagnoses() {
    let case = Listening::new();
    case.save_log("ok.jsonl", |log| log.answer(&case.answer().to_string()));
    let mut with_out = case.attest("ok.jsonl", "attestation.json").to_vec();
    with_out.extend(["--waveform-ncc-min", "0.5"]);
    case.refused(&with_out, "--out");
    assert!(!case.path("attestation.json").exists());

    let diagnosed = case.ok(&[
        "attest",
        "--pack",
        "mix-pack",
        "--log",
        "ok.jsonl",
        "--diagnose",
        "--waveform-ncc-min",
        "0.5",
    ]);
    assert_eq!(diagnosed["authority"], Value::Null);
    assert_eq!(diagnosed["written"], false);
    assert_eq!(diagnosed["answers"][0]["bound"], true);
}

#[test]
fn an_unchanged_mix_has_nothing_to_attest() {
    let case = Listening::new();
    let report = case.report.to_str().unwrap();
    let same = case.pack(&["--diff-from", report], "same");
    assert_eq!(same["unchanged"], true);
    assert_eq!(same["sections"], 0);
    write(
        case.path("empty.json"),
        &json!({"pack_sha256": same["pack_sha256"], "sections": []}),
    );
    for authority in [None, Some("--owner-confirm")] {
        let mut args = vec![
            "attest",
            "--pack",
            "same",
            "--verdicts",
            "empty.json",
            "--out",
            "x.json",
        ];
        args.extend(authority);
        case.refused(&args, "no_media");
    }
    let changed = case.pack(
        &[
            "--diff-from",
            case.earlier.to_str().unwrap(),
            "--context-sec",
            "1",
        ],
        "changed",
    );
    assert_eq!(changed["unchanged"], false);
    assert_eq!(changed["sections"], 1);
}

struct Lane(tempfile::TempDir);

impl Lane {
    fn new(readings: &[(&str, f64, f64)]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let frames = 10 * i64::from(RATE);
        fs::write(
            root.join("otohane.yaml"),
            "schema: otohane.work.v1\nwork_id: demo\ntracks: [Tr1]\nscript: script.txt\noutput: output\naudio: {edit: edit.wav}\n",
        )
        .unwrap();
        fs::write(
            root.join("script.txt"),
            "はじめのことばです\nつぎのことばです\n",
        )
        .unwrap();
        write_frames(&root.join("edit.wav"), 2, frames, |frame| {
            let time = frame as f64 / f64::from(RATE);
            if readings.iter().any(|&(_, a, b)| (a..b).contains(&time)) {
                ((std::f64::consts::TAU * 320.0 * time).sin() * 2000.0) as i16
            } else {
                0
            }
        });
        let at = |seconds: f64| (seconds * f64::from(RATE)) as i64;
        let segments: Vec<_> = readings
            .iter()
            .map(|&(text, start, end)| (text, at(start), at(end), true))
            .collect();
        let inputs = recorded_tracks(
            root,
            Path::new("/usr/bin/true"),
            "asr.json",
            &["Tr1"],
            recorded_segments(&segments),
            frames,
        );
        write(root.join("recording.json"), &inputs);
        let lane = Self(dir);
        lane.ok(&["analyze", ".", "--out", "analysis"]);
        lane
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn run(&self, args: &[&str]) -> (bool, Value) {
        let out = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), self.0.path())
            .current_dir(self.0.path())
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        let report = serde_json::from_slice(&out.stdout).unwrap_or_else(|_| panic!("{out:?}"));
        (out.status.success(), report)
    }

    fn ok(&self, args: &[&str]) -> Value {
        let (success, report) = self.run(args);
        assert!(success, "{report}");
        report
    }

    fn propose(&self, extra: &[&str], out: &str) -> (bool, Value) {
        let mut args = vec!["propose", ".", "--track", "Tr1", "--analysis", "analysis"];
        args.extend(extra);
        args.extend(["--out", out]);
        self.run(&args)
    }

    fn unadopted(&self) -> Vec<String> {
        let (success, proposed) = self.propose(&[], "unadopted.json");
        assert!(success, "{proposed}");
        proposed["unadopted_lines"]
            .as_array()
            .unwrap()
            .iter()
            .map(|line| line["reason"].as_str().unwrap().to_owned())
            .collect()
    }
}

const FIRST: &str = "はじめのことばです";
const NEXT: &str = "つぎのことばです";

#[test]
fn propose_adopts_the_last_complete_take_and_keeps_line_positions() {
    let lane = Lane::new(&[(FIRST, 1.0, 2.0), (FIRST, 3.0, 4.0), (NEXT, 4.0, 5.0)]);
    lane.ok(&[
        "map",
        ".",
        "--track",
        "Tr1",
        "--analysis",
        "analysis",
        "--out",
        "map",
    ]);
    let (success, proposed) = lane.propose(&["--map", "map/map.json"], "edit.json");
    assert!(success, "{proposed}");
    assert_eq!(proposed["output"], "edit_v3");
    assert_eq!(proposed["adopted_lines"].as_array().unwrap().len(), 2);
    assert_eq!(proposed["unadopted_lines"], json!([]));
    assert_eq!(proposed["retake_drops"], 1);
    assert_eq!(proposed["annotations_count"], 3);
    let edit = read(lane.path("edit.json"));
    let segments = edit["segments"].as_array().unwrap();
    let adopted = segments.iter().find(|s| s["kind"] == "use").unwrap();
    assert_eq!(adopted["lines"].as_array().unwrap().len(), 2);
    let retake = segments.iter().find(|s| s["reason"] == "retake").unwrap();
    assert_eq!(retake["replaced_by"], adopted["id"]);

    let before = fs::read(lane.path("edit.json")).unwrap();
    let (success, refused) = lane.propose(&[], "edit.json");
    assert!(!success);
    assert!(refused["error"].as_str().unwrap().contains("--out"));
    assert_eq!(fs::read(lane.path("edit.json")).unwrap(), before);

    let runs: Vec<_> = std::thread::scope(|scope| {
        let race = || scope.spawn(|| lane.propose(&[], "raced.json").0);
        [race(), race(), race()]
            .map(|run| run.join().unwrap())
            .to_vec()
    });
    assert_eq!(runs.iter().filter(|success| **success).count(), 1);
}

#[test]
fn propose_leaves_partial_and_misplaced_readings_to_the_editor() {
    let cut_off = Lane::new(&[
        (FIRST, 1.0, 2.0),
        ("はじめのこと", 3.0, 4.0),
        (NEXT, 5.0, 6.0),
    ]);
    assert_eq!(cut_off.unadopted(), ["last_take_incomplete"]);
    for clipped in ["じめのことばです", "はじめのことばで"] {
        let lane = Lane::new(&[(FIRST, 1.0, 2.0), (clipped, 3.0, 4.0), (NEXT, 5.0, 6.0)]);
        assert_eq!(lane.unadopted(), ["last_take_incomplete"], "{clipped}");
        let edit = read(lane.path("unadopted.json"));
        let at = |id: &Value| {
            let points = edit["boundaries"].as_array().unwrap();
            let point = points.iter().find(|point| point["id"] == *id).unwrap();
            point["frame"].as_i64().unwrap()
        };
        let middle = i64::from(RATE) * 7 / 2;
        let last = edit["segments"]
            .as_array()
            .unwrap()
            .iter()
            .find(|segment| (at(&segment["start"])..at(&segment["end"])).contains(&middle))
            .unwrap();
        assert_eq!(last["kind"], "unreviewed");
    }
    let opening_test = Lane::new(&[(NEXT, 1.0, 2.0), (FIRST, 4.0, 5.0)]);
    assert_eq!(
        opening_test.unadopted(),
        ["out_of_script_order", "coverage_not_matched"]
    );
}

#[test]
fn propose_reuses_heard_ranges_only_for_the_same_audio() {
    let lane = Lane::new(&[(FIRST, 1.0, 2.0), (NEXT, 4.0, 5.0)]);
    let (success, first) = lane.propose(&[], "first.json");
    assert!(success, "{first}");
    let mut edit = read(lane.path("first.json"));
    let gap = edit["segments"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|segment| segment["kind"] != "use")
        .unwrap();
    *gap = json!({"id": gap["id"], "kind": "drop", "reason": "wait", "start": gap["start"], "end": gap["end"]});
    let (id, start) = (gap["id"].clone(), gap["start"].clone());
    write(lane.path("listen.json"), &edit);
    lane.ok(&[
        "pack",
        "drop",
        ".",
        "--track",
        "Tr1",
        "--edit",
        "listen.json",
        "--segment",
        id.as_str().unwrap(),
        "--out",
        "pack",
    ]);
    let item = read(lane.path("pack/pack.json"))["items"][0].clone();
    let sha = file_sha(&lane.path("pack/pack.json"));
    write(
        lane.path("verdicts.json"),
        &json!({"pack_sha256": sha, "verdicts": [{
            "item_id": item["item_id"], "segment_id": item["segment_id"],
            "source_range": item["source_range"], "clip_wav_sha256": item["clip_wav_sha256"],
            "class": "breath",
        }]}),
    );
    lane.ok(&[
        "attest",
        "--pack",
        "pack",
        "--verdicts",
        "verdicts.json",
        "--owner-confirm",
        "--out",
        "facts.json",
    ]);
    let (success, reused) = lane.propose(&["--cache", "facts.json"], "reused.json");
    assert!(success, "{reused}");
    let reused = read(lane.path("reused.json"));
    let heard = reused["segments"]
        .as_array()
        .unwrap()
        .iter()
        .find(|segment| segment["start"] == start)
        .unwrap();
    assert_eq!(heard["content"], "breath");

    let facts = read(lane.path("facts.json"));
    let mut foreign = facts.clone();
    foreign["facts"][0]["clip_wav_sha256"] = json!("0".repeat(64));
    let mut reclassified = facts.clone();
    reclassified["facts"][0]["class"] = json!("staff");
    let mut unreceipted = facts;
    unreceipted["facts"][0]
        .as_object_mut()
        .unwrap()
        .remove("receipt_sha256");
    let fresh = read(lane.path("first.json"));
    for (index, unproven) in [foreign, reclassified, unreceipted].iter().enumerate() {
        write(lane.path("facts.json"), unproven);
        let out = format!("miss-{index}.json");
        let (success, missed) = lane.propose(&["--cache", "facts.json"], &out);
        assert!(success, "{missed}");
        assert_eq!(read(lane.path(&out)), fresh);
    }
    assert!(
        !lane
            .propose(&["--cache", "absent.json"], "absent-out.json")
            .0
    );
}
