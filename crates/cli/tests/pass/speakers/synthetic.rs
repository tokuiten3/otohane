use super::{turn, Scene, SceneOptions, END};
use crate::support::{
    analyze_and_map, binary, keep_edit, os_args, public_cli, public_report, recorded_cli,
    recorded_segments, recorded_tracks, recording_command, write_frames, write_json, LedgerMutator,
};
use serde_json::{json, Value};
use std::{fs, path::Path, process::Command};

fn single_speaker(root: &Path, renderer: &Path) {
    let text = "みずをいれます";
    fs::write(root.join("otohane.yaml"), "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav}\n").unwrap();
    fs::write(root.join("script.txt"), text).unwrap();
    write_frames(&root.join("edit.wav"), 2, END, |frame| {
        let t = frame as f64 / 48000.;
        (2400. * (std::f64::consts::TAU * (240. * t + 80. * t * t)).sin()) as i16
    });
    let settings = recorded_tracks(
        root,
        renderer,
        "asr.json",
        &["Tr1"],
        recorded_segments(&[(text, 12000, 132000, true)]),
        END,
    );
    write_json(root.join("recording.json"), &settings);
    let analysis = root.join("analysis");
    let map = root.join("map");
    let catalog = analyze_and_map(
        &|verb, args, exit| recorded_cli(root, root, verb, args, exit),
        &analysis,
        &map,
    );
    let edit = root.join("edit.json");
    write_json(&edit, &keep_edit(&map, &catalog));
    assert_eq!(catalog["dialogue_lines"].as_array().unwrap().len(), 1);
    recorded_cli(
        root,
        root,
        "check",
        &os_args![
            "--analysis",
            analysis,
            "--map",
            map.join("map.json"),
            "--edit",
            edit
        ],
        0,
    );
}

#[test]
fn synthetic_single_speaker() {
    let dir = tempfile::tempdir().unwrap();
    single_speaker(dir.path(), Path::new("unused"));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn synthetic_single_speaker_stage_timing() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    single_speaker(root, &binary());
    let build = |enabled: bool| {
        let mut cmd = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), root);
        cmd.env_remove("OTOHANE_STAGE_TIMING")
            .env("OTOHANE_BUILD_CACHE", "off");
        if enabled {
            cmd.env("OTOHANE_STAGE_TIMING", "1");
        }
        public_cli(
            cmd,
            root,
            root,
            "build",
            &os_args![
                "--analysis",
                root.join("analysis"),
                "--map",
                root.join("map/map.json"),
                "--edit",
                root.join("edit.json")
            ],
        )
    };
    let plain = build(false);
    assert!(plain.stderr.is_empty());
    let baseline = public_report(plain, "build", 2);
    let timed = build(true);
    let events: Vec<Value> = std::str::from_utf8(&timed.stderr)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    for stage in [
        "build",
        "soundcraft_session",
        "read_verified_pcm24_voice",
        "physical_qc",
        "cutcheck_alignment",
        "publish_report",
    ] {
        let event = events
            .iter()
            .find(|event| event["stage"] == stage)
            .unwrap_or_else(|| panic!("missing {stage}: {events:?}"));
        assert_eq!(event["schema"], "otohane.stage-timing.v1");
        assert!(event["maxrss_bytes"].as_u64().unwrap() > 0);
        assert!(event["elapsed_ms"].as_f64().unwrap() >= 0.);
    }
    assert_eq!(baseline, public_report(timed, "build", 2));
}

fn alternating_then_unison(renderer: &Path) -> Scene {
    let split = 72001;
    let mut scene = Scene::with(
        json!([
            turn("b0001","a","あおです"), turn("b0002","b","しろです"),
            {"kind":"unison","id":"b0003","sync":"per_line_speech_onset",
             "lines":[{"id":"b0004","voices":{"a":{"id":"b0005","text":"そらです"},
                                                "b":{"id":"b0006","text":"そらです"}}}]}
        ]),
        [
            vec![
                ("b0001", "あおです", [12000, 48000], split),
                ("b0005", "そらです", [84000, 132000], END),
            ],
            vec![
                ("b0002", "しろです", [12000, 48000], split),
                ("b0006", "そらです", [96000, 132000], END),
            ],
        ],
        SceneOptions {
            renderer: Some(renderer),
            ..Default::default()
        },
    );
    scene.edit["voices"]["a"]["edit"].mint(split);
    scene
}

#[test]
fn synthetic_single_voice_edit_v4() {
    let mut scene = Scene::with(
        json!([
            turn("b0001", "a", "あおです"),
            turn("b0002", "a", "しろです")
        ]),
        [
            vec![
                ("b0001", "あおです", [12000, 48000], 72000),
                ("b0002", "しろです", [84000, 132000], END),
            ],
            vec![],
        ],
        SceneOptions {
            renderer: Some(Path::new("unused")),
            ..Default::default()
        },
    );
    scene.run("check", 0);
    let allocations = &mut scene.edit["voices"]["a"]["allocations"];
    allocations[0]["utterance_id"] = json!("b0002");
    allocations[1]["utterance_id"] = json!("b0001");
    assert!(scene.run("check", 4).to_string().contains("order reversed"));
}

#[test]
fn synthetic_pickup_take_follows_its_declared_playback_order() {
    let mut scene = Scene::with(
        json!([
            turn("b0001", "a", "あおです"),
            turn("b0002", "a", "しろです")
        ]),
        [
            vec![
                ("b0002", "しろです", [12000, 48000], 72000),
                ("b0001", "あおです", [84000, 132000], END),
            ],
            vec![],
        ],
        SceneOptions {
            renderer: Some(Path::new("unused")),
            ..Default::default()
        },
    );
    let lane = &mut scene.edit["voices"]["a"];
    let cut = lane["edit"].mint(72000);
    let mut later = lane["edit"]["segments"][0].clone();
    later["id"] = json!("pickup");
    later["start"] = cut.clone();
    later["lines"] = json!(["b0001"]);
    later["order"] = json!(1);
    lane["edit"].segment(0, json!({"end":cut,"lines":["b0002"],"order":2}));
    lane["edit"]["segments"].as_array_mut().unwrap().push(later);
    lane["allocations"][1]["segment"] = json!("pickup");
    scene.run("check", 0);
    let segments = &mut scene.edit["voices"]["a"]["edit"]["segments"];
    segments[0]["order"] = json!(1);
    segments[1]["order"] = json!(2);
    assert!(scene.run("check", 4).to_string().contains("order reversed"));
}

#[test]
fn single_voice_drop_facts_are_verified_for_edit_v4() {
    let mut scene = Scene::with(
        json!([turn("b0001", "a", "あおです")]),
        [vec![("b0001", "あおです", [12000, 48000], 72000)], vec![]],
        SceneOptions {
            renderer: Some(Path::new("unused")),
            ..Default::default()
        },
    );
    let lane = &mut scene.edit["voices"]["a"];
    let cut = lane["edit"].mint(72000);
    let end = lane["edit"]["segments"][0]["end"].clone();
    lane["edit"].segment(0, json!({"end":cut}));
    lane["edit"]["segments"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id":"tail","kind":"drop","start":cut,"end":end,"reason":"wait"}));
    let root = scene.root.path().to_owned();
    fs::write(root.join("edit.json"), scene.edit.to_string()).unwrap();
    let run = |args: &[&str]| {
        let result = Command::new(env!("CARGO_BIN_EXE_otohane"))
            .args(args)
            .arg("--json")
            .current_dir(&root)
            .env("HOME", &root)
            .env("OTOHANE_HOME", root.join(".otohane"))
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let drop_pack = run(&[
        "pack",
        "drop",
        ".",
        "--track",
        "Tr1",
        "--speaker",
        "a",
        "--edit",
        "edit.json",
        "--segment",
        "tail",
        "--out",
        "drop-pack",
    ]);
    let pack_doc: Value =
        serde_json::from_slice(&fs::read(root.join("drop-pack/pack.json")).unwrap()).unwrap();
    let item = &pack_doc["items"][0];
    fs::write(
        root.join("verdicts.json"),
        json!({
            "pack_sha256": drop_pack["pack_sha256"],
            "verdicts": [{
                "item_id": item["item_id"],
                "segment_id": item["segment_id"],
                "source_range": item["source_range"],
                "clip_wav_sha256": item["clip_wav_sha256"],
                "class": "performance",
                "confidence": "high"
            }]
        })
        .to_string(),
    )
    .unwrap();
    let attested = run(&[
        "attest",
        "--pack",
        "drop-pack",
        "--verdicts",
        "verdicts.json",
        "--owner-confirm",
        "--out",
        "drop-facts.json",
    ]);
    assert_eq!(attested["authority"], "owner_confirmed");
    let facts: Value =
        serde_json::from_slice(&fs::read(root.join("drop-facts.json")).unwrap()).unwrap();
    assert_eq!(facts["facts"][0]["authority"], "owner_confirmed");
    assert_eq!(facts["facts"][0]["class"], "performance");
}

#[test]
fn propose_writes_one_v4_container_or_an_explicit_lane_draft() {
    let mut scene = alternating_then_unison(Path::new("unused"));
    let root = scene.root.path().to_owned();
    let analysis = scene.analysis.clone();
    let propose = |extra: &[&str], out: &str| {
        let result = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), &root)
            .current_dir(&root)
            .args(["propose", ".", "--track", "Tr1", "--analysis"])
            .arg(&analysis)
            .args(extra)
            .args(["--out", out, "--json"])
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&result.stdout).unwrap();
        (result.status.success(), report)
    };
    let (success, proposed) = propose(
        &["--map", "a=map-a/map.json", "--map", "b=map-b/map.json"],
        "proposed.json",
    );
    assert!(success, "{proposed}");
    assert_eq!(proposed["output"], "edit_v4");
    let edit = crate::support::read_json(root.join("proposed.json"));
    assert_eq!(edit["schema"], "otohane.edit.v4");
    for speaker in ["a", "b"] {
        let lane = &edit["voices"][speaker];
        assert_eq!(lane["allocations"].as_array().unwrap().len(), 2);
        assert_eq!(lane["edit"]["schema"], "otohane.edit.v3");
    }
    scene.edit = edit;
    assert!(!scene.run("check", 2).to_string().contains("invalid_input"));

    assert!(!propose(&["--lane-draft", "--speaker", "a"], "lane-a.json").0);
    assert!(!propose(&["--speaker", "a"], "lane-b.json").0);
    assert!(!propose(&["--map", "map-a/map.json"], "ambiguous.json").0);
}

#[test]
fn synthetic_two_speaker_edit_v4() {
    let mut scene = alternating_then_unison(Path::new("unused"));
    scene.run("check", 0);
    scene.edit["voices"]["b"]["allocations"][1]["src_start"] = json!(72002);
    assert!(scene
        .run("check", 4)
        .to_string()
        .contains("allocation coverage"));
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn synthetic_alternating_then_unison_render() {
    let scene = alternating_then_unison(&binary());
    let (dir, report) = scene.published();
    let pack = Command::new(env!("CARGO_BIN_EXE_otohane"))
        .current_dir(scene.root.path())
        .env(
            "OTOHANE_RECORDING",
            scene.root.path().join("recording.json"),
        )
        .args(["pack", "mix", "--build-report"])
        .arg(dir.join("build-report.json"))
        .args(["--no-script", "--out", "mix-pack", "--json"])
        .output()
        .unwrap();
    assert!(pack.status.success(), "{pack:?}");
    let boundary =
        &report["speakers"]["measurements"]["a"]["checks"]["voice.cutcheck.source-ctc-boundary"];
    assert_eq!(boundary["state"], "unmeasured");
    assert_eq!(boundary["required"], true);
    for lane in report["speakers"]["measurements"]
        .as_object()
        .unwrap()
        .values()
    {
        let m1 = &lane["checks"]["voice.cutcheck.script-match"];
        assert_eq!(m1["state"], "out_of_scope");
        assert_eq!(m1["required"], false);
        assert!(m1["reason"].as_str().unwrap().contains("opt-in OFF"));
        assert!(m1["findings"].as_array().unwrap().is_empty());
    }
    let timeline =
        otohane_io::timeline_v3::Timeline::decode(&fs::read(dir.join("timeline.json")).unwrap())
            .unwrap();
    let a = &timeline.lanes["a"].clips;
    let b = &timeline.lanes["b"].clips;
    assert_eq!((a.len(), b.len()), (2, 2));
    let speech = |clip: &otohane_io::timeline_v3::Clip| {
        clip.speech[0].map(|frame| frame - clip.source[0] + clip.program[0])
    };
    assert!(speech(&a[0])[1] <= speech(&b[0])[0]);
    assert!(speech(&b[0])[1] <= speech(&a[1])[0]);
    assert_eq!(speech(&a[1])[0], speech(&b[1])[0]);
}
