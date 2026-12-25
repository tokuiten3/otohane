use super::fixtures::{
    build_artifact, finding, Case, Scenario, FIRST, FRAMES, NOT_RECORDED, SECOND,
};
use crate::support::{
    build_report, passing_verdicts, read_json as read, verified_pcm, write_json as write,
    JsonFields, LedgerMutator,
};
use otohane_io::audio::AudioReader;
use otohane_io::snapshot::hash_path;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

pub(super) fn ordinary_mono_voice_passes_input_check_and_renders_a_stereo_mix() {
    let case = Case::render_case(Scenario::MonoVoice);
    case.cli("check", &["--track", "Tr1"], 0);

    let artifact = build_artifact(&case.build_track(2));
    let mix = verified_pcm(&artifact.join("mix.wav"));
    assert_eq!(mix.info.sample_rate, 48_000);
    assert_eq!(mix.info.channels, 2);

    let raw_start = 36_000;
    let mut source = AudioReader::open(&case.root.path().join("edit.wav")).unwrap();
    assert_eq!(source.info().channels, 1);
    source.seek_frame(raw_start).unwrap();
    let mut original = [0.0; 4_800];
    assert_eq!(source.read_frames(&mut original).unwrap(), original.len());
    assert!(original.iter().any(|sample| sample.abs() > 0.01));

    let first = &read(artifact.join("timeline.json"))["items"][0];
    let offset = first["program"][0].as_i64().unwrap() - first["source"][0].as_i64().unwrap();
    let start = usize::try_from(raw_start as i64 + offset).unwrap() * 2;
    let window = &mix.samples[start..start + 2 * original.len()];
    let pan_gain = 10_f64.powf(-3.0 / 20.0);
    let voice_gain = 10_f64.powf(first["gain_db"].as_f64().unwrap() / 20.0);
    let max_error = window
        .as_chunks::<2>()
        .0
        .iter()
        .zip(original)
        .map(|(stereo, mono)| {
            assert_eq!(stereo[0], stereo[1]);
            (stereo[0] - mono * voice_gain * pan_gain).abs()
        })
        .fold(0.0_f64, f64::max);
    assert!(
        max_error <= 2.0 / 8_388_608.0,
        "mono center pan error: {max_error}"
    );
}

pub(super) fn draft_build_replaces_only_the_working_mix() {
    let case = Case::render_case(Scenario::Clean);
    let unheard_draft = [
        "--edit",
        "edit-{n}.json",
        "--map",
        "maps",
        "--track",
        "Tr1",
        "--draft",
    ];
    let draft_args = [&unheard_draft[..], &["--drop-heard", "facts-{n}.json"]].concat();
    let published = case.build_track(2);
    let build = Path::new(published["tracks"][0]["artifacts"][0].text());
    let output = build.parent().unwrap().parent().unwrap();
    let state = output.join(".otohane-v2");
    let pointer = state.join("synthetic_Tr1.json");
    let attempt = state.join("attempts/synthetic_Tr1.json");
    let before = (fs::read(&pointer).unwrap(), fs::read(&attempt).unwrap());
    let published_sha = hash_path(&build.join("mix.wav")).unwrap().to_hex();
    let pack = case
        .command()
        .args(["pack", "mix", "--build-report"])
        .arg(build.join("build-report.json"))
        .args(["--no-script", "--out", "mix-pack", "--json"])
        .output()
        .unwrap();
    assert!(pack.status.success(), "{pack:?}");
    let manifest = read(case.root.path().join("mix-pack").join("pack.json"));
    assert_eq!(manifest["mix_sha256"], published_sha);
    assert!(!manifest["sections"].rows().is_empty());

    let first = case.cli("build", &draft_args, 2);
    let track = &first["tracks"][0];
    let mix = Path::new(track["artifacts"][0].text());
    assert_eq!(mix, state.join("drafts/synthetic_Tr1.wav"));
    assert_eq!(track["draft_mix_sha256"], published_sha);
    assert_eq!(hash_path(mix).unwrap().to_hex(), published_sha);

    let mut edit = read(case.ledger(1));
    edit.segment(2, json!({"order": 2}))
        .segment(4, json!({"order": 3}));
    write(case.ledger(1), &edit);
    edit["segments"][3].fields_mut().remove("heard");
    write(case.ledger(1), &edit);
    let second = case.cli("build", &unheard_draft, 2);
    assert_eq!(second["tracks"][0]["draft"]["promotable"], false);
    assert!(second.to_string().contains("missing_heard"));
    assert!(second.to_string().contains("unverified_heard"));
    assert_eq!(second["tracks"][0]["artifacts"], track["artifacts"]);
    let changed = hash_path(mix).unwrap().to_hex();
    assert_ne!(changed, published_sha);
    assert_eq!(second["tracks"][0]["draft_mix_sha256"], changed);

    fs::write(case.ledger(1), b"invalid edit").unwrap();
    let failed = case.cli("build", &draft_args, 4);
    assert_eq!(failed["tracks"][0]["artifacts"], json!([]));
    assert_eq!(hash_path(mix).unwrap().to_hex(), changed);
    assert_eq!(fs::read_dir(mix.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(fs::read_dir(build.parent().unwrap()).unwrap().count(), 1);
    assert_eq!(
        hash_path(&build.join("mix.wav")).unwrap().to_hex(),
        published_sha
    );
    assert_eq!(
        (fs::read(pointer).unwrap(), fs::read(attempt).unwrap()),
        before
    );
}

pub(super) fn edit_build_publishes_reordered_voice_and_boundary_anchored_se() {
    let case = Case::render_case(Scenario::UnboundSpeech);
    let root = case.root.path();
    let baseline = read(case.ledger(1));
    let mut misplaced = baseline.clone();
    misplaced
        .segment(2, json!({"lines": baseline["segments"][4]["lines"]}))
        .segment(4, json!({"lines": []}));
    write(case.ledger(1), &misplaced);
    finding(
        &case.build_track(2)["tracks"][0],
        "dialogue_line_outside_use",
    );
    write(case.ledger(1), &baseline);
    let build = |code| build_artifact(&case.build_track(code));
    let first = build(2);
    let receipt = build_report(&first);
    case.record_script_match(&receipt, &[(2, FIRST), (5, SECOND), (8, NOT_RECORDED)], 5.5);
    let built = build(2);
    assert!(built.join("mix.wav").is_file());
    let timeline = read(built.join("timeline.json"));
    let source_ranges: Vec<_> = timeline["items"]
        .rows()
        .iter()
        .map(|item| item["source"].clone())
        .collect();
    assert_eq!(
        source_ranges,
        [
            json!([0, 96_000]),
            json!([240_000, FRAMES]),
            json!([144_000, 192_000])
        ]
    );
    let program = read(built.join("program-list.json"));
    assert_eq!(program["resolved_spans"][1]["borrowable_deletion"], true);
    assert_eq!(program["resolved_spans"][3]["borrowable_deletion"], false);
    let se = read(built.join("se-placements.json"));
    assert_eq!(se["placements"].rows().len(), 3);
    se["stops"][0].assert_fields(json!({
        "source_frame": 249_600, "program_stop_frame": 105_600,
    }));
    let report = built.join("build-report.json");
    let measured = read(&report);
    assert_eq!(measured["omitted_lines"], baseline["omitted_lines"]);
    assert_eq!(
        measured["edit_clip_ranges"]["chapter-001"],
        json!([[0, FRAMES]])
    );
    assert!(measured["gain"]["tracks"]["Tr2"]["decisions_sha256"].is_string());
    assert_eq!(
        read(built.join("cutcheck-result.json"))["metrics"]["m1"]["state"],
        "measured"
    );
    let check_args = [
        "--track",
        "Tr1",
        "--build-report",
        report.to_str().unwrap(),
        "--edit",
        "edit-{n}.json",
        "--drop-heard",
        "facts-{n}.json",
    ];
    let verify_args = Case::verify_args(root, &report, "verify");
    let verify = |ledger, answers, code| {
        let mut args = verify_args.clone();
        if let Some(path) = ledger {
            args.extend(["--edit", path]);
        }
        if answers {
            args.extend(["--answers", "verify-answers.json"]);
        }
        case.cli("verify", &args, code)
    };
    let error = |result: &Value, message| {
        assert!(result["error"].text().contains(message), "{result}");
    };
    verify(None, false, 2);
    let published_edit = built.join("edit.json");
    let bound = read(&published_edit);
    for (pointer, value) in [
        ("/segments/3/heard", json!("different-excerpt")),
        (
            "/se_anchors/0/boundary_id",
            bound["segments"][0]["end"].clone(),
        ),
    ] {
        let mut changed = bound.clone();
        *changed.pointer_mut(pointer).unwrap() = value;
        write(root.join("different-edit.json"), &changed);
        error(
            &verify(Some("different-edit.json"), false, 4),
            "build が束縛した編集台帳",
        );
    }
    let edit = published_edit.to_str();
    verify(edit, false, 2);
    let manifest = read(root.join("verify/manifest.json"));
    write(
        root.join("verify-answers.json"),
        &passing_verdicts(&manifest),
    );
    let incomplete = verify(edit, true, 2);
    assert_eq!(incomplete["missing_clip_ids"], json!([]));
    assert_eq!(
        incomplete["mechanical_checks"]["build_status"],
        "incomplete"
    );

    let unbound = measured["checks"]["voice.script_check"]["findings"]
        .rows()
        .iter()
        .find(|finding| {
            finding["id"]
                .text()
                .starts_with("voice.script_check.script_unbound.")
        })
        .unwrap_or_else(|| panic!("expected unbound review: {}", measured["reasons"]));
    assert_eq!(unbound["severity"], "review");
    let mut accepted = baseline.clone();
    accepted["accepted_findings"] = json!([{
        "finding_id":unbound["id"], "fingerprint":"incorrect", "reason":"アドリブを残す",
    }]);
    write(case.ledger(1), &accepted);
    let rejected = case.cli("check", &check_args, 4);
    error(
        &rejected["tracks"][0],
        "accept requires exact review finding",
    );
    assert_eq!(read(&report), measured);
    accepted["accepted_findings"][0]["fingerprint"] = unbound["fingerprint"].clone();
    write(case.ledger(1), &accepted);
    let checked = case.cli("check", &check_args, 0);
    let warning = finding(&checked["tracks"][0], "marker_inside_use");
    assert_eq!(warning["detail"]["blocking"], false);
    let promoted = read(&report);
    promoted.assert_fields(json!({
        "status": "complete", "build_id": measured["build_id"],
        "decisions_sha256": measured["decisions_sha256"],
    }));
    assert_eq!(
        promoted["acceptance"]["verdict"]["answers"],
        accepted["accepted_findings"]
    );
    assert!(promoted["report_sha256"].is_string());
    assert!(read(built.join("edit.json"))
        .get("accepted_findings")
        .is_none());

    let verified = verify(edit, true, 0);
    let checks = &verified["mechanical_checks"];
    checks.assert_fields(json!({
        "build_status": "complete", "omitted_lines": baseline["omitted_lines"],
        "edit_findings": [],
    }));
    checks["warnings"][0].assert_fields(json!({
        "kind": "MarkerInsideUse",
        "segment_id": warning["detail"]["finding"]["segment_id"],
    }));
    let report_bytes = fs::read(&report).unwrap();
    let mut tampered = promoted;
    tampered["acceptance"]["verdict"]["answers"][0]["reason"] = json!("改変");
    write(&report, &tampered);
    error(
        &verify(edit, true, 4),
        "updated verdict does not match its seal",
    );
    fs::write(&report, report_bytes).unwrap();

    accepted["accepted_findings"][0]["reason"] = json!("演技としてアドリブを残す");
    write(case.ledger(1), &accepted);
    assert_eq!(build(0), built);
    assert_eq!(
        read(&report)["acceptance"]["verdict"]["answers"],
        accepted["accepted_findings"]
    );
    let selected = &["--track", "Tr1"];
    case.cli("status", selected, 0);
    case.cli(
        "excerpt",
        &[
            "--track", "Tr1", "--from", "build", "--lines", "2-2", "--out", "excerpt",
        ],
        0,
    );
    assert!(root.join("excerpt/excerpt-report.json").is_file());
    let mut companion = read(case.ledger(2));
    companion["segments"][0]["note"] = json!("別の台帳版");
    write(case.ledger(2), &companion);
    case.cli("status", selected, 2);
}

pub(super) fn edit_v3_build_and_verify_use_the_adopted_retake() {
    let case = Case::render_case(Scenario::RetakeWithUnboundSpeech);
    let build = |code| build_artifact(&case.build_track(code));
    let first = build(0);
    let receipt = build_report(&first);
    let boundary = &receipt["checks"]["voice.cutcheck.source-ctc-boundary"];
    boundary.assert_fields(json!({"state": "measured", "required": true, "findings": []}));
    let edges = boundary["value"]["edges"].rows();
    assert_eq!(edges.len(), 4, "{boundary}");
    assert!(edges.iter().all(|edge| edge["crossing"].is_null()));
    case.record_script_match(&receipt, &[(2, FIRST), (5, SECOND)], 4.25);
    let built = build(0);
    let cutcheck = read(built.join("cutcheck-result.json"));
    let script_match = &cutcheck["metrics"]["m1"];
    assert_eq!(script_match["state"], "measured");
    assert_eq!(script_match["value"]["statistics"]["char_match_raw"], 0.5);
    assert_eq!(
        read(built.join("se-placements.json"))["stops"][0]["source_frame"],
        249_600
    );

    assert_eq!(
        case.verify_complete(&built)["mechanical_checks"]["edit_findings"],
        json!([])
    );

    let report_path = built.join("build-report.json");
    case.cli(
        "excerpt",
        &[
            "--track",
            "Tr1",
            "--from",
            "build",
            "--build-report",
            report_path.to_str().unwrap(),
            "--lines",
            "5-5",
            "--out",
            "excerpt",
        ],
        0,
    );
    let out = case.root.path().join("excerpt");
    let report = read(out.join("excerpt-report.json"));
    let clip = &report["clips"][0];
    assert_eq!(clip["status"], "published");
    let mix = verified_pcm(&built.join("mix.wav"));
    let excerpt = verified_pcm(&out.join(clip["file"].text()));
    let adopted = 115_200..168_000;
    assert_eq!(clip["start"]["gap"][1], adopted.start);
    assert_eq!(clip["end"]["gap"][0], adopted.end);
    let start = clip["start"]["frame"].as_u64().unwrap() as usize;
    let end = clip["end"]["frame"].as_u64().unwrap() as usize;
    let fade = |edge: &str| clip[edge]["fade"]["frames"].as_u64().unwrap() as usize;
    assert!(start + fade("start") <= adopted.start);
    assert!(end - fade("end") >= adopted.end);
    assert_eq!(excerpt.info.channels, mix.info.channels);
    let channels = mix.info.channels as usize;
    let excerpt_range = (adopted.start - start) * channels..(adopted.end - start) * channels;
    let mix_range = adopted.start * channels..adopted.end * channels;
    assert!(
        excerpt.samples[excerpt_range] == mix.samples[mix_range],
        "adopted PCM differs from mix"
    );
}

pub(super) fn reviewed_noise_next_to_performance_builds_and_requires_listening_after_gain() {
    let case = Case::render_case(Scenario::PauseBounds);
    let ledger_path = case.ledger(1);
    let original = read(&ledger_path);
    let mut adjacent = original.clone();
    let segments = adjacent["segments"].rows_mut();
    let lead_in = segments.remove(2);
    segments[2]["start"] = lead_in["start"].clone();
    case.check(&adjacent, 0);
    let blocked = case.build_track(2);
    let track = &blocked["tracks"][0];
    let reason = finding(track, "non_lexical_line_adjacent_drop");
    reason["detail"]["finding"].assert_fields(json!({
        "segment_id": "wait", "post_gain_audible": true,
    }));
    assert_eq!(reason["detail"]["blocking"], true);
    assert_eq!(track["artifacts"], json!([]));

    adjacent["segments"][1]["content"] = json!("noise");
    let check = case.check_heard(&adjacent, 0);
    let info = finding(&check, "non_lexical_line_adjacent_drop");
    assert_eq!(info["detail"]["blocking"], false);
    assert_eq!(info["detail"]["finding"]["verified_non_performance"], true);

    let initial = case.build_track(0);
    let receipt = Path::new(initial["tracks"][0]["artifacts"][0].text()).join("build-report.json");
    case.record_script_match(&read(&receipt), &[(1, FIRST), (3, SECOND)], 5.5);
    let built = case.build_track(0);
    let track = &built["tracks"][0];
    assert_eq!(finding(track, "non_lexical_line_adjacent_drop"), info);
    let path = Path::new(track["artifacts"][0].text());
    let report = path.join("build-report.json");
    let check_report = ["--track", "Tr1", "--build-report", report.to_str().unwrap()];
    let checked = case.cli("check", &check_report, 0);
    assert_eq!(
        finding(&checked["tracks"][0], "non_lexical_line_adjacent_drop"),
        info
    );

    let root = case.root.path();
    let verified = Case::verify_complete_at(root, path, "verify");
    let warnings = verified["mechanical_checks"]["warnings"].rows();
    assert!(warnings.contains(&json!({
        "kind":"non_quiet_wait_drop", "clip_id":"drop-002", "segment_id":"wait",
    })));
    assert!(warnings.iter().any(|warning| {
        warning["kind"] == "non_lexical_line_adjacent_drop"
            && warning["segment_id"] == "wait"
            && warning["post_gain_audible"] == true
    }));
    let manifest = read(root.join("verify").join("manifest.json"));
    assert!(manifest["required_clips"].has_row("clip_id", &json!("drop-002")));

    let mut silence = adjacent.clone();
    silence["segments"][1]["content"] = json!("silence");
    write(&ledger_path, &silence);
    case.listen(1);
    let rejected = case.cli("check", &check_report, 2);
    assert_eq!(
        finding(&rejected["tracks"][0], "non_lexical_line_adjacent_drop"),
        reason
    );
}

pub(super) fn edit_v3_build_and_verify_accept_pause_trimming_and_wait_borrowing() {
    let case = Case::render_case(Scenario::PauseBounds);
    let original = read(case.ledger(1));
    case.check(&original, 0);
    let build = |code| build_artifact(&case.build_track(code));
    let first = build(0);
    case.record_script_match(&build_report(&first), &[(1, FIRST), (3, SECOND)], 5.5);
    let built = build(0);
    let timeline = read(built.join("timeline.json"));
    let sources: Vec<_> = timeline["items"]
        .rows()
        .iter()
        .filter_map(|item| item.get("source"))
        .collect();
    assert_eq!(sources.len(), 4, "{sources:?}");
    assert_eq!(*sources[1], json!([144_000, 144_960]));
    assert!(sources[0][1].as_i64().unwrap() > 69_600, "{sources:?}");
    assert!(sources[0][1].as_i64().unwrap() > 71_040, "{sources:?}");
    assert!(sources[2][1].as_i64().unwrap() < 167_040, "{sources:?}");
    assert_eq!(
        case.verify_complete(&built)["mechanical_checks"]["edit_findings"],
        json!([])
    );

    let mut ledger = read(case.ledger(1));
    ledger["seam_crossfades"] = json!([{
        "left_segment": "first", "right_segment": "lead-in", "before_ms": 0.0, "after_ms": 10.0,
    }]);
    let checked = case.check(&ledger, 4);
    let rejected = case.build_track(4);
    for result in [&checked, &rejected["tracks"][0]] {
        let message = result["error"].text();
        assert!(
            message.contains("seam_crossfades require an adjacent voice-to-voice seam"),
            "{message}"
        );
    }
}

pub(super) fn edit_build_cannot_accept_true_peak_stop() {
    let case = Case::render_case(Scenario::TruePeakStop);
    let build = case.build_track(2);
    let path = Path::new(build["tracks"][0]["artifacts"][0].text()).join("build-report.json");
    let report = read(&path);
    let stop = report["checks"]["mix.true_peak"]["findings"]
        .rows()
        .iter()
        .find(|finding| finding["severity"] == "stop")
        .expect("12 kHz square wave must exceed the true-peak limit");
    let ledger = case.ledger(1);
    let mut edit = read(&ledger);
    edit["accepted_findings"] = json!([{
        "finding_id": stop["id"], "fingerprint": stop["fingerprint"], "reason": "停止所見の受領を試す",
    }]);
    write(&ledger, &edit);
    let rejected = case.cli(
        "check",
        &[
            "--track",
            "Tr1",
            "--build-report",
            path.to_str().unwrap(),
            "--edit",
            "edit-1.json",
            "--drop-heard",
            "facts-1.json",
        ],
        4,
    );
    assert!(rejected["tracks"][0]["error"]
        .text()
        .contains("accept requires exact review finding"));
    assert_eq!(read(&path), report);
}

pub(super) fn edit_ledger_distinguishes_time_deletion_mute_and_attenuation() {
    let case = Case::render_case(Scenario::Clean);
    let program_end = |artifact: &Path| {
        let timeline = read(artifact.join("timeline.json"));
        let end = timeline["items"].as_array().unwrap().last().unwrap()["program"][1]
            .as_i64()
            .unwrap();
        (timeline, end)
    };
    let (_, cut_end) = program_end(&build_artifact(&case.build_track(2)));
    let mut edit = read(case.ledger(1));
    assert_eq!(edit["segments"][3]["id"], "retake");
    edit.segment(3, json!({"in_place": true}));
    write(case.ledger(1), &edit);
    let args = ["--edit", "edit-{n}.json", "--map", "maps", "--track", "Tr1"];
    let rejected = case.cli("build", &args, 4);
    assert!(rejected["tracks"][0]["error"]
        .text()
        .contains("in-place drop requires source playback order"));
    for index in [0, 2, 4] {
        edit.segment(index, json!({"order": null}));
    }
    write(case.ledger(1), &edit);
    let artifact = build_artifact(&case.build_track(2));
    let (timeline, end) = program_end(&artifact);
    let items = timeline["items"].as_array().unwrap();
    let index = items
        .iter()
        .position(|item| item["purpose"] == "in_place_drop")
        .unwrap();
    let gap = &items[index];
    assert_eq!(gap["reference_id"], "retake");
    let [start, stop] = [0, 1].map(|i| gap["program"][i].as_i64().unwrap());
    let [before, after] = [&items[index - 1], &items[index + 1]];
    let source_gap = after["source"][0].as_i64().unwrap() - before["source"][1].as_i64().unwrap();
    assert_eq!(source_gap, stop - start);
    assert_eq!(end - cut_end, stop - start);
    let voice = verified_pcm(&artifact.join("soundcraft/voice.wav"));
    assert_eq!(voice.samples.len() as i64, 2 * end);
    fn frames(samples: &[f64], range: std::ops::Range<i64>) -> &[f64] {
        &samples[2 * range.start as usize..2 * range.end as usize]
    }
    assert!(frames(&voice.samples, start..stop)
        .iter()
        .all(|sample| *sample == 0.0));
    assert!(frames(&voice.samples, stop..end)
        .iter()
        .any(|sample| sample.abs() > 0.01));
    let report = read(artifact.join("build-report.json"));
    for reason in report["reasons"].as_array().unwrap() {
        let Some(range) = reason["detail"]
            .as_str()
            .and_then(|detail| detail.strip_prefix("voice.gap.digital_zero_hole."))
        else {
            continue;
        };
        let (hole_start, hole_end) = range.split_once('-').unwrap();
        let [hole_start, hole_end] =
            [hole_start, hole_end].map(|frame| frame.parse::<i64>().unwrap());
        assert!(
            hole_end <= start || hole_start >= stop,
            "{range} overlaps {start}..{stop}"
        );
    }

    assert_eq!(edit["segments"][2]["id"], "acting");
    for invalid in [-12.0, 0.0, 30.1, 0.15] {
        let mut invalid_edit = edit.clone();
        invalid_edit.segment(2, json!({"attenuation_db": invalid}));
        let rejected = case.check(&invalid_edit, 4);
        assert!(
            rejected["error"].text().contains("attenuation_db"),
            "{rejected}"
        );
    }

    edit.segment(2, json!({"attenuation_db": 12.0}));
    write(case.ledger(1), &edit);
    let attenuated_artifact = build_artifact(&case.build_track(2));
    assert_eq!(
        read(attenuated_artifact.join("edit.json"))["segments"][2]["attenuation_db"].as_f64(),
        Some(12.0)
    );
    let (attenuated_timeline, attenuated_end) = program_end(&attenuated_artifact);
    assert_eq!(attenuated_end, end);
    let attenuated_voice = verified_pcm(&attenuated_artifact.join("soundcraft/voice.wav"));
    assert_eq!(attenuated_voice.samples.len(), voice.samples.len());
    let attenuated_items = attenuated_timeline["items"].as_array().unwrap();
    assert_eq!(attenuated_items.len(), items.len());
    for (original, attenuated) in items.iter().zip(attenuated_items) {
        assert_eq!(attenuated["program"], original["program"]);
        let program_len =
            attenuated["program"][1].as_i64().unwrap() - attenuated["program"][0].as_i64().unwrap();
        if let Some(source) = attenuated.get("source") {
            let source_len = source[1].as_i64().unwrap() - source[0].as_i64().unwrap();
            assert_eq!(source_len, program_len);
        }
    }
    assert!(frames(&attenuated_voice.samples, start..stop)
        .iter()
        .all(|sample| *sample == 0.0));

    let source_window = 154_560..161_280;
    let target = attenuated_items
        .iter()
        .find(|item| {
            item["kind"] == "voice"
                && item["source"][0].as_i64().unwrap() <= source_window.start
                && source_window.end <= item["source"][1].as_i64().unwrap()
        })
        .unwrap_or_else(|| {
            panic!("no timeline item covers {source_window:?}: {attenuated_items:?}")
        });
    let program_window = target["program"][0].as_i64().unwrap() + source_window.start
        - target["source"][0].as_i64().unwrap()
        ..target["program"][0].as_i64().unwrap() + source_window.end
            - target["source"][0].as_i64().unwrap();
    let sum_squares = |samples: &[f64]| {
        frames(samples, program_window.clone())
            .iter()
            .map(|sample| sample * sample)
            .sum::<f64>()
    };
    let before_power = sum_squares(&voice.samples);
    let after_power = sum_squares(&attenuated_voice.samples);
    assert!(before_power > 0.0);
    assert!(after_power > 0.0);
    assert!(frames(&attenuated_voice.samples, program_window.clone())
        .iter()
        .any(|sample| sample.abs() > 0.000_01));
    let rms_ratio = (after_power / before_power).sqrt();
    let measured_db = 20.0 * rms_ratio.log10();
    assert!((measured_db + 12.0).abs() < 0.01, "{measured_db} dB");

    let unaffected = 30_000..60_000;
    assert_eq!(
        frames(&attenuated_voice.samples, unaffected.clone()),
        frames(&voice.samples, unaffected)
    );
}
