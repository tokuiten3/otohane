use super::support::{
    binary, covering_clip, keep_edit, os_args, owner_confirm_drops, public_cli, public_report,
    write_frames,
};
use serde_json::{json, Value};
use std::{
    ffi::OsStr,
    fs,
    path::{Path, PathBuf},
    process::Command,
};
#[path = "speakers/synthetic.rs"]
mod synthetic;

const END: i64 = 144000;
type Turn = (&'static str, &'static str, [i64; 2], i64);

struct Scene {
    root: tempfile::TempDir,
    edit: Value,
    maps: PathBuf,
    analysis: PathBuf,
}
impl Scene {
    fn new(blocks: Value, turns: [Vec<Turn>; 2], mute: bool) -> Self {
        Self::with_unverified(blocks, turns, mute, &[])
    }
    fn with_unverified(
        blocks: Value,
        turns: [Vec<Turn>; 2],
        mute: bool,
        unverified: &[&str],
    ) -> Self {
        Self::with_renderer(blocks, turns, mute, unverified, &binary())
    }
    fn with_renderer(
        blocks: Value,
        turns: [Vec<Turn>; 2],
        mute: bool,
        unverified: &[&str],
        renderer: &Path,
    ) -> Self {
        let root = tempfile::tempdir().unwrap();
        let path = root.path();
        let role = if mute {
            "recording: {mute: [edit]}\n"
        } else {
            ""
        };
        fs::write(path.join("otohane.yaml"),format!("schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {{name: A}}\n  b: {{name: B}}\nscript: script.yaml\n{role}tracks:\n  - id: Tr1\n    voices:\n      a: {{edit: a.wav, delivery: center.wav, reference_lufs: -24}}\n      b: {{edit: b.wav, reference_lufs: -24}}\n")).unwrap();
        let solo = turns[1].is_empty();
        if solo {
            fs::write(path.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast:\n  a: {name: A}\nscript: script.yaml\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: a.wav, delivery: center.wav, reference_lufs: -24}\n").unwrap();
        }
        let mut blocks = blocks;
        if blocks[0]["kind"] == "parallel_group" {
            blocks[0]["lead"]["se_events"] =
                json!([{"id":"se0001","label":"pulse","at":"start","owner":"a"}]);
        }
        if blocks[0]["kind"] == "parallel_group"
            || blocks
                .as_array()
                .unwrap()
                .iter()
                .any(|b| b["kind"] == "se_event")
        {
            let config = path.join("otohane.yaml");
            fs::write(
                &config,
                format!(
                    "{}se: {{labels: labels.yaml}}\n",
                    fs::read_to_string(&config).unwrap()
                ),
            )
            .unwrap();
            fs::write(
                path.join("labels.yaml"),
                "pulse: {asset: effect, source_start_s: 0, source_end_s: 1, gain_db: 0}",
            )
            .unwrap();
        }
        let cast = if solo {
            json!({"a":{}})
        } else {
            json!({"a":{},"b":{}})
        };
        let script = json!({"schema":"otohane.script.v1","variant":"recording","cast":cast,"timeline":blocks});
        fs::write(path.join("script.yaml"), script.to_string()).unwrap();
        let mut settings =
            json!({"schema":"otohane.v2-recorded-inputs.v1","soundcraft":renderer,"tracks":{}});
        if path.join("labels.yaml").is_file() {
            let wav = path.join("pulse.wav");
            write_frames(&wav, 2, END, |f| {
                (10000. * (f as f64 * std::f64::consts::TAU / 48.).sin()) as i16
            });
            fs::write(path.join("catalog.json"), "synthetic").unwrap();
            settings["catalog"] = json!("catalog.json");
            settings["assets"] = json!([{"id":"effect","rate":48000,"channels":2,"frames":END,"path":"pulse.wav","sha256":otohane_io::snapshot::hash_path(&wav).unwrap().to_hex()}]);
        }
        for (idx, rows) in turns.iter().enumerate() {
            let speaker = ["a", "b"][idx];
            if rows.is_empty() {
                continue;
            }
            let wav = path.join(format!("{speaker}.wav"));
            let signal = |frame: i64| {
                let seconds = frame as f64 / 48000.;
                let voiced = rows
                    .iter()
                    .any(|(_, _, r, _)| r[0] <= frame && frame < r[1]);
                let level = if voiced { [350., 3200.][idx] } else { 22. };
                (level
                    * (std::f64::consts::TAU
                        * (380. * seconds + (150. + 35. * idx as f64) * seconds * seconds))
                        .cos()) as i16
            };
            write_frames(&wav, 2, END, signal);
            if idx == 0 {
                write_frames(&path.join("center.wav"), 1, END, signal);
            }
            let sha = otohane_io::snapshot::hash_path(&wav).unwrap().to_hex();
            let asr = format!("asr-{speaker}.json");
            fs::write(path.join(&asr),json!({"schema":"otohane.v2-recorded-asr.v1","edit_sha256":sha,"coverage":[[0,END]],"segments":rows.iter().map(|(id,text,r,_)|json!({"text":text,"range":r,"position_verified":!unverified.contains(id)})).collect::<Vec<_>>()}).to_string()).unwrap();
            settings["tracks"][format!("Tr1:{speaker}")] = json!({"asr":asr});
        }
        fs::write(path.join("recording.json"), settings.to_string()).unwrap();
        let mut scene = Self {
            maps: path.join("map-{speaker}/map.json"),
            analysis: path.join("analysis"),
            edit: json!({"schema":"otohane.edit.v4","work_id":"synthetic","track":"Tr1","voices":{}}),
            root,
        };
        scene.call(
            "analyze",
            &["--out".as_ref(), scene.analysis.as_os_str()],
            0,
        );
        for (idx, rows) in turns.iter().enumerate() {
            let speaker = ["a", "b"][idx];
            if rows.is_empty() {
                continue;
            }
            let mapdir = scene.root.path().join(format!("map-{speaker}"));
            scene.call(
                "map",
                &[
                    "--track".as_ref(),
                    "Tr1".as_ref(),
                    "--speaker".as_ref(),
                    speaker.as_ref(),
                    "--analysis".as_ref(),
                    scene.analysis.as_os_str(),
                    "--out".as_ref(),
                    mapdir.as_os_str(),
                ],
                0,
            );
            let map: Value =
                serde_json::from_slice(&fs::read(mapdir.join("map.json")).unwrap()).unwrap();
            let edit = keep_edit(&mapdir, &map);
            let mut start = 0;
            let allocations = rows.iter().map(|(id, _, _, end)| {
                let part = json!({"segment":"whole","utterance_id":id,"src_start":start,"src_end":end});
                start = *end;
                part
            }).collect::<Vec<_>>();
            scene.edit["voices"][speaker] = json!({"edit":edit,"allocations":allocations});
        }
        scene
    }
    fn call(&self, verb: &str, args: &[&OsStr], expected: i32) -> Value {
        let path = self.root.path();
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_otohane"));
        cmd.env("OTOHANE_RECORDING", path.join("recording.json"));
        public_report(public_cli(cmd, path, path, verb, args), verb, expected)
    }
    fn run(&self, verb: &str, expected: i32) -> Value {
        let edit = self.root.path().join("edit.json");
        fs::write(&edit, self.edit.to_string()).unwrap();
        let facts = self.root.path().join("drop-facts.json");
        let mut args = os_args![
            "--edit",
            edit,
            "--map",
            self.maps,
            "--analysis",
            self.analysis
        ]
        .to_vec();
        if facts.exists() {
            args.extend(os_args!["--drop-heard", facts]);
        }
        self.call(verb, &args, expected)
    }
    fn confirm_drops(&self, speaker: &str) {
        let root = self.root.path();
        let edit = root.join("edit.json");
        fs::write(&edit, self.edit.to_string()).unwrap();
        owner_confirm_drops(
            root,
            "Tr1",
            Some(speaker),
            &edit,
            &root.join("drop-facts.json"),
        );
    }
    fn published(&self) -> (PathBuf, Value) {
        self.published_with(2)
    }
    fn published_with(&self, expected: i32) -> (PathBuf, Value) {
        let build = self.run("build", expected);
        let dir = Path::new(build["tracks"][0]["artifacts"][0].as_str().unwrap()).to_owned();
        let report =
            serde_json::from_slice(&fs::read(dir.join("build-report.json")).unwrap()).unwrap();
        (dir, report)
    }
}
fn turn(id: &str, speaker: &str, text: &str) -> Value {
    json!({"kind":"utterance","id":id,"speaker":speaker,"text":text,"binaural":{"angle":0,"distance_m":1,"voice":"whisper"}})
}
const A: Turn = ("b0001", "おはよう", [12000, 66000], END);
const B: Turn = ("b0002", "こんにちは", [24000, 84000], END);

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn interleaving_requires_an_edit_and_unison_moves_past_the_previous_clips() {
    let c = turn("b0003", "a", "おやすみ");
    let scene = Scene::new(
        json!([turn(A.0, "a", A.1), turn(B.0, "b", B.1), c]),
        [
            vec![
                (A.0, A.1, [0, 48000], 72000),
                ("b0003", "おやすみ", [96000, END], END),
            ],
            vec![B],
        ],
        false,
    );
    assert!(scene
        .run("check", 4)
        .to_string()
        .contains("unsplit_interleaved_use"));
    let lines = json!([{"kind":"unison","id":"b0005","sync":"per_line_speech_onset","lines":[{"id":"b0006","voices":{"a":{"id":A.0,"text":A.1},"b":{"id":B.0,"text":B.1}}},{"id":"b0007","voices":{"a":{"id":"b0003","text":"おやすみ"},"b":{"id":"b0004","text":"またね"}}}]}]);
    let scene = Scene::new(
        lines,
        [
            vec![
                (A.0, A.1, [0, 48000], 72000),
                ("b0003", "おやすみ", [84000, END], END),
            ],
            vec![
                (B.0, B.1, [0, 48000], 72000),
                ("b0004", "またね", [84000, END], END),
            ],
        ],
        false,
    );
    scene.run("check", 0);
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn unverified_unison_is_audible_and_reports_its_measured_sync_point() {
    let whisper = json!({"angle":0,"distance_m":1,"voice":"whisper"});
    let lines = json!([{"kind":"unison","id":"b0003","sync":"per_line_speech_onset",
        "lines":[{"id":"b0004","voices":{"a":{"id":A.0,"text":A.1,"binaural":whisper},
        "b":{"id":B.0,"text":"はぁ","binaural":whisper}}}]}]);
    let scene = Scene::with_unverified(
        lines,
        [vec![A], vec![(B.0, "はぁ", B.2, END)]],
        false,
        &[B.0],
    );
    let check = scene.run("check", 0);
    let detail = check["tracks"][0]["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["detail"])
        .find(|d| d["finding"]["kind"] == "acoustic_sync_onset")
        .unwrap();
    assert_eq!(detail["blocking"], false);
    assert_eq!(detail["finding"]["speaker"], "b");
    let (dir, report) = scene.published();
    assert!(!report.to_string().contains("missing_active_voice"));
    let placed =
        otohane_io::timeline_v3::Timeline::decode(&fs::read(dir.join("timeline.json")).unwrap())
            .unwrap();
    let b = &placed.lanes["b"].clips[0];
    assert!(b.speech.is_empty());
    let onset = b.acoustic.as_ref().unwrap()[0][0];
    assert_eq!(detail["finding"]["source_frame"], onset);
    assert_eq!(
        b.program[0] + onset,
        placed.lanes["a"].clips[0].program[0] + A.2[0]
    );
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn independent_recordings_overlap_only_inside_the_placed_clips() {
    let blocks = json!([turn(A.0, "a", A.1), turn(B.0, "b", B.1)]);
    let scene = Scene::new(blocks.clone(), [vec![A], vec![B]], false);
    let (dir, report) = scene.published();
    let timeline =
        otohane_io::timeline_v3::Timeline::decode(&fs::read(dir.join("timeline.json")).unwrap())
            .unwrap();
    let a = timeline.lanes["a"].clips[0].program;
    let b = timeline.lanes["b"].clips[0].program;
    assert!(a[0] < b[0] && b[0] < a[1] && a[1] < b[1]);
    for (s, range) in [("a", a), ("b", b)] {
        let key = format!("voice_{s}");
        let wav = otohane_io::audio::read_verified_pcm24(
            &dir.join(format!("soundcraft/{key}.wav")),
            otohane_plan::snapshot::ContentHash::parse_hex(
                report["output_wav_sha256"][&key].as_str().unwrap(),
            )
            .unwrap(),
        )
        .unwrap();
        let at = |f: i64| &wav.samples[(f * 2) as usize..(f * 2 + 2) as usize];
        assert!((0..range[0])
            .chain(range[1]..timeline.program_frames)
            .all(|f| at(f) == [0., 0.]));
        assert!((b[0]..a[1]).any(|f| at(f) != [0., 0.]));
    }
    assert!(!report.to_string().contains("digital_zero_hole"));
    let muted = Scene::new(blocks, [vec![A], vec![B]], true);
    assert!(muted
        .run("build", 4)
        .to_string()
        .contains("missing_active_voice: b"));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn sustained_overlay_is_trimmed_faded_and_measured_across_blocks() {
    let mut bed = turn(B.0, "b", B.1);
    bed["kind"] = json!("bed_start");
    bed["duration_hint_sec"] = json!(20);
    let blocks = json!([bed,{"kind":"se_event","id":"b0004","mode":"concurrent_next","se":{"id":"se0001","label":"pulse","owner":"a"}},turn(A.0,"a",A.1),{"kind":"bed_stop","speaker":"b","id":"b0003"}]);
    let scene = Scene::new(blocks, [vec![A], vec![B]], false);
    let (dir, report) = scene.published();
    let timeline =
        otohane_io::timeline_v3::Timeline::decode(&fs::read(dir.join("timeline.json")).unwrap())
            .unwrap();
    let clip = &timeline.lanes["b"].clips[0];
    assert_eq!(clip.role, "overlay");
    assert_eq!(clip.program[0], 0);
    assert_eq!(timeline.lanes["a"].clips[0].program[0], 0);
    assert!(clip.program[1] < END);
    assert_eq!(clip.fade_out, 16800);
    let findings = report["speakers"]["ears"].as_array().unwrap();
    for check in ["voice_masks_voice", "se_qc"] {
        assert!(
            findings
                .iter()
                .any(|f| f["finding"]["check"] == check && f["finding"]["speaker"] == "a"),
            "{findings:?}"
        );
    }
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn overlay_receipts_require_the_same_speaker_range_and_mix() {
    let group = |role| {
        let mut overlay = turn(B.0, "b", B.1);
        overlay["anchor"] = json!("start");
        overlay["role"] = json!(role);
        json!([{"kind":"parallel_group","id":"b0003","lead":turn(A.0,"a",A.1),"concurrent":[overlay]}])
    };
    let mut overlay = Scene::new(group("overlay"), [vec![A], vec![B]], false);
    let (_, report) = overlay.published();
    let finding = report["speakers"]["ears"]
        .as_array()
        .unwrap()
        .iter()
        .find(|f| f["finding"]["check"] == "voice_masks_voice")
        .expect("overlay masks lead");
    assert!(report["speakers"]["ears"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["finding"]["check"] == "se_qc" && f["finding"]["speaker"] == "a"));
    let acceptance = json!([{"finding_id":finding["id"],"fingerprint":finding["fingerprint"],"reason":"inspected window"}]);
    let finding_id = finding["id"].as_str().unwrap();
    let matched = |r: &Value| {
        r["acceptance"]["verdict"]["answers"]
            .as_array()
            .is_some_and(|answers| answers.iter().any(|a| a["finding_id"] == finding_id))
    };
    overlay.edit["voices"]["b"]["edit"]["accepted_findings"] = acceptance.clone();
    assert!(!matched(&overlay.published().1));
    overlay.edit["voices"]["b"]["edit"]["accepted_findings"] = json!([]);
    overlay.edit["voices"]["a"]["edit"]["accepted_findings"] = acceptance.clone();
    let accepted = overlay.published().1;
    assert_eq!(accepted["build_id"], report["build_id"]);
    assert!(matched(&accepted));
    let config = overlay.root.path().join("otohane.yaml");
    fs::write(
        &config,
        format!(
            "{}recording: {{mute: []}}\n",
            fs::read_to_string(&config).unwrap()
        ),
    )
    .unwrap();
    let stale_err = overlay.run("build", 4);
    assert!(stale_err.to_string().contains("FingerprintMismatch") || stale_err["exit_code"] == 4);
    overlay.edit["voices"]["a"]["edit"]["accepted_findings"] = json!([]);
    let (_, changed) = overlay.published();
    assert_ne!(
        report["output_wav_sha256"]["mix"],
        changed["output_wav_sha256"]["mix"]
    );
    assert!(!matched(&changed));
    let peer = Scene::new(group("peer"), [vec![A], vec![B]], false);
    assert!(!peer.published().1["speakers"]["ears"]
        .to_string()
        .contains("voice_masks_voice"));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn standalone_spacing_preserves_stems_and_refuses_an_active_anchor() {
    let gap = json!({"id":"b0003","kind":"se_event","mode":"standalone_gap","gap_override_s":0.45,"se":{"id":"se0001","label":"pulse"}});
    let scene = Scene::new(
        json!([turn(A.0, "a", A.1), gap, turn(B.0, "b", B.1)]),
        [vec![A], vec![B]],
        false,
    );
    let (dir, report) = scene.published_with(0);
    assert!(report["speakers"]["measurements"]["a"]["reviews"]
        .as_array()
        .unwrap()
        .iter()
        .all(|r| !r["id"].as_str().unwrap().contains("digital_zero_hole")));
    let t =
        otohane_io::timeline_v3::Timeline::decode(&fs::read(dir.join("timeline.json")).unwrap())
            .unwrap();
    let [start, end] = t.blocks["b0003"];
    assert_eq!(start, END);
    assert_eq!(t.blocks[A.0], [0, END]);
    assert_eq!(t.lanes["a"].clips.len(), 1);
    assert!(end - start >= 21600);
    assert!(t.lanes["b"].clips[0].program[0] >= end);
    assert!(t
        .lanes
        .values()
        .flat_map(|l| &l.clips)
        .all(|c| c.program[1] <= start || c.program[0] >= end));

    let mut second = turn("b0004", "a", "またね");
    second["gap_override_s"] = json!(0.8);
    let mut split_pause = Scene::new(
        json!([turn(A.0, "a", A.1), second, turn(B.0, "b", B.1)]),
        [
            vec![
                ("b0001", A.1, [12000, 40000], 48000),
                ("b0004", "またね", [96000, 120000], END),
            ],
            vec![B],
        ],
        false,
    );
    let sha_a = split_pause.edit["voices"]["a"]["edit"]["source"]["sha256"]
        .as_str()
        .unwrap()
        .to_owned();
    let boundaries = split_pause.edit["voices"]["a"]["edit"]["boundaries"]
        .as_array_mut()
        .unwrap();
    let mut find_or_mint = |frame: i64| {
        if let Some(existing) = boundaries.iter().find(|b| b["frame"] == frame) {
            existing["id"].clone()
        } else {
            let id = json!(format!("mint:{sha_a}:{frame}"));
            boundaries.push(json!({"id": id, "frame": frame, "origin": "minted"}));
            id
        }
    };
    let b0 = find_or_mint(0);
    let left_cut = find_or_mint(48000);
    let right_cut = find_or_mint(84000);
    let b_end = find_or_mint(END);
    let map: Value =
        serde_json::from_slice(&fs::read(split_pause.root.path().join("map-a/map.json")).unwrap())
            .unwrap();
    split_pause.edit["voices"]["a"]["edit"]["segments"] = json!([
        {"id":"u0","kind":"use","start":b0,"end":left_cut,"lines":["b0001"]},
        {"id":"drop0","kind":"drop","start":left_cut,"end":right_cut,"reason":"wait","content":"silence","heard":covering_clip(&map, 48000, 84000)},
        {"id":"u1","kind":"use","start":right_cut,"end":b_end,"lines":["b0004"]}
    ]);
    split_pause.edit["voices"]["a"]["allocations"] = json!([
        {"segment":"u0","utterance_id":"b0001","src_start":0,"src_end":48000},
        {"segment":"u1","utterance_id":"b0004","src_start":84000,"src_end":END}
    ]);
    split_pause.confirm_drops("a");
    let (_, split_report) = split_pause.published();
    let reviews = |report: &Value| {
        report["speakers"]["measurements"]["a"]["reviews"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"].as_str().unwrap().contains("digital_zero_hole"))
            .unwrap()
            .clone()
    };
    let review = reviews(&split_report);
    assert!(review["acceptance"].is_null());
    let answer = json!([{"finding_id":review["id"],"fingerprint":review["fingerprint"],"reason":"listened to gap"}]);
    let review_id = review["id"].as_str().unwrap();
    let answer_for = |report: &Value| {
        report["acceptance"]["verdict"]["answers"]
            .as_array()
            .and_then(|answers| answers.iter().find(|a| a["finding_id"] == review_id))
            .cloned()
    };
    split_pause.edit["voices"]["b"]["edit"]["accepted_findings"] = answer.clone();
    assert!(answer_for(&split_pause.published().1).is_none());
    split_pause.edit["voices"]["a"]["edit"]["accepted_findings"] = answer;
    let accepted = split_pause.published().1;
    assert_eq!(accepted["build_id"], split_report["build_id"]);
    assert_eq!(answer_for(&accepted).unwrap()["reason"], "listened to gap");
    assert!(!accepted["reasons"]
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["detail"] == review_id));

    let mut blocked = Scene::new(
        json!([turn(A.0, "a", A.1), turn(B.0, "b", B.1), gap]),
        [vec![A], vec![B]],
        false,
    );
    blocked.edit["voices"]["a"]["se_anchors"] =
        json!({"se0001":{"kind":"program","block_id":A.0,"edge":"end"}});
    assert!(blocked
        .run("check", 4)
        .to_string()
        .contains("SpacingUnavailable"));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn publication_checks_gain_inputs_from_other_tracks_and_explicit_analysis() {
    let scene = Scene::new(
        json!([turn(A.0, "a", A.1), turn(B.0, "b", B.1)]),
        [vec![A], vec![B]],
        false,
    );
    let root = scene.root.path();
    let work = root.join("otohane.yaml");
    let mut config = fs::read_to_string(&work).unwrap();
    config.push_str("  - id: Tr2\n    voices:\n      a: {edit: Tr2-a.wav, reference_lufs: -24}\n      b: {edit: Tr2-b.wav, reference_lufs: -24}\n");
    fs::write(&work, config).unwrap();
    let mut settings = super::support::load_json(root.join("recording.json"));
    let maps = root.join("map-{track}-{speaker}/map.json");
    for speaker in ["a", "b"] {
        otohane_io::filesystem::clone_or_copy(
            &root.join(format!("{speaker}.wav")),
            &root.join(format!("Tr2-{speaker}.wav")),
            otohane_io::filesystem::CopyStrategy::Clone,
        )
        .unwrap();
        settings["tracks"][format!("Tr2:{speaker}")] =
            settings["tracks"][format!("Tr1:{speaker}")].clone();
    }
    fs::write(root.join("recording.json"), settings.to_string()).unwrap();
    scene.call(
        "analyze",
        &["--out".as_ref(), scene.analysis.as_os_str()],
        0,
    );
    for track in ["Tr1", "Tr2"] {
        let mut ledger = scene.edit.clone();
        ledger["track"] = json!(track);
        for speaker in ["a", "b"] {
            let out = root.join(format!("map-{track}-{speaker}"));
            scene.call(
                "map",
                &[
                    "--track".as_ref(),
                    track.as_ref(),
                    "--speaker".as_ref(),
                    speaker.as_ref(),
                    "--analysis".as_ref(),
                    scene.analysis.as_os_str(),
                    "--out".as_ref(),
                    out.as_os_str(),
                ],
                0,
            );
            let map = super::support::load_json(out.join("map.json"));
            ledger["voices"][speaker]["edit"] = keep_edit(&out, &map);
        }
        fs::write(root.join(format!("edit-{track}.json")), ledger.to_string()).unwrap();
    }
    let edit = root.join("edit-{track}.json");
    let build_args = [
        "--track".as_ref(),
        "Tr1".as_ref(),
        "--edit".as_ref(),
        edit.as_os_str(),
        "--map".as_ref(),
        maps.as_os_str(),
        "--analysis".as_ref(),
        scene.analysis.as_os_str(),
    ];
    let built = scene.call("build", &build_args, 2);
    let dir = super::support::artifact_path(&built, 0);
    let config = super::support::load_json(dir.join("analysis-config.json"));
    assert_eq!(config["work_gain"].as_object().unwrap().len(), 2);
    let current = scene.call("status", &["--track".as_ref(), "Tr1".as_ref()], 2);
    assert_eq!(super::support::artifact_path(&current, 0), dir);

    let report = dir.join("build-report.json");
    let empty_analysis = root.join("empty-analysis");
    fs::create_dir(&empty_analysis).unwrap();
    scene.call(
        "check",
        &[
            "--track".as_ref(),
            "Tr1".as_ref(),
            "--build-report".as_ref(),
            report.as_os_str(),
            "--analysis".as_ref(),
            empty_analysis.as_os_str(),
        ],
        4,
    );

    let mut draft_args = build_args.to_vec();
    draft_args.push("--draft".as_ref());
    let draft = scene.call("build", &draft_args, 0);
    assert!(draft["tracks"][0]["draft_mix_sha256"].is_string());

    let mut second = super::support::load_json(root.join("edit-Tr2.json"));
    second["voices"]["a"]["edit"]["segments"][0]["note"] = json!("companion ledger changed");
    fs::write(root.join("edit-Tr2.json"), second.to_string()).unwrap();
    let stale = scene.call("status", &["--track".as_ref(), "Tr1".as_ref()], 2);
    assert_eq!(stale["tracks"][0]["artifacts"], json!([]));
    assert_eq!(stale["tracks"][0]["reasons"][0]["kind"], "stale_inputs");
}
