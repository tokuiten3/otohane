use super::support::*;
use otohane_plan::{
    interval::SourceRange,
    snapshot::{AudioRole, ContentHash},
};
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn excerpt_final_uses_original_script_and_only_the_master() {
    use std::ffi::OsStr;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = root.join("work");
    fs::create_dir(&work).unwrap();
    fs::write(work.join("otohane.yaml"), "schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1, Tr2]\nscript: script-{n}.txt\naudio: {edit: 'raw-{n}.wav', marker: marker.wav}\nse: {labels: missing.yaml}\n").unwrap();
    let script = work.join("script-2.txt");
    fs::write(&script, "[SE: bell 以降]\n台詞です\n").unwrap();
    let audio = root.join("master.wav");
    let frames = 96_001;
    write_frames(&audio, 1, frames, |_| 2048);
    write_wav(&work.join("marker.wav"), 2_000.0, 48_000);

    let save = |name: &str, value| write_json(root.join(name), &value);
    save(
        "asr.json",
        recorded_verified(file_sha(&audio), frames, &[("台詞です", 24000, 48000)]),
    );
    save(
        "recording.json",
        replay_recording(json!({"Tr2":{"asr":"asr.json"}})),
    );
    save(
        "selection.json",
        json!({
            "schema":"otohane.excerpt-selection.v1","script_sha256":file_sha(&script),
            "clips":[{"id":"speech","from":2,"to":2},{"id":"cue","from":1,"to":2},
                     {"id":"whole","from":"start","to":"end"}]
        }),
    );
    let out = root.join("clips");
    let selection = root.join("selection.json");
    let command = recording_env_command(root.join("recording.json"));
    let args: &[&OsStr] = &os_args![
        "--track",
        "Tr2",
        "--from",
        "final",
        "--audio",
        audio,
        "--selection",
        selection,
        "--out",
        out
    ];
    cli_report(command, root, &work, "excerpt", args, 2);
    let report = read_json(out.join("excerpt-report.json"));
    assert_eq!(report["script_sha256"], file_sha(&script));
    assert_eq!(report["audio"]["sha256"], file_sha(&audio));
    assert_fields(&report, json!({"status": "incomplete", "from": "final"}));
    assert_eq!(report["selection_sha256"], file_sha(&selection));
    assert_eq!(array(&report["clips"]).len(), 3);
    assert_fields(
        &report["clips"][0],
        json!({"id": "speech", "status": "published"}),
    );
    assert_fields(
        &report["clips"][1],
        json!({"id": "cue", "status": "not_made"}),
    );
    let clip = &report["clips"][0];
    let clip_sha = ContentHash::parse_hex(clip["sha256"].as_str().unwrap()).unwrap();
    let pcm = otohane_io::audio::read_verified_pcm24(&out.join("speech.wav"), clip_sha).unwrap();
    assert_eq!((pcm.info.sample_rate, pcm.info.channels), (RATE, 1));
    assert_eq!(Some(pcm.info.frames), clip["frames"].as_u64());
    assert_eq!(pcm.samples.first(), Some(&0.0));
    assert_eq!(pcm.samples.last(), Some(&0.0));
    assert_eq!(pcm.samples[pcm.samples.len() / 2], 2048.0 / 32_768.0);
    let whole = fs::read(out.join("whole.wav")).unwrap();
    assert_eq!(whole.len(), 44 + frames as usize * 3 + 1);
    assert_eq!(whole.last(), Some(&0));
    let (samples, remainder) = whole[44..whole.len() - 1].as_chunks::<3>();
    assert!(remainder.is_empty());
    assert!(samples.iter().all(|sample| *sample == [0, 0, 8]));
    assert_eq!(report["clips"][1]["reason"], "line_not_dialogue:1");
    assert!(!out.join("cue.wav").exists());
    let run_again = |expected| {
        cli_report(
            recording_env_command(root.join("recording.json")),
            root,
            &work,
            "excerpt",
            args,
            expected,
        )
    };
    let pending = out.join(".otohane-excerpt-pending");
    fs::create_dir(&pending).unwrap();
    let report_path = out.join("excerpt-report.json");
    let report_sha = file_sha(&report_path);
    fs::rename(&report_path, pending.join("excerpt-report.json")).unwrap();
    fs::rename(out.join("whole.wav"), pending.join("whole.wav")).unwrap();
    write_json(
        pending.join("publication.json"),
        &json!({
            "publish": [
                {"path":"speech.wav","sha256":clip_sha,"previous":null},
                {"path":"whole.wav","sha256":report["clips"][2]["sha256"],"previous":null},
                {"path":"excerpt-report.json","sha256":report_sha,"previous":null},
            ],
            "retire":[]
        }),
    );
    run_again(2);
    assert_eq!(read_json(&report_path), report);
    assert_eq!(fs::read(out.join("whole.wav")).unwrap(), whole);
    assert!(!pending.exists());

    let foreign = out.join("cue.wav");
    fs::write(&foreign, b"unrelated output").unwrap();
    let original_selection = fs::read(&selection).unwrap();
    let mut shorter = read_json(&selection);
    shorter["clips"].as_array_mut().unwrap().pop();
    write_json(&selection, &shorter);
    run_again(4);
    assert_eq!(fs::read(&foreign).unwrap(), b"unrelated output");
    assert_eq!(fs::read(out.join("whole.wav")).unwrap(), whole);
    assert_eq!(read_json(&report_path), report);
    fs::remove_file(foreign).unwrap();
    fs::write(&selection, original_selection).unwrap();
    fs::write(out.join("whole.wav"), b"replacement").unwrap();
    run_again(4);
    assert_eq!(fs::read(out.join("whole.wav")).unwrap(), b"replacement");
    assert_eq!(read_json(&report_path), report);
    assert!(!work.join("build").exists());
}

#[test]
fn excerpt_final_avoids_sounding_audio_in_both_stereo_phases() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let lines = ["おはようございます", "こんにちは", "おやすみなさい"];
    let dialogue = [[9_600, 28_800], [196_800, 220_800], [247_200, 271_200]];
    let tone = 110_880..121_920;
    let frames = 6 * i64::from(RATE);
    let audio = root.join("edit.wav");
    write_stereo_frames(&audio, frames, |frame| {
        let amplitude = if tone.contains(&frame) {
            0.17
        } else if dialogue.iter().any(|&[lo, hi]| (lo..hi).contains(&frame)) {
            0.10
        } else {
            0.0
        };
        let phase = std::f64::consts::TAU * (frame % 96) as f64 / 96.0;
        (phase.sin() * amplitude * 32_768.0).round() as i16
    });
    for invert_right in [false, true] {
        if invert_right {
            set_right_channel(&audio, |_, left| -left);
        }
        let report = run_final_lines(root, &lines, &dialogue.map(Some), frames, "2-2", 0);
        let start = &report["clips"][0]["start"];
        assert_eq!(
            start["frame"], 109_920,
            "inverted right = {invert_right}: {start}"
        );
        assert_eq!(start["quiet"], true);
        assert_eq!(start["level_db"], -200.0);
    }
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn excerpt_build_report_does_not_accept_review() {
    use std::ffi::OsStr;

    let binary = binary();
    let first = "あしたはいいてんきですね";
    let second = "それではまたあいましょう";
    let fixture = Fixture::with(FixtureSpec {
        write_edit: &|path, _| write_continuous_wav(path),
        prepare: &|work| {
            fs::write(work.join("script.txt"), format!("{first}\n{second}\n")).unwrap();
            prepared(work)
        },
        ..Default::default()
    });
    let root = fixture.root.path();
    let snapshot = &fixture.track.snapshot;
    assert!(snapshot.audio(AudioRole::Marker).is_none());
    let bounds = |range: SourceRange| [range.start().value(), range.end().value()];

    let mut asr = recorded_verified(
        snapshot.audio(AudioRole::Edit).unwrap().sha256().to_hex(),
        FRAMES,
        &SCRIPT_READS,
    );
    asr["unplaced_ranges"] = json!([]);
    write_json(root.join("recorded-asr.json"), &asr);
    let settings_file = root.join("recording.json");
    let mut settings = recording_inputs(
        binary,
        json!({"Tr1":{
            "asr":"recorded-asr.json","protected":fixture.protected.spans().iter().copied().map(bounds).collect::<Vec<_>>()
        }}),
    );
    let save = |settings: &serde_json::Value| write_json(&settings_file, settings);
    save(&settings);
    let home = root.join("temporary-home");
    fs::create_dir(&home).unwrap();
    let run = |verb: &str, args: &[&OsStr], expected: i32| {
        let command = recording_env_command(&settings_file);
        let report = cli_report(command, &home, root, verb, args, expected);
        if verb != "map" {
            assert_eq!(report["exit_code"], expected);
        }
        report
    };
    let analysis_root = root.join("public-analysis");
    run("analyze", &os_args!["--out", analysis_root], 0);
    let latest = |base: &Path| -> String {
        read_json(base.join("synthetic_Tr1/latest.json"))
            .as_str()
            .unwrap()
            .to_owned()
    };
    let analysis_id = latest(&analysis_root);
    let map_dir = root.join("map");
    let map = run(
        "map",
        &os_args![
            "--track",
            "Tr1",
            "--analysis",
            analysis_root,
            "--out",
            map_dir
        ],
        0,
    );
    let catalog = map_dir.join("map.json");
    let edit = root.join("edit.json");
    write_json(&edit, &keep_edit(&map_dir, &map));
    let build_args = os_args!["--track", "Tr1", "--edit", edit, "--map", catalog];
    run("check", &build_args, 0);
    let unmeasured = run("build", &build_args, 2);
    let render = read_json(artifact_path(&unmeasured).join("build-report.json"));
    let times: Vec<_> = (0..first.chars().count())
        .map(|i| 0.2 + i as f64 / 20.0)
        .chain((0..second.chars().count()).map(|i| 7.0 + i as f64 / 20.0))
        .collect();
    let transcript = json!({"text":format!("{first}{second}"),"times":times});
    let (recorded_bytes, _) = script_match_evidence(
        snapshot,
        render["timeline_sha256"].as_str().unwrap(),
        render["checks"]["voice.geometry"]["pcm_sha256"]
            .as_str()
            .unwrap(),
        &[(1, first), (2, second)],
        transcript.clone(),
        transcript,
    );
    fs::write(root.join("cutcheck-input.json"), recorded_bytes).unwrap();
    settings["tracks"]["Tr1"]["script_match"] = json!("cutcheck-input.json");
    save(&settings);

    let built = run("build", &build_args, 2);
    let artifact = artifact_path(&built);
    let report_file = artifact.join("build-report.json");
    let seal_file = artifact.join("build-report.sha256");
    let report = read_json(&report_file);
    for (key, check) in report["checks"].as_object().unwrap() {
        if check["required"] == true {
            assert_eq!(check["state"], "measured", "{key}");
        }
    }
    let reasons = array(&built["tracks"][0]["reasons"]);
    assert!(!reasons.is_empty());
    assert!(
        reasons.iter().all(|reason| reason["kind"] == "review"),
        "{reasons:?}"
    );
    let script_check = &report["checks"]["voice.script_check"];
    assert_eq!(script_check["state"], "measured");
    let findings = array(&script_check["findings"]);
    assert!(!findings.is_empty());
    assert!(findings
        .iter()
        .all(|finding| finding["severity"] == "review"));
    assert!(array(&script_check["value"])
        .iter()
        .flat_map(|item| item["utterances"].as_array().cloned().unwrap_or_default())
        .any(|utterance| utterance["retained_fraction"] == 1.0));
    let review_findings: Vec<_> = report["checks"]
        .as_object()
        .unwrap()
        .values()
        .flat_map(|check| check["findings"].as_array().cloned().unwrap_or_default())
        .filter(|finding| finding["severity"] == "review")
        .collect();
    assert_eq!(review_findings.len(), reasons.len());

    let report_bytes = fs::read(&report_file).unwrap();
    let seal = fs::read(&seal_file).unwrap();
    let original = fs::read(&edit).unwrap();
    let mut accepted: serde_json::Value = serde_json::from_slice(&original).unwrap();
    accepted["accepted_findings"] = json!(review_findings
        .iter()
        .map(|finding| acceptance(finding, "公開状態の照合で指摘を受領"))
        .collect::<Vec<_>>());
    let accepted_bytes = serde_json::to_vec(&accepted).unwrap();
    fs::write(&edit, &accepted_bytes).unwrap();
    let excerpt = |out: &Path, expected: i32| {
        let command = recording_env_command(&settings_file);
        cli_report(
            command,
            &home,
            root,
            "excerpt",
            &os_args![
                "--track",
                "Tr1",
                "--from",
                "build",
                "--build-report",
                report_file,
                "--lines",
                "start-end",
                "--out",
                out
            ],
            expected,
        )
    };

    let before_check = root.join("excerpt-before-check");
    excerpt(&before_check, 4);
    assert_eq!(fs::read(&report_file).unwrap(), report_bytes);
    assert_eq!(fs::read(&seal_file).unwrap(), seal);
    assert_eq!(
        fs::read_dir(&before_check)
            .map(|dir| dir.count())
            .unwrap_or(0),
        0
    );

    let check_args = os_args![
        "--track",
        "Tr1",
        "--build-report",
        report_file,
        "--edit",
        edit
    ];
    run("check", &check_args, 0);
    let checked_bytes = fs::read(&report_file).unwrap();
    let checked_seal = fs::read(&seal_file).unwrap();
    let checked: serde_json::Value = serde_json::from_slice(&checked_bytes).unwrap();
    assert_eq!(checked["status"], "complete");
    assert!(checked["acceptance"].is_object());
    assert_eq!(checked_seal, seal);

    let published = root.join("excerpt-after-check");
    excerpt(&published, 0);
    let excerpt_report = read_json(published.join("excerpt-report.json"));
    assert_eq!(excerpt_report["clips"][0]["status"], "published");
    let wave = published.join(excerpt_report["clips"][0]["file"].as_str().unwrap());
    let original_wave = fs::read(&wave).unwrap();
    excerpt(&published, 0);
    assert_eq!(fs::read(&wave).unwrap(), original_wave);

    fs::write(&wave, b"foreign replacement").unwrap();
    excerpt(&published, 4);
    assert_eq!(fs::read(&wave).unwrap(), b"foreign replacement");
    assert_eq!(
        read_json(published.join("excerpt-report.json")),
        excerpt_report
    );

    let foreign = root.join("excerpt-unowned");
    fs::create_dir(&foreign).unwrap();
    let foreign_wave = foreign.join(wave.file_name().unwrap());
    fs::write(&foreign_wave, &original_wave).unwrap();
    excerpt(&foreign, 4);
    assert_eq!(fs::read(foreign_wave).unwrap(), original_wave);
    assert!(!foreign.join("excerpt-report.json").exists());
    assert_eq!(fs::read(&report_file).unwrap(), checked_bytes);
    assert_eq!(fs::read(&seal_file).unwrap(), checked_seal);

    fs::write(&edit, original).unwrap();
    excerpt(&root.join("excerpt-withdrawn"), 4);
    assert_eq!(fs::read(&report_file).unwrap(), checked_bytes);
    assert_eq!(fs::read(&seal_file).unwrap(), checked_seal);

    fs::write(&edit, &accepted_bytes).unwrap();
    settings["tracks"]["Tr1"]["confirmed_clean"] = json!([[96_000, 96_960]]);
    save(&settings);
    run("analyze", &os_args!["--out", analysis_root], 0);
    let advanced = latest(&analysis_root);
    assert_ne!(advanced, analysis_id);

    let historical = root.join("excerpt-historical-report");
    excerpt(&historical, 0);
    assert_eq!(
        read_json(historical.join("excerpt-report.json"))["analysis_id"],
        analysis_id
    );
    assert_eq!(fs::read(&report_file).unwrap(), checked_bytes);
    assert_eq!(fs::read(&seal_file).unwrap(), checked_seal);
    let rechecked = run("check", &check_args, 0);
    assert_eq!(
        fs::canonicalize(rechecked["tracks"][0]["artifacts"][0].as_str().unwrap()).unwrap(),
        fs::canonicalize(&artifact).unwrap()
    );
    assert_eq!(fs::read(&report_file).unwrap(), checked_bytes);
}

fn excerpt_final_lines(
    root: &Path,
    lines: &[&str],
    ranges: &[Option<[i64; 2]>],
    frames: i64,
    sample: impl FnMut(i64) -> i16,
    selected: &str,
    expected: i32,
) -> serde_json::Value {
    write_stereo_frames(&root.join("edit.wav"), frames, sample);
    run_final_lines(root, lines, ranges, frames, selected, expected)
}
fn run_final_lines(
    root: &Path,
    lines: &[&str],
    ranges: &[Option<[i64; 2]>],
    frames: i64,
    selected: &str,
    expected: i32,
) -> serde_json::Value {
    use std::ffi::OsStr;

    fs::write(root.join("script.txt"), lines.join("\n")).unwrap();
    synthetic_work(root, "edit.wav");
    let recording = root.join("recording.json");
    write_json(
        &recording,
        &replay_recording(json!({"Tr1": {"asr": "asr.json"}})),
    );
    let audio = root.join("edit.wav");
    let segments: Vec<_> = lines
        .iter()
        .zip(ranges)
        .filter_map(|(text, range)| {
            range.map(|range| json!({"text": text, "range": range, "position_verified": true}))
        })
        .collect();
    write_json(
        root.join("asr.json"),
        &recorded_asr_frames(file_sha(&audio), frames, json!(segments)),
    );
    let out = root.join("clips");
    let command = recording_env_command(&recording);
    let args: &[&OsStr] = &os_args![
        "--track", "Tr1", "--from", "final", "--audio", audio, "--lines", selected, "--out", out
    ];
    cli_report(command, root, root, "excerpt", args, expected);
    read_json(out.join("excerpt-report.json"))
}

fn tone(ranges: &[[i64; 2]]) -> impl Fn(i64) -> i16 + '_ {
    move |frame| {
        let Some(index) = ranges
            .iter()
            .position(|&[lo, hi]| (lo..hi).contains(&frame))
        else {
            return 0;
        };
        let period = [96.0, 61.0, 137.0][index % 3];
        let phase = std::f64::consts::TAU * frame as f64 / period;
        (phase.sin() * 0.2 * 32_768.0).round() as i16
    }
}

#[test]
fn excerpt_final_keeps_a_short_reply_whole_between_close_lines() {
    let silence = 480;
    for reply in [3_840, 5_760, 11_520] {
        let dir = tempfile::tempdir().unwrap();
        let second = [48_000 + silence, 48_000 + silence + reply];
        let ranges = [
            [9_600, 48_000],
            second,
            [second[1] + silence, second[1] + silence + 24_000],
        ];
        let frames = ranges[2][1] + 9_600;
        let report = excerpt_final_lines(
            dir.path(),
            &["おはようございます", "はい", "おやすみなさい"],
            &ranges.map(Some),
            frames,
            tone(&ranges),
            "2-2",
            0,
        );
        let clip = &report["clips"][0];
        assert_eq!(clip["status"], "published", "reply {reply}: {clip}");
        let (start, end) = (
            clip["start"]["frame"].as_i64().unwrap(),
            clip["end"]["frame"].as_i64().unwrap(),
        );
        let (fade_in, fade_out) = (
            clip["start"]["fade"]["frames"].as_i64().unwrap(),
            clip["end"]["fade"]["frames"].as_i64().unwrap(),
        );
        assert!(start + fade_in <= second[0], "reply {reply}: {clip}");
        assert!(second[1] <= end - fade_out, "reply {reply}: {clip}");
        let sha = ContentHash::parse_hex(clip["sha256"].as_str().unwrap()).unwrap();
        let file = dir
            .path()
            .join("clips")
            .join(clip["file"].as_str().unwrap());
        let pcm = otohane_io::audio::read_verified_pcm24(&file, sha).unwrap();
        let sample = tone(&ranges);
        for frame in second[0]..second[1] {
            let expected = f64::from(sample(frame)) / 32_768.0;
            let index = ((frame - start) * 2) as usize;
            assert_eq!(pcm.samples[index], expected, "reply {reply} frame {frame}");
        }
    }
}

#[test]
fn excerpt_final_does_not_publish_a_clip_missing_an_inner_line() {
    let dir = tempfile::tempdir().unwrap();
    let ranges = [[19_200, 48_000], [211_200, 240_000]];
    let report = excerpt_final_lines(
        dir.path(),
        &["おはようございます", "こんにちは", "おやすみなさい"],
        &[Some(ranges[0]), None, Some(ranges[1])],
        6 * i64::from(RATE),
        tone(&ranges),
        "1-3",
        2,
    );
    assert_eq!(report["status"], "incomplete");
    let clip = &report["clips"][0];
    assert_eq!(clip["status"], "review", "{clip}");
    assert_eq!(
        clip["review"],
        json!([{"edge": "inside", "unconfirmed_lines": [],
                "missing_lines": [{"line": 2, "reason": "no_read"}]}])
    );
}

#[test]
fn excerpt_report_preserves_selection_and_reason_order() {
    use std::ffi::OsStr;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let ranges = [[19200, 48000], [90000, 120000], [211200, 240000]];
    excerpt_final_lines(
        root,
        &[
            "おはようございます",
            "こんにちは",
            "こんばんは",
            "おやすみなさい",
        ],
        &[Some(ranges[0]), Some(ranges[1]), None, Some(ranges[2])],
        6 * i64::from(RATE),
        tone(&ranges),
        "1-3",
        2,
    );
    let selection = root.join("selection.json");
    write_json(
        &selection,
        &json!({"schema":"otohane.excerpt-selection.v1","script_sha256":file_sha(&root.join("script.txt")),"clips":[{"id":"first","from":1,"to":1},{"id":"missing","from":3,"to":3},{"id":"review","from":1,"to":4}]}),
    );
    let audio = root.join("edit.wav");
    let out = root.join("multiple");
    let command = recording_env_command(root.join("recording.json"));
    let args: &[&OsStr] = &os_args![
        "--track",
        "Tr1",
        "--from",
        "final",
        "--audio",
        audio,
        "--selection",
        selection,
        "--out",
        out
    ];
    let result = cli_report(command, root, root, "excerpt", args, 2);
    let doc = read_json(out.join("excerpt-report.json"));
    assert_eq!(
        array(&doc["clips"])
            .iter()
            .map(|row| (row["id"].as_str().unwrap(), row["status"].as_str().unwrap()))
            .collect::<Vec<_>>(),
        [
            ("first", "published"),
            ("missing", "not_made"),
            ("review", "review")
        ]
    );
    assert_eq!(
        result["reasons"],
        json!([{"kind":"required_missing","detail":"excerpt.missing.line_unpositioned:3:no_read"},{"kind":"review","detail":"excerpt.review.inner_line_missing:3"}])
    );
}

#[test]
fn excerpt_final_asks_review_when_lines_abut_without_fade_room() {
    for gap in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let ranges = [[9_600, 48_000], [48_000 + gap, 60_000], [84_000, 108_000]];
        let report = excerpt_final_lines(
            dir.path(),
            &["おはようございます", "はい", "おやすみなさい"],
            &ranges.map(Some),
            ranges[2][1] + 9_600,
            tone(&ranges),
            "2-2",
            2,
        );
        let clip = &report["clips"][0];
        assert_eq!(clip["status"], "review", "{clip}");
        assert_eq!(clip["start"]["frame"], 48_000);
        assert_eq!(clip["start"]["fade"]["frames"], 0);
        assert_eq!(
            clip["review"],
            json!([{"edge": "start", "no_fade_room": true}])
        );
    }
}
