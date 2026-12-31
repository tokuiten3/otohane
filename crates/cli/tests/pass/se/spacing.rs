use super::fixtures::{write_se_config, write_se_recording};
use crate::support::{
    analysis_at, analyze_and_map, asset, binary, os_args, prepare_catalog, read_json, recorded_cli,
    recorded_segments, script_line, script_match_evidence, test_envelope, two_readings,
    verified_pcm, verified_speech, voice_edit, voice_pass_options, write_json, write_wav,
    JsonFields, FRAMES,
};
use otohane_cli::pass;
use otohane_io::work::PreparedTrack;
use otohane_plan::edit_v3::{DropReasonV3, ReadyEditLedgerV3, SeAnchorRole, SeamCrossfadeV3};
use otohane_plan::interval::{DisjointSpans, SourceRange};
use serde_json::json;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn after_se_gap_requires_a_safe_boundary_and_renders_both_one_sided_fades() {
    use otohane_cli::workflow::{OutcomeReason, Status};
    use otohane_render::cutcheck::script::RecordedScriptMatch;

    use crate::support::write_wav_samples;

    let binary = binary();
    let temporary = tempfile::tempdir().unwrap();
    let work = temporary.path();
    write_se_config(work, "tracks: [Tr1]", false);
    fs::write(
        work.join("script.txt"),
        "まえのせりふです\n[SE: step]\nあとのせりふです\n",
    )
    .unwrap();
    fs::write(work.join("profile.json"), b"{}").unwrap();
    fs::write(work.join("catalog.json"), "local synthetic catalog").unwrap();
    let set_gap = |value: &str| {
        fs::write(
            work.join("labels.yaml"),
            format!("step:\n  asset: step\n  source_start_s: 0\n  source_end_s: 1.0\n  gain_db: -20\n  after_voice_gap_s: 0.05\n{value}"),
        )
        .unwrap();
    };
    set_gap("");
    write_wav(&work.join("step.wav"), false, 2_000.0, 48_000);
    write_wav_samples(&work.join("edit.wav"), |frame| {
        let level = match frame {
            48_000..50_880 => 20.0,
            0..100_000 | 144_000..146_400 | 335_040..FRAMES => 2_000.0,
            _ => 0.0,
        };
        (level * ((frame % 48) as f64 / 48.0 * std::f64::consts::TAU).sin()) as i16
    });
    let catalog = [asset(work, "step", FRAMES)];
    let prepared = || prepare_catalog(work, "Tr1", "synthetic", Some(&catalog));
    let track = prepared();
    let clock = track.snapshot.bundle().clock();
    let range = |start, end| SourceRange::from_values(clock, start, end).unwrap();
    let spans = |parts: &[(i64, i64)]| {
        DisjointSpans::new(clock, parts.iter().map(|&(s, e)| range(s, e)).collect()).unwrap()
    };
    let asr = verified_speech(
        &track,
        &[
            ("まえのせりふです", 20_000, 48_000),
            ("あとのせりふです", 48_000, 76_000),
        ],
    );
    let step_id = script_line(&track, 2).id.clone();
    let analysis_root = work.join("analysis");
    let empty = DisjointSpans::empty(clock);
    let analyze = |audible: &DisjointSpans<_>, protected: &DisjointSpans<_>, drops: &[_]| {
        let envelope = test_envelope(&track, |range| audible.contains(range).unwrap());
        let analysis_id = pass::analyze_recorded(
            &track,
            &asr,
            &envelope,
            audible,
            protected,
            Some(&empty),
            &analysis_root,
        )
        .unwrap();
        let archive = analysis_at(&track, &analysis_root, analysis_id);
        (
            analysis_id,
            voice_edit(&archive, drops, &[(&step_id, 48_000, SeAnchorRole::Point)]),
        )
    };
    let audible = spans(&[
        (0, 48_000),
        (50_880, 100_000),
        (144_000, 146_400),
        (335_040, FRAMES),
    ]);
    let protected = spans(&[(335_040, 336_480)]);
    let (analysis_id, ready) = analyze(&audible, &protected, &[]);
    let finish = |track: &PreparedTrack,
                  analysis_id,
                  split_points,
                  output: &Path,
                  edit: &ReadyEditLedgerV3,
                  recorded: Option<&RecordedScriptMatch>| {
        let mut options = voice_pass_options(work, &binary, output, clock);
        options.plan.split_points = split_points;
        options.recorded_script_match = recorded;
        pass::finish_edit(track, &analysis_root, analysis_id, edit, options, vec![])
    };
    let read = |path: &Path, name: &str| read_json(path.join(name));
    let mix_window_zero = |path: &Path, from: i64, to: i64| {
        let wave = path.join("mix.wav");
        let pcm = verified_pcm(&wave);
        let channels = pcm.info.channels as usize;
        (from..to).all(|frame| {
            (0..channels).all(|channel| pcm.samples[frame as usize * channels + channel] == 0.0)
        })
    };
    let placement_program = |path: &Path| {
        let placements = read(path, "se-placements.json");
        let items = placements["placements"].rows();
        assert_eq!(items.len(), 1, "{placements}");
        (
            items[0]["program"][0].as_i64().unwrap(),
            items[0]["program"][1].as_i64().unwrap(),
        )
    };
    let timeline_items = |path: &Path, kind: &str| {
        let timeline = read(path, "timeline.json");
        timeline["items"]
            .rows()
            .iter()
            .filter(|item| item["kind"] == kind)
            .cloned()
            .collect::<Vec<_>>()
    };
    let first_line = "まえのせりふです";
    let second_line = "あとのせりふです";
    let complete = |track: &PreparedTrack, output: &Path, second_start_s: f64| {
        let first = finish(track, analysis_id, vec![], output, &ready, None).unwrap();
        let first_path = first.artifact.unwrap();
        let first_report = read(&first_path, "build-report.json");
        let transcript = |start| two_readings(first_line, second_line, 0.42, start, 0.07);
        let (_, recorded) = script_match_evidence(
            &track.snapshot,
            first_report["timeline_sha256"].text(),
            first_report["checks"]["voice.cutcheck.script-match"]["pcm_sha256"].text(),
            &[(1, first_line), (3, second_line)],
            transcript(1.02),
            transcript(second_start_s),
        );
        let built = finish(track, analysis_id, vec![], output, &ready, Some(&recorded)).unwrap();
        assert_eq!(built.status, Status::Incomplete);
        assert_eq!(
            built.reasons,
            [OutcomeReason::RequiredUnmeasured(
                "voice.cutcheck.source-ctc-boundary".into()
            )]
        );
        built.artifact.unwrap()
    };
    let retained_hashes = |path: &Path| {
        let track = &read(path, "build-report.json")["gain"]["tracks"]["Tr1"];
        (
            track["retained_ir_sha256"].text().to_owned(),
            track["retained_pcm_sha256"].text().to_owned(),
        )
    };

    set_gap("  after_se_gap_s: 0.1\n");
    let opt_in = prepared();
    assert_eq!(opt_in.snapshot.identity(), track.snapshot.identity());
    assert_ne!(opt_in.build_settings_sha256, track.build_settings_sha256);
    let path_a = complete(&opt_in, &work.join("output-a"), 2.15);
    assert_eq!(placement_program(&path_a), (50_400, 98_400));
    let silence = timeline_items(&path_a, "silence");
    assert_eq!(silence.len(), 1, "{silence:?}");
    silence[0].assert_fields(json!({
        "program": [48_000, 103_200], "purpose": "se_spacing",
    }));
    let (_, cut) = analyze(
        &audible,
        &protected,
        &[(48_000, 48_480, DropReasonV3::Noise)],
    );
    let edit = cut.ledger();
    let declared = edit
        .clone()
        .with_seam_crossfades(vec![SeamCrossfadeV3 {
            left_segment: edit.segments()[0].id.clone(),
            right_segment: edit.segments()[2].id.clone(),
            before_ms: 0.0,
            after_ms: 5.0,
            note: None,
        }])
        .unwrap()
        .try_into()
        .unwrap();
    let rejected = finish(
        &opt_in,
        analysis_id,
        vec![],
        &work.join("output-crossfade-spacing"),
        &declared,
        None,
    )
    .unwrap_err();
    assert_eq!(rejected.status(), Status::NotRun);
    assert!(
        rejected
            .to_string()
            .contains("seam_crossfades require an adjacent voice-to-voice seam"),
        "{rejected}"
    );
    let voice = timeline_items(&path_a, "voice");
    let left = voice
        .iter()
        .find(|item| item["source"][0] == 0)
        .expect("left voice half");
    left.assert_fields(json!({
        "source": [0, 48_000], "program": [0, 48_000],
    }));
    let right = voice
        .iter()
        .find(|item| item["source"][0] == 48_000)
        .expect("split voice clip at the shared boundary");
    right.assert_fields(json!({
        "source": [48_000, 384_000], "program": [103_200, 439_200],
    }));
    assert!(mix_window_zero(&path_a, 48_500, 50_300));
    assert!(mix_window_zero(&path_a, 98_500, 103_000));
    assert!(
        !mix_window_zero(&path_a, 52_800, 57_600),
        "the SE itself renders inside the inserted gap"
    );
    let timeline = read(&path_a, "timeline.json");
    let seams = timeline["seams"].rows();
    let [out, into] = seams.as_slice() else {
        panic!("expected the two edges of the inserted gap: {seams:?}");
    };
    assert_eq!(out["kind"], "voice_to_silence");
    assert_eq!(
        out["transition"]["fade_out"]["program"],
        json!([44_736, 48_000])
    );
    assert!(out["transition"]["fade_in"].is_null());
    assert_eq!(into["kind"], "silence_to_voice");
    assert_eq!(
        into["transition"]["fade_in"]["program"],
        json!([103_200, 105_504])
    );
    assert!(into["transition"]["fade_out"].is_null());

    let voice_wav = path_a.join("soundcraft/voice.wav");
    let pcm = verified_pcm(&voice_wav);
    let sample = |frame: usize| pcm.samples[frame * pcm.info.channels as usize];
    assert_ne!(sample(46_367), 0.0);
    assert!(sample(47_999).abs() < sample(46_367).abs() * 0.03);
    assert_ne!(sample(104_364), 0.0);
    assert!(sample(103_212).abs() < sample(104_364).abs() * 0.03);

    let report_a = read(&path_a, "build-report.json");
    assert!(report_a["checks"]
        .as_object()
        .unwrap()
        .values()
        .all(|check| { check["check_id"] != "voice.gap.digital_zero_hole" }));
    let level_check = &report_a["checks"][format!("se.placement.level.se:{step_id}:0")];
    assert_eq!(level_check["state"], "measured", "{level_check}");
    let gain_a = report_a["gain"]["common_gain_db"].number();
    let retained_a = retained_hashes(&path_a);

    set_gap("");
    let unset = prepared();
    assert_eq!(unset.snapshot.identity(), track.snapshot.identity());
    let path_b = complete(&unset, &work.join("output-b"), 1.05);
    assert_eq!(placement_program(&path_b), (50_400, 98_400));
    let silence = timeline_items(&path_b, "silence");
    assert_eq!(silence.len(), 1, "{silence:?}");
    assert_eq!(silence[0]["program"], json!([48_000, 50_400]));
    let voice = timeline_items(&path_b, "voice");
    let right = voice
        .iter()
        .find(|item| item["source"][0] == 48_000)
        .expect("split voice clip at the shared boundary");
    right.assert_fields(json!({
        "source": [48_000, 384_000], "program": [50_400, 386_400],
    }));
    assert!(mix_window_zero(&path_b, 48_500, 50_300));
    assert!(
        !mix_window_zero(&path_b, 97_000, 100_500),
        "without after_se_gap_s the next dialogue overlaps the SE tail"
    );
    let report_b = read(&path_b, "build-report.json");
    assert_eq!(
        gain_a,
        report_b["gain"]["common_gain_db"].number(),
        "retained gain measurement is unchanged"
    );
    assert_eq!(
        retained_a,
        retained_hashes(&path_b),
        "retained voice IR and PCM are identical with or without the post gap"
    );

    let audible = audible.union(&spans(&[(48_000, 50_880)])).unwrap();
    let protected = protected.union(&spans(&[(47_520, 48_480)])).unwrap();
    let (unsafe_id, unsafe_edit) = analyze(&audible, &protected, &[]);
    for split in [false, true] {
        let output = work.join(format!("output-protected-{split}"));
        let built = finish(
            &opt_in,
            unsafe_id,
            split
                .then(|| clock.at(48_000).unwrap())
                .into_iter()
                .collect(),
            &output,
            &unsafe_edit,
            None,
        )
        .unwrap();
        assert_eq!(built.status, Status::Incomplete, "{:?}", built.reasons);
        let path = built.artifact.unwrap();
        assert!(timeline_items(&path, "silence").is_empty());
        assert_eq!(
            timeline_items(&path, "voice").len(),
            if split { 2 } else { 1 }
        );
        assert_eq!(placement_program(&path), (48_000, 96_000));
        let report = read(&path, "build-report.json");
        let check = &report["checks"][format!("se.plan.spacing.{step_id}")];
        assert!(
            check.to_string().contains("reselect the SE placement"),
            "{check}"
        );
    }
}

#[test]
#[ignore = "requires the real SoundCraft CLI"]
fn post_gap_requires_verified_following_but_not_for_terminal_cue() {
    use otohane_io::script::LineKind;

    let scenario = |script: &str, second_verified: bool| {
        let temporary = tempfile::tempdir().unwrap();
        let work = temporary.path();
        write_se_config(work, "tracks: [Tr1]", false);
        fs::write(work.join("script.txt"), script).unwrap();
        fs::write(work.join("profile.json"), b"{}").unwrap();
        fs::write(work.join("catalog.json"), "local synthetic catalog").unwrap();
        fs::write(
            work.join("labels.yaml"),
            "step: {asset: step, source_start_s: 0, source_end_s: 1.0, gain_db: -20, after_se_gap_s: 0}\n",
        )
        .unwrap();
        write_wav(&work.join("edit.wav"), false, 2_000.0, 100_000);
        write_wav(&work.join("step.wav"), false, 2_001.0, 48_000);
        let track = prepare_catalog(
            work,
            "Tr1",
            "synthetic",
            Some(&[asset(work, "step", FRAMES)]),
        );
        let mut segments = vec![("まえのせりふです", 20_000, 48_000, true)];
        if script.matches("あとのせりふです").count() == 1 {
            segments.push(("あとのせりふです", 48_000, 76_000, second_verified));
        }
        let step_id = track
            .script
            .lines
            .iter()
            .find(|line| matches!(line.kind, LineKind::Se { .. }))
            .unwrap()
            .id
            .clone();
        write_se_recording(
            work,
            recorded_segments(&segments),
            &["edit", "step"],
            &binary(),
            &[[335_040, 336_480]],
        );
        let home = work.join("cli-home");
        fs::create_dir_all(&home).unwrap();
        let cli =
            |verb: &str, args: &[&OsStr], expected| recorded_cli(&home, work, verb, args, expected);
        let analysis_root = work.join("public-analysis");
        let map_dir = work.join("map");
        let map = analyze_and_map(&cli, &analysis_root, &map_dir);
        let catalog = map_dir.join("map.json");
        let path = work.join("edit.json");
        let mut ledger = crate::support::keep_edit(&map_dir, &map);
        let point = crate::support::candidate_boundary(&map, 48_000);
        ledger["se_anchors"] = json!([{"se_key":step_id,"boundary_id":point,"role":"point"}]);
        if !second_verified {
            ledger["segments"][0]["lines"] = json!([map["dialogue_lines"][0]]);
            ledger["omitted_lines"] = json!([{
                "line_id": map["dialogue_lines"][1], "reason":"not_recorded", "note":"後の台詞の位置が確認できない",
            }]);
        }
        write_json(&path, &ledger);
        let args = os_args!["--edit", path, "--map", catalog];
        let check_code = if second_verified { 0 } else { 4 };
        let check = cli("check", &args, check_code);
        let build = cli("build", &args, if second_verified { 0 } else { 2 });
        (temporary, step_id, check, build)
    };

    let reason = "following dialogue has no verified retained start for SE timing";
    let (keep, step_id, check, build) =
        scenario("まえのせりふです\n[SE: step]\nあとのせりふです\n", false);
    let err = check["tracks"][0]["error"].text();
    assert!(
        err.contains(&format!("SE cue {step_id} on line 2: {reason}")),
        "{check}"
    );
    let review_id = format!("se.plan.spacing.{step_id}");
    assert!(
        build["reasons"]
            .rows()
            .iter()
            .any(|r| { r["kind"] == "review" && r["detail"] == review_id }),
        "{build}"
    );
    let artifact = std::path::Path::new(build["tracks"][0]["artifacts"][0].text());
    let output_check = read_json(artifact.join("output-check.json"));
    assert_eq!(
        output_check["checks"][&review_id]["findings"][0]["reason"], reason,
        "{output_check}"
    );
    drop(keep);

    let (_keep, step_id, check, build) = scenario("まえのせりふです\n[SE: step]\n", true);
    assert!(
        check["tracks"][0]["error"].is_null() || check["tracks"][0].get("error").is_none(),
        "{check}"
    );
    assert!(
        !build["reasons"].rows().iter().any(|r| {
            r["detail"].as_str() == Some(format!("se.plan.spacing.{step_id}").as_str())
        }),
        "{build}"
    );
}
