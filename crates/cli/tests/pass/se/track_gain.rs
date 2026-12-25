use super::fixtures::{mint_source_edge, write_se_config};
use crate::support::{
    append_text, binary, build_report, os_args, recorded_asset, recorded_cli, recorded_segments,
    recorded_tracks, replace_text, write_json, write_wav, JsonFields, FRAMES,
};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

struct MultiTrackWork {
    root: tempfile::TempDir,
    cue: String,
}

impl MultiTrackWork {
    fn new(soundcraft: &Path) -> Self {
        use crate::support::keep_edit;
        use otohane_io::script::Script;

        let root = tempfile::tempdir().unwrap();
        let work = &root.path().to_path_buf();
        fs::write(
            work.join("script.txt"),
            "はじめのことばです\n[SE: tap]\nおわりのしらせです\n",
        )
        .unwrap();
        let cue = Script::load(&work.join("script.txt")).unwrap().lines[1]
            .id
            .clone();
        let fixture = Self { root, cue };
        fs::write(work.join("profile.json"), b"{}").unwrap();
        fs::write(work.join("catalog.json"), b"synthetic catalog").unwrap();
        fs::write(
            work.join("labels.yaml"),
            b"tap: {asset: effect, source_start_s: 0, source_end_s: 0.4, gain_db: -25}\n",
        )
        .unwrap();
        write_wav(&work.join("edit.wav"), false, 2000.0, 48_960);
        write_wav(&work.join("effect.wav"), false, 2000.0, 48_960);
        fixture.save_config(7.0);
        let segments = recorded_segments(&[
            ("はじめのことばです", 0, 48_000, true),
            ("おわりのしらせです", 336_000, FRAMES, true),
        ]);
        let mut inputs = recorded_tracks(
            work,
            soundcraft,
            "synthetic",
            "asr.json",
            &["Tr1", "Tr2"],
            segments,
            FRAMES,
        );
        inputs["catalog"] = json!("catalog.json");
        inputs["assets"] = json!([recorded_asset(
            work,
            "effect",
            Path::new("effect.wav"),
            FRAMES
        )]);
        write_json(work.join("recording.json"), &inputs);
        fs::create_dir(work.join("home")).unwrap();
        let analyses = work.join("analyses");
        fixture.run("analyze", &os_args!["--out", analyses], 0);
        for name in ["Tr1", "Tr2"] {
            let track = os_args!["--track", name];
            let project = format!("synthetic_{name}");
            let map_dir = work.join("maps").join(&project);
            let map = fixture.run(
                "map",
                &os_args![track[0], track[1], "--analysis", analyses, "--out", map_dir],
                0,
            );
            let mut edit = keep_edit(&map_dir, &map);
            let minted = mint_source_edge(
                &|verb, args, code| fixture.run(verb, args, code),
                &analyses,
                name,
                96_000,
                &mut edit,
            );
            edit["se_anchors"] = json!([
                {"se_key": fixture.cue, "boundary_id": minted, "role": "point"},
            ]);
            let dir = work.join("edits").join(project);
            fs::create_dir_all(&dir).unwrap();
            write_json(dir.join("edit.json"), &edit);
        }
        fixture
    }

    fn work(&self) -> &Path {
        self.root.path()
    }

    fn placement(&self) -> String {
        format!("se:{}:0", self.cue)
    }

    fn save_config(&self, adjustment: f64) {
        write_se_config(self.work(), &format!("tracks:\n  - Tr1\n  - track: Tr2\n    se_gain_adjustments_db: {{'{}': {adjustment}}}",self.placement()), false);
    }

    fn save_label_config(&self, tr1: Option<f64>, tr2: Option<f64>) {
        let track = |name: &str, gain: Option<f64>| match gain {
            Some(gain) => {
                format!("  - track: {name}\n    se_label_gain_adjustments_db: {{tap: {gain}}}\n")
            }
            None => format!("  - {name}\n"),
        };
        let tracks = format!("tracks:\n{}{}", track("Tr1", tr1), track("Tr2", tr2));
        write_se_config(self.work(), tracks.trim_end(), false);
    }

    fn configure_invalid_label(&self, label: &str) {
        if label == "unused" {
            append_text(
                &self.work().join("labels.yaml"),
                "unused: {asset: effect, source_start_s: 0, source_end_s: 0.4}\n",
            );
        }
        self.save_label_config(Some(6.0), None);
        replace_text(
            &self.work().join("otohane.yaml"),
            "tap: 6",
            &format!("{label}: 6"),
        );
    }

    fn run(&self, verb: &str, args: &[&OsStr], expected: i32) -> Value {
        let work = self.work();
        recorded_cli(&work.join("home"), work, verb, args, expected)
    }

    fn build(&self, extra: &[&OsStr], expected: i32) -> Value {
        let (edits, maps) = (self.work().join("edits"), self.work().join("maps"));
        let mut args = os_args!["--edit", edits, "--map", maps].to_vec();
        args.extend_from_slice(extra);
        self.run("build", &args, expected)
    }
}

fn assert_label_gain_stop(report: &Value, reason: &str, label: &str) {
    let track = "Tr1";
    let code = format!("se_label_gain_adjustment.{reason}");
    assert_ne!(report["status"], "complete", "{report}");
    let row = report["tracks"].row("track", &json!(track));
    assert!(
        row["reasons"]
            .rows()
            .iter()
            .any(|reason| { reason["kind"] == "stop" && reason["detail"] == code }),
        "{report}"
    );
    let error = row["error"].as_str().unwrap_or_default();
    assert!(error.contains(track) && error.contains(label), "{report}");
}

fn use_label_gain_track_scripts(fixture: &MultiTrackWork, tr1: &str, tr2: &str) {
    fs::write(fixture.work().join("Tr1.txt"), tr1).unwrap();
    fs::write(fixture.work().join("Tr2.txt"), tr2).unwrap();
    fixture.save_label_config(Some(6.0), None);
    let config = fixture.work().join("otohane.yaml");
    fs::write(
        &config,
        fs::read_to_string(&config)
            .unwrap()
            .replace("  - track: Tr1\n", "  - track: Tr1\n    script: Tr1.txt\n")
            .replace("  - Tr2\n", "  - track: Tr2\n    script: Tr2.txt\n"),
    )
    .unwrap();
}

pub(super) fn cli_check_rejects_invalid_label_gain() {
    let plain = "はじめのことばです\n";
    let with_cue = "はじめのことばです\n[SE: tap]\nおわりのしらせです\n";
    for (setting, scripts, label, reason) in [
        ("未知: 6", None, "未知", "unknown_label"),
        ("unused: 6", None, "unused", "unused_label"),
        ("tap: 6", Some((plain, with_cue)), "tap", "unused_label"),
        ("tap: 6", Some((plain, plain)), "tap", "unused_label"),
        ("' tap ': 6, 'tap　': 3", None, "tap", "invalid_input"),
    ] {
        let fixture = MultiTrackWork::new(Path::new("/usr/bin/true"));
        if let Some((first, second)) = scripts {
            use_label_gain_track_scripts(&fixture, first, second);
        } else if reason == "invalid_input" {
            fixture.save_label_config(Some(6.0), None);
            replace_text(&fixture.work().join("otohane.yaml"), "tap: 6", setting);
        } else {
            fixture.configure_invalid_label(label);
        }
        let report = fixture.run("check", &[], 4);
        if reason == "invalid_input" {
            assert_ne!(report["status"], "complete", "{report}");
            assert!(
                report["reasons"].has_row("kind", &json!(reason)),
                "{report}"
            );
        } else {
            assert_label_gain_stop(&report, reason, label);
        }
    }
}

pub(super) fn multi_track_status_and_check_compare_published_se_levels() {
    let fixture = MultiTrackWork::new(&binary());
    let placement = fixture.placement();
    assert!(fixture
        .run("check", &[], 0)
        .get("se_cross_track_findings")
        .is_none());
    fixture.build(&[], 0);
    for verb in ["status", "check"] {
        let report = fixture.run(verb, &[], 0);
        let findings = report["se_cross_track_findings"].rows();
        assert_eq!(findings.len(), 1);
        let finding = &findings[0];
        assert_eq!(finding["code"], "se_cross_track_divergence");
        assert_eq!(finding["spread_lu"], 7.0, "{finding}");
        assert_eq!(finding["compared_metric"], "without_voice");
        assert_eq!(
            finding["matched_by"],
            json!([
                {"kind": "label", "value": "tap"}, {"kind": "asset_id", "value": "effect"},
            ])
        );
        for (index, name) in ["Tr1", "Tr2"].iter().enumerate() {
            let row = &finding["placements"][index];
            assert_eq!(row["track"], *name);
            assert_eq!(row["placement_id"], placement);
            assert!(row["without_voice"]["lu"].is_number());
            assert!(row["local_voice_diff_lu"].is_number());
        }
    }
    fixture.save_config(3.0);
    fixture.build(&[], 0);
    let balanced = fixture.run("status", &[], 0);
    assert!(balanced.get("se_cross_track_findings").is_none());
    assert!(
        balanced["tracks"]
            .rows()
            .iter()
            .all(|track| { track["artifacts"][0].is_string() }),
        "{balanced}"
    );
}

pub(super) fn unrelated_track_gain_and_comments_keep_the_other_track_build() {
    check_track_gain_reuse(false);
}

pub(super) fn multi_track_label_gain_rebuilds_only_changed_track() {
    check_track_gain_reuse(true);
}

fn check_track_gain_reuse(label_gain: bool) {
    use std::os::unix::fs::PermissionsExt;

    let calls_dir = tempfile::tempdir().unwrap();
    let log = calls_dir.path().join("renderer-calls.log");
    let wrapper = calls_dir.path().join("soundcraft");
    fs::write(
        &wrapper,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            binary().display()
        ),
    )
    .unwrap();
    fs::set_permissions(&wrapper, fs::Permissions::from_mode(0o755)).unwrap();
    let fixture = MultiTrackWork::new(&wrapper);
    if label_gain {
        fixture.save_label_config(Some(0.0), Some(0.0));
    }
    let placement = fixture.placement();
    struct TrackBuild {
        artifact: std::path::PathBuf,
        report: Value,
        renders: usize,
    }
    let calls = || fs::read_to_string(&log).map_or(0, |text| text.lines().count());
    let build = |track: &str| {
        let before = calls();
        let result = fixture.build(&os_args!["--track", track], 0);
        let artifact = std::path::PathBuf::from(result["tracks"][0]["artifacts"][0].text());
        TrackBuild {
            report: build_report(&artifact),
            artifact,
            renders: calls() - before,
        }
    };
    let names = ["Tr1", "Tr2"];
    let original = names.map(build);
    assert!(original.iter().all(|track| track.renders > 0));
    let attested = original[0].report["executable"]["source_commit"].is_string();
    let reused = |before: &TrackBuild, after: &TrackBuild| {
        assert_eq!(after.artifact, before.artifact);
        assert_eq!(after.renders == 0, attested);
        for key in [
            "build_id",
            "build_settings_sha256",
            "snapshot_sha256",
            "analysis_id",
            "timeline_sha256",
            "output_wav_sha256",
        ] {
            assert_eq!(after.report[key], before.report[key], "{key}");
        }
        if !label_gain {
            for key in ["decisions_sha256", "gain"] {
                assert_eq!(after.report[key], before.report[key], "{key}");
            }
        }
    };
    let (changed, delta) = if label_gain {
        fixture.save_label_config(Some(6.0), Some(0.0));
        (0, 6.0)
    } else {
        reused(&original[0], &build("Tr1"));
        fixture.save_config(3.0);
        (1, -4.0)
    };
    let updated = names.map(build);
    let before = &original[changed];
    let after = &updated[changed];
    assert!(after.renders > 0);
    assert_ne!(after.artifact, before.artifact);
    for key in ["build_id", "build_settings_sha256", "timeline_sha256"] {
        assert_ne!(after.report[key], before.report[key], "{key}");
    }
    for key in ["snapshot_sha256", "analysis_id"] {
        assert_eq!(after.report[key], before.report[key], "{key}");
    }
    if label_gain {
        assert_ne!(
            after.report["output_wav_sha256"],
            before.report["output_wav_sha256"]
        );
    } else {
        assert_eq!(
            after.report["decisions_sha256"],
            before.report["decisions_sha256"]
        );
    }
    let gain = |track: &TrackBuild| {
        track.report["se_projection"]["placement_sources"][&placement]["net_gain_db"].number()
    };
    assert!((gain(after) - gain(before) - delta).abs() < 1e-9);
    reused(&original[1 - changed], &updated[1 - changed]);
    if !label_gain {
        append_text(
            &fixture.work().join("otohane.yaml"),
            "\n# build reuse regression\n",
        );
        for (name, previous) in names.into_iter().zip(&updated) {
            reused(previous, &build(name));
        }
    }
    println!(
        "attested={attested}: {} changed by {delta} dB, renderer calls {} -> {}",
        names[changed], before.renders, after.renders
    );
}

pub(super) fn cli_build_stops_on_unknown_label_gain() {
    let fixture = MultiTrackWork::new(&binary());
    fixture.save_label_config(None, None);
    let built = fixture.build(&os_args!["--track", "Tr1"], 0);
    let artifact = std::path::PathBuf::from(built["tracks"][0]["artifacts"][0].text());
    let mix = artifact.join("mix.wav");
    let report = artifact.join("build-report.json");
    let contents = || (fs::read(&mix).unwrap(), fs::read(&report).unwrap());
    let before = contents();
    let draft = fixture
        .work()
        .join("output/.otohane-v2/drafts/synthetic_Tr1.wav");
    assert!(!draft.exists());
    for (label, reason, is_draft) in [
        ("未知", "unknown_label", false),
        ("unused", "unused_label", true),
    ] {
        fixture.configure_invalid_label(label);
        let mut args = os_args!["--track", "Tr1"].to_vec();
        if is_draft {
            args.push(OsStr::new("--draft"));
        } else {
            assert_label_gain_stop(&fixture.run("check", &[], 4), reason, label);
        }
        let failed = fixture.build(&args, 4);
        assert_label_gain_stop(&failed, reason, label);
        if !is_draft {
            assert!(failed["tracks"][0]["artifacts"].rows().is_empty());
        }
        assert_eq!(contents(), before);
        assert!(!draft.exists());
    }
}
