use crate::support::{
    asset, binary, build_report, covering_clip, mutate_json, owner_confirm_drops, passing_verdicts,
    prepare_catalog, public_cli, public_report, read_json as read, record_source_ctc,
    recorded_segments, recorded_tracks, recording_command, replace_text, script_match_evidence,
    source_edge, two_readings, write_frames, write_json as write, write_stereo_frames, JsonFields,
    LedgerMutator, RATE,
};
use otohane_io::script::Script;
use otohane_io::se::CatalogEntry;
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub(super) const TRACK_MAP: &str = "maps/synthetic_Tr1/map.json";
pub(super) const FIRST: &str = "まえのことばです";
pub(super) const SECOND: &str = "あとのしらせです";
pub(super) const MISREAD: &str = "あとのしらせでした";
pub(super) const RETAKE: &str = "あとのシラセです";
pub(super) const PROMPT: &str = "これをみてください";
pub(super) const UNRELATED: &str = "まってください";
pub(super) const NOT_RECORDED: &str = "とらなかったひとことです";
pub(super) const SECOND_FRAME: i64 = RATE as i64;
pub(super) const FRAMES: i64 = 7 * SECOND_FRAME;

pub(super) struct Case {
    pub(super) root: tempfile::TempDir,
    pub(super) catalog: CatalogEntry,
}

pub(super) enum Scenario {
    Clean,
    MonoVoice,
    UnboundSpeech,
    RetakeWithUnboundSpeech,
    SpoofedRetake,
    TruePeakStop,
    SoftAudio,
    PauseBounds,
    NonLexical,
}

impl Case {
    fn new(soundcraft: &Path, first_verified: bool, scenario: Scenario) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let pause_bounds = matches!(scenario, Scenario::PauseBounds);
        let mut config = "work_id: synthetic\ntracks: [Tr1, Tr2]\nscript: script.txt\noutput: output\nse_labels: labels.yaml\naudio: {edit: edit.wav, marker: marker.wav}\nmarker_detection: {threshold: 0.25, min_gap_frames: 1}\n".to_owned();
        if pause_bounds {
            config.push_str("discontinuous_pause_s: {min_s: 0.35, max_s: 0.45}\n");
        }
        fs::write(path.join("otohane.yaml"), config).unwrap();
        let second = if matches!(scenario, Scenario::SpoofedRetake) {
            PROMPT
        } else {
            SECOND
        };
        let mut script = if matches!(scenario, Scenario::NonLexical) {
            format!("{FIRST}\n……ん、ふぅっ\n[SE: tick　音]\n{second}\n")
        } else if pause_bounds {
            format!("{FIRST}\n[演技: 紙を置く]\n{second}\n")
        } else {
            format!("[SE: tick　音]\n{FIRST}\n[SE: room 以降]\n[SE: room 停止]\n{second}\n[演技: 紙を置く]\n[SE: tick　音]\n")
        };
        if matches!(scenario, Scenario::UnboundSpeech) {
            script.push_str(&format!("{NOT_RECORDED}\n"));
        }
        fs::write(path.join("script.txt"), script).unwrap();
        fs::write(path.join("labels.yaml"), "tick 音: {asset: effect, source_start_s: 0, source_end_s: 0.08, gain_db: -12}\nroom: {asset: effect, source_start_s: 0.1, source_end_s: 0.5, gain_db: -12, after_voice_gap_s: 0.05, after_se_gap_s: 0.05}\n").unwrap();
        fs::write(path.join("profile.json"), "{}").unwrap();
        fs::write(path.join("catalog.json"), "{}").unwrap();
        let raw = path.join("edit.wav");
        let quiet_floor = matches!(
            scenario,
            Scenario::UnboundSpeech | Scenario::RetakeWithUnboundSpeech
        );
        let channels = if matches!(scenario, Scenario::MonoVoice) {
            1
        } else {
            2
        };
        write_frames(&raw, channels, FRAMES, |frame| {
            let time = frame as f64 / f64::from(RATE);
            let polarity = if frame % 4 < 2 { 1 } else { -1 };
            let audible = [(0.4, 1.4), (3.2, 3.4), (4.2, 4.8), (5.4, 6.5)]
                .into_iter()
                .find(|&(start, end)| (start..end).contains(&time));
            let room_tone = pause_bounds || matches!(scenario, Scenario::NonLexical);
            if matches!(scenario, Scenario::NonLexical) && frame == 105_000 {
                return 435 * polarity;
            }
            if pause_bounds && (71_040..74_880).contains(&frame) {
                return 294 * polarity;
            }
            if matches!(scenario, Scenario::SoftAudio) {
                let level = match time {
                    x if (2.2..2.4).contains(&x) => 170,
                    x if (4.2..4.8).contains(&x) => 265,
                    _ => 104,
                };
                if level != 104 || audible.is_none() {
                    return level * polarity;
                }
            }
            let Some((start, end)) = audible else {
                return if pause_bounds && time >= 6.5 {
                    4 * polarity
                } else if room_tone {
                    104 * polarity
                } else if quiet_floor {
                    polarity
                } else {
                    0
                };
            };
            let envelope = ((time - start).min(end - time) / 0.02).min(1.0);
            let wave = if matches!(scenario, Scenario::TruePeakStop) {
                f64::from(polarity)
            } else {
                (std::f64::consts::TAU * (370.0 * time + 87.0 * time * time)).sin()
            };
            (2200.0 * envelope * wave) as i16
        });
        write_frames(&path.join("marker.wav"), 1, FRAMES, |frame| {
            if (SECOND_FRAME..SECOND_FRAME + 20).contains(&frame) {
                24_000
            } else {
                0
            }
        });
        let effect = path.join("effect.wav");
        write_stereo_frames(&effect, SECOND_FRAME, |frame| {
            let time = frame as f64 / f64::from(RATE);
            (1800.0 * (time / 0.01).min(1.0) * (std::f64::consts::TAU * 240.0 * time).sin()) as i16
        });
        let catalog = asset(path, "effect", SECOND_FRAME);
        let mut segments = vec![
            (FIRST, 19_200, 67_200, first_verified),
            (SECOND, 259_200, 312_000, true),
        ];
        let alternative = match scenario {
            Scenario::RetakeWithUnboundSpeech => Some((MISREAD, RETAKE)),
            Scenario::SpoofedRetake => Some((PROMPT, UNRELATED)),
            _ => None,
        };
        if let Some((first_read, next_read)) = alternative {
            segments[1] = (first_read, 201_600, 230_400, true);
            segments.push((next_read, 259_200, 312_000, false));
        }
        if matches!(scenario, Scenario::UnboundSpeech) {
            segments.insert(1, ("窓のそとに青い小鳥がいるよ", 153_600, 163_200, true));
        }
        let mut inputs = recorded_tracks(
            path,
            soundcraft,
            "test",
            "asr.json",
            &["Tr1", "Tr2"],
            recorded_segments(&segments),
            FRAMES,
        );
        inputs["default_profile"] = json!("profile.json");
        inputs["catalog"] = json!("catalog.json");
        inputs["assets"] = json!([{"id": catalog.id,"rate":RATE,"channels":2,"frames":catalog.frames,"sha256":catalog.sha256,"path":"effect.wav"}]);
        for name in ["Tr1", "Tr2"] {
            let track = prepare_catalog(path, name, "test", Some(std::slice::from_ref(&catalog)));
            record_source_ctc(path, &mut inputs, name, &track);
        }
        write(path.join("recording.json"), &inputs);
        let case = Self { root, catalog };
        case.cli("analyze", &["--out", "analysis"], 0);
        for n in [1, 2] {
            let dir = format!("maps/synthetic_Tr{n}");
            let map = case.cli(
                "map",
                &[
                    "--track",
                    &format!("Tr{n}"),
                    "--analysis",
                    "analysis",
                    "--out",
                    &dir,
                ],
                0,
            );
            let draft = read(case.root.path().join(dir).join("edit.draft.json"));
            if !matches!(scenario, Scenario::NonLexical) {
                write(case.ledger(n), &case.author(draft, &map, pause_bounds));
                case.listen(n);
            }
        }
        case
    }

    pub(super) fn fixture(scenario: Scenario, verified: bool) -> Self {
        Self::new(Path::new("/usr/bin/true"), verified, scenario)
    }

    pub(super) fn render_case(scenario: Scenario) -> Self {
        Self::new(&binary(), true, scenario)
    }

    pub(super) fn command(&self) -> Command {
        let work = self.root.path();
        let mut cmd = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), work);
        cmd.current_dir(work);
        cmd
    }

    pub(super) fn build_artifact(&self, expected: i32) -> PathBuf {
        build_artifact(&self.cli("build", BUILD_EDIT_ARGS, expected))
    }

    pub(super) fn with_review_levels() -> Self {
        let case = Self::render_case(Scenario::Clean);
        replace_text(
            &case.root.path().join("labels.yaml"),
            "gain_db: -12",
            "gain_db: -65",
        );
        case
    }

    pub(super) fn cli(&self, verb: &str, args: &[&str], code: i32) -> Value {
        Self::cli_at(self.root.path(), verb, args, code)
    }

    pub(super) fn cli_at(path: &Path, verb: &str, args: &[&str], code: i32) -> Value {
        Self::cli_with(
            Path::new(env!("CARGO_BIN_EXE_otohane")),
            path,
            verb,
            args,
            code,
        )
    }

    pub(super) fn cli_with(
        executable: &Path,
        path: &Path,
        verb: &str,
        args: &[&str],
        code: i32,
    ) -> Value {
        let mut cmd = recording_command(executable, path);
        cmd.current_dir(path);
        let args = args.iter().map(OsStr::new).collect::<Vec<_>>();
        public_report(public_cli(cmd, path, path, verb, &args), verb, code)
    }

    pub(super) fn build_track(&self, code: i32) -> Value {
        let mut args = vec!["--edit", "edit-{n}.json", "--map", "maps", "--track", "Tr1"];
        if self.facts(1).exists() {
            args.extend(["--drop-heard", "facts-{n}.json"]);
        }
        self.cli("build", &args, code)
    }

    pub(super) fn ledger(&self, n: u32) -> PathBuf {
        self.root.path().join(format!("edit-{n}.json"))
    }

    pub(super) fn facts(&self, n: u32) -> PathBuf {
        self.root.path().join(format!("facts-{n}.json"))
    }

    /// Has the owner confirm every drop of the saved ledger as the content it declares.
    pub(super) fn listen(&self, n: u32) {
        owner_confirm_drops(
            self.root.path(),
            &format!("Tr{n}"),
            None,
            &self.ledger(n),
            &self.facts(n),
        );
    }

    pub(super) fn record_script_match(
        &self,
        receipt: &Value,
        lines: &[(usize, &str)],
        raw_second: f64,
    ) {
        self.record_script_match_for("Tr1", receipt, lines, raw_second);
    }

    pub(super) fn record_script_match_for(
        &self,
        name: &str,
        receipt: &Value,
        lines: &[(usize, &str)],
        raw_second: f64,
    ) {
        let root = self.root.path();
        let track = prepare_catalog(
            root,
            name,
            "test",
            Some(std::slice::from_ref(&self.catalog)),
        );
        let transcript = |second| two_readings(FIRST, SECOND, 0.5, second, 0.05);
        let (evidence, _) = script_match_evidence(
            &track.snapshot,
            receipt["timeline_sha256"].text(),
            receipt["checks"]["voice.geometry"]["pcm_sha256"].text(),
            lines,
            transcript(raw_second),
            transcript(2.5),
        );
        fs::write(root.join(format!("script-match-{name}.json")), evidence).unwrap();
        mutate_json(&root.join("recording.json"), |recording| {
            recording["tracks"][name]["script_match"] = json!(format!("script-match-{name}.json"))
        });
    }

    pub(super) fn source_asr(&self) -> Vec<Value> {
        let root = self.root.path().join("analysis/synthetic_Tr1");
        let revision = read(root.join("latest.json"));
        let archive = read(root.join(revision.text()).join("analysis.json"));
        archive["observations"]
            .rows()
            .iter()
            .find_map(|observation| observation["segments"].as_array())
            .unwrap()
            .clone()
    }

    fn author(&self, mut draft: Value, map: &Value, pause_bounds: bool) -> Value {
        let source_edge = |frame| source_edge(map, frame);
        let short = map["short_clips"][0]["id"].clone();
        if pause_bounds {
            let [first_end, lead_in, acting_start, quiet_tail, acting_end, quiet_start, quiet_end, second_start] =
                [
                    69_600, 144_000, 144_960, 167_040, 168_000, 172_800, 175_200, 240_000,
                ]
                .map(|at| draft.mint(at));
            draft["segments"] = json!([
                {"id": "first", "kind": "use", "start": source_edge(0), "end": first_end, "lines": [map["dialogue_lines"][0]]},
                {"id": "wait", "kind": "drop", "start": first_end, "end": lead_in, "reason": "wait", "heard": short, "content": "silence"},
                {"id": "lead-in", "kind": "use", "start": lead_in, "end": acting_start},
                {"id": "acting", "kind": "use", "start": acting_start, "end": quiet_tail, "performance_lines": map["performance_lines"]},
                {"id": "quiet-tail", "kind": "use", "start": quiet_tail, "end": acting_end},
                {"id": "short-wait", "kind": "drop", "start": acting_end, "end": quiet_start, "reason": "wait", "heard": covering_clip(map, 168_000, 172_800), "content": "silence"},
                {"id": "quiet-chain", "kind": "use", "start": quiet_start, "end": quiet_end},
                {"id": "retake", "kind": "drop", "start": quiet_end, "end": second_start, "reason": "retake", "heard": covering_clip(map, 175_200, 240_000), "content": "noise"},
                {"id": "second", "kind": "use", "start": second_start, "end": source_edge(FRAMES), "lines": [map["dialogue_lines"][1]]}
            ]);
            return draft;
        }
        let [a, b, c, d, e] = [96_000, 144_000, 192_000, 240_000, 249_600].map(|at| draft.mint(at));
        let script = Script::load(&self.root.path().join("script.txt")).unwrap();
        let start = &script.lines[2].id;
        draft["segments"] = json!([
            {"id": "first", "kind": "use", "start": source_edge(0), "end": a, "order": 1, "lines": [map["dialogue_lines"][0]]},
            {"id": "wait", "kind": "drop", "start": a, "end": b, "reason": "wait", "heard": short, "content": "silence"},
            {"id": "acting", "kind": "use", "start": b, "end": c, "order": 3, "performance_lines": map["performance_lines"]},
            {"id": "retake", "kind": "drop", "start": c, "end": d, "reason": "retake", "heard": covering_clip(map, 192_000, 240_000), "content": "noise"},
            {"id": "second", "kind": "use", "start": d, "end": source_edge(FRAMES), "order": 2, "lines": [map["dialogue_lines"][1]]}
        ]);
        draft["se_anchors"] = json!([
            {"se_key": "se:1:tick%20音", "boundary_id": source_edge(0), "role": "point"},
            {"se_key": start, "boundary_id": a, "role": "start"},
            {"se_key": "se:3:room", "boundary_id": e, "role": "stop"},
            {"se_key": "se:4:tick%20音", "boundary_id": b, "role": "point"}
        ]);
        if let Some(line) = map["dialogue_lines"].get(2) {
            draft["omitted_lines"] = json!([{"line_id":line, "reason":"not_recorded", "note":"原音にこの台詞の読みがない"}]);
        }
        draft
    }

    pub(super) fn check(&self, ledger: &Value, expected: i32) -> Value {
        self.check_with_map(ledger, Some(TRACK_MAP), expected)
    }

    /// Checks a ledger whose drops the owner has just confirmed.
    pub(super) fn check_heard(&self, ledger: &Value, expected: i32) -> Value {
        write(self.ledger(1), ledger);
        self.listen(1);
        self.check(ledger, expected)
    }

    /// Checks a ledger that has nothing but its own text to say what was heard.
    pub(super) fn check_unproven(&self, ledger: &Value, expected: i32) -> Value {
        let facts = self.facts(1);
        let kept = facts.with_extension("kept");
        if facts.exists() {
            fs::rename(&facts, &kept).unwrap();
        }
        let report = self.check(ledger, expected);
        if kept.exists() {
            fs::rename(&kept, &facts).unwrap();
        }
        report
    }

    pub(super) fn check_with_map(&self, ledger: &Value, map: Option<&str>, expected: i32) -> Value {
        write(self.ledger(1), ledger);
        let mut args = vec![
            "--track",
            "Tr1",
            "--analysis",
            "analysis",
            "--edit",
            "edit-1.json",
        ];
        if let Some(map) = map {
            args.extend(["--map", map]);
        }
        if self.facts(1).exists() {
            args.extend(["--drop-heard", "facts-1.json"]);
        }
        let report = self.cli("check", &args, expected);
        if map.is_some() {
            report["tracks"][0].clone()
        } else {
            report
        }
    }

    pub(super) fn verify_complete(&self, built: &Path) -> Value {
        Self::verify_complete_at(self.root.path(), built, "verify")
    }

    pub(super) fn verify_args<'a>(root: &Path, report: &'a Path, out: &'a str) -> Vec<&'a str> {
        let measured = read(report);
        let timeline = read(report.with_file_name("timeline.json"));
        write(
            root.join("mix-asr.json"),
            &json!({
                "schema":"otohane.verify.post-mix-asr.v1","mix_sha256":measured["output_wav_sha256"]["mix"],
                "coverage":[[0,timeline["program_frames"]]],"segments":[{"text":FIRST,"range":[24000,30000]}],
            }),
        );
        vec![
            "--track",
            "Tr1",
            "--build-report",
            report.to_str().unwrap(),
            "--out",
            out,
            "--post-mix-asr",
            "mix-asr.json",
        ]
    }
    pub(super) fn verify_complete_at(root: &Path, built: &Path, out: &str) -> Value {
        let report = built.join("build-report.json");
        let mut verify = Self::verify_args(root, &report, out);
        Self::cli_at(root, "verify", &verify, 2);
        let manifest = read(root.join(out).join("manifest.json"));
        write(
            root.join("verify-answers.json"),
            &passing_verdicts(&manifest),
        );
        verify.extend(["--answers", "verify-answers.json"]);
        Self::cli_at(root, "verify", &verify, 0)
    }
}

pub(super) fn finding(report: &Value, kind: &str) -> Value {
    report["reasons"]
        .rows()
        .iter()
        .find(|reason| reason["detail"]["finding"]["kind"] == kind)
        .unwrap_or_else(|| panic!("missing {kind}: {report}"))
        .clone()
}

pub(super) const BUILD_EDIT_ARGS: &[&str] = &[
    "--track",
    "Tr1",
    "--analysis",
    "analysis",
    "--edit",
    "edit-{n}.json",
    "--map",
    "maps",
    "--drop-heard",
    "facts-{n}.json",
];

pub(super) const HEARD_EDIT_ARGS: &[&str] =
    &["--edit", "edit-{n}.json", "--drop-heard", "facts-{n}.json"];

pub(super) fn build_artifact(report: &Value) -> PathBuf {
    PathBuf::from(report["tracks"][0]["artifacts"][0].text())
}

pub(super) fn build_with_se_review() -> (Case, PathBuf) {
    let case = Case::with_review_levels();
    let first = case.build_artifact(2);
    case.record_script_match(&build_report(&first), &[(2, FIRST), (5, SECOND)], 5.5);
    let built = case.build_artifact(2);
    (case, built)
}

pub(super) fn accept_se_reviews(case: &Case, receipt: &Value) {
    accept_se_reviews_at(&case.ledger(1), receipt);
}

pub(super) fn accept_se_reviews_at(ledger: &Path, receipt: &Value) {
    let findings: Vec<_> = receipt["checks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|check| check["findings"].rows())
        .collect();
    let mut accepted: Vec<_> = receipt["reasons"]
        .rows()
        .iter()
        .filter(|reason| reason["kind"] == "review")
        .map(|reason| {
            let finding = findings
                .iter()
                .find(|finding| finding["id"] == reason["detail"])
                .unwrap();
            assert_eq!(finding["severity"], "review");
            json!({
                "finding_id": finding["id"],
                "fingerprint": finding["fingerprint"],
                "reason": "合成音の指摘を受領",
            })
        })
        .collect();
    accepted.sort_by(|a, b| a["finding_id"].as_str().cmp(&b["finding_id"].as_str()));
    assert!(
        accepted.iter().any(|answer| answer["finding_id"]
            .text()
            .starts_with("se.placement.level.")),
        "{receipt}"
    );
    mutate_json(ledger, |edit| edit["accepted_findings"] = json!(accepted));
}
