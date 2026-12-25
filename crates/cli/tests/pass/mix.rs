use super::support::{
    binary, cli_command, file_sha, public_report, read_json, save_pretty_json, verified_pcm,
    write_json, RATE,
};
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header};
use serde_json::json;
use std::{fs, path::Path};

const VOICE: [f64; 2] = [0.25, -0.125];
const SE: [f64; 2] = [0.0625, 0.25];
const PULSE: usize = 18_123;

fn write_bus(path: &Path, pulse: [f64; 2]) -> String {
    let mut wav = pcm24_wave_header(48_000, RATE, 2).unwrap();
    let mut samples = vec![0.; 48_000 * 2];
    samples[2 * PULSE..2 * PULSE + 2].copy_from_slice(&pulse);
    append_pcm24(&samples, &mut wav);
    fs::write(path, wav).unwrap();
    file_sha(path)
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn mixes_se_and_voice_through_separate_inserts_and_a_shared_master() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let id = "a".repeat(64);
    let build = root.join(&id);
    let stems = build.join("soundcraft");
    fs::create_dir_all(&stems).unwrap();
    let report = build.join("build-report.json");
    let dry = [VOICE[0] + SE[0], VOICE[1] + SE[1]];
    save_pretty_json(
        &report,
        &json!({
            "build_id": id, "snapshot_sha256": id, "analysis_id": id,
            "timeline_sha256": id, "decisions_sha256": id,
            "gain": {"median_lufs": -25.0, "common_gain_db": 0.0, "tracks": {}},
            "status": "complete", "reasons": [], "checks": {},
            "output_wav_sha256": {
                "mix": write_bus(&build.join("mix.wav"), dry),
                "voice": write_bus(&stems.join("voice.wav"), VOICE),
                "se": write_bus(&stems.join("se.wav"), SE),
            },
        }),
    );
    fs::write(build.join("build-report.sha256"), file_sha(&report)).unwrap();
    let config = root.join("mix.json");
    write_json(
        &config,
        &json!({
            "voice": {"inserts": [{"plugin": "gain", "params": {"gain": -6}}]},
            "se": {"gain_db": -3},
            "master": {"inserts": [{"plugin": "gain", "params": {"gain": -2}}]},
        }),
    );
    let run = |out: &Path, args: &[&str]| {
        cli_command()
            .env_remove("OTOHANE_MACHINE")
            .env_remove("OTOHANE_RECORDING")
            .env("OTOHANE_SOUNDCRAFT_BINARY", binary())
            .args(["mix", "--build-report"])
            .arg(&report)
            .arg("--config")
            .arg(&config)
            .arg("--out")
            .arg(out)
            .args(args)
            .arg("--json")
            .output()
            .unwrap()
    };
    let out = root.join("full");
    assert!(!run(&build.join("inside"), &[]).status.success());
    assert!(!build.join("inside").exists());
    let result = public_report(run(&out, &[]), "mix", 0);
    assert!(out.join("mix.scraft").is_file());
    assert_eq!(result["report"], read_json(out.join("mix-report.json")));
    assert_eq!(result["report"]["build_id"], id);
    assert_eq!(result["report"]["preview"], false);
    let meters = &result["report"]["render"]["wavs"]["mix"];
    assert_eq!(meters.get("lra_lu"), Some(&serde_json::Value::Null));
    assert!(meters["stereo_correlation"]
        .as_f64()
        .is_some_and(|x| (-1.0..=1.0).contains(&x)));
    let mix = verified_pcm(&out.join("mix.wav"));
    let voice = verified_pcm(&out.join("voice.wav"));
    for pcm in [&mix, &voice] {
        assert_eq!(
            (pcm.info.sample_rate, pcm.info.channels, pcm.info.frames),
            (RATE, 2, 48_000)
        );
    }
    // SoundCraft's Gain has a 20 ms one-pole smoother. Its f32 steady-state
    // error is below 0.002 dB, but it does not converge to the ideal f64 value.
    let close = |actual: f64, expected: f64| {
        assert!(
            (20.0 * (actual / expected).log10()).abs() < 0.002,
            "{actual} != {expected}"
        );
    };
    for channel in 0..2 {
        let i = 2 * PULSE + channel;
        let expected_voice = VOICE[channel] * 10_f64.powf(-8.0 / 20.0);
        let expected_se = SE[channel] * 10_f64.powf(-5.0 / 20.0);
        close(voice.samples[i], expected_voice);
        close(mix.samples[i] - voice.samples[i], expected_se);
    }

    let before = file_sha(&out.join("mix.wav"));
    assert!(!run(&out, &[]).status.success());
    assert_eq!(before, file_sha(&out.join("mix.wav")));

    let preview = root.join("preview");
    let result = public_report(run(&preview, &["--range", "12000:24000"]), "mix", 0);
    assert_eq!(result["report"]["preview"], true);
    assert!(preview.join("mix.scraft").is_file());
    assert!(preview.join("mix-report.json").is_file());
    assert!(!preview.join("voice.wav").exists());
    let excerpt = verified_pcm(&preview.join("mix.wav"));
    assert!(excerpt.samples == mix.samples[24_000..48_000]);

    let failed = root.join("failed");
    let original = fs::read(&config).unwrap();
    for flag in ["--max-lufs", "--max-true-peak"] {
        assert!(!run(&failed, &[flag, "-120"]).status.success());
        assert!(!failed.exists());
    }
    let capabilities = std::process::Command::new(binary())
        .args(["describe", "file.bounce_mix"])
        .output()
        .unwrap();
    if !String::from_utf8_lossy(&capabilities.stdout).contains("tail_seconds") {
        for (args, feature) in [
            (["--tail", "0.25"], "tail_seconds"),
            (["--cache-dir", root.to_str().unwrap()], "insert cache"),
        ] {
            let output = run(&failed, &args);
            assert!(!output.status.success());
            assert!(
                String::from_utf8_lossy(&output.stdout).contains(feature),
                "{output:?}"
            );
            assert!(!failed.exists());
        }
        return;
    }
    let cache = root.join("cache");
    write_json(
        &config,
        &json!({"buses":["reverb"],"voice":{"sends":[{"bus":"reverb","level_db":-12.0}]},"tracks":[{"name":"room","input":"reverb"},{"name":"guest","source":stems.join("voice.wav"),"strip":{"gain_db":-6}}]}),
    );
    let routed = root.join("routed");
    let result = public_report(
        run(
            &routed,
            &[
                "--cache-dir",
                cache.to_str().unwrap(),
                "--cache-epoch",
                "test",
                "--tail",
                "0.25",
            ],
        ),
        "mix",
        0,
    );
    assert_eq!(verified_pcm(&routed.join("mix.wav")).info.frames, 60000);
    assert!(result["report"]["render"]["wavs"]["voice"]["insert_cache"].is_object());
    #[cfg(target_os = "macos")]
    {
        // The system EQ needs no commercial license. A voice insert must be
        // reusable after removing SE in the same SoundCraft process.
        write_json(
            &config,
            &json!({"voice":{"inserts":[{"plugin":"au:aufx:greq:appl"}]},"se":{"inserts":[{"plugin":"compressor","sidechain":{"track_source":"voice","tap":"post"}}]}}),
        );
        let render = |name: &str| {
            public_report(
                run(&root.join(name), &["--cache-dir", cache.to_str().unwrap()]),
                "mix",
                0,
            )
        };
        let first = render("au-first");
        let second = render("au-second");
        let wav = |v: &serde_json::Value, track: &str| v["report"]["render"]["wavs"][track].clone();
        assert!(
            wav(&first, "voice")["insert_cache"]["reused_blocks"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert!(
            wav(&second, "mix")["insert_cache"]["reused_blocks"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(
            wav(&first, "mix")["wav"]["pcm_sha256"],
            wav(&second, "mix")["wav"]["pcm_sha256"]
        );
    }
    let pack_mix = |name: &str| {
        cli_command()
            .args(["pack", "mix", "--mix-report"])
            .arg(routed.join("mix-report.json"))
            .args(["--no-script", "--out"])
            .arg(root.join(name))
            .arg("--json")
            .output()
            .unwrap()
    };
    let status = pack_mix("mix-pack-ok");
    assert!(
        status.status.success(),
        "{}",
        String::from_utf8_lossy(&status.stdout)
    );
    fs::write(routed.join("mix.wav"), b"changed").unwrap();
    assert_eq!(pack_mix("mix-pack-bad").status.code(), Some(4));
    for bad in [
        json!({"plugin":"unknown_plugin"}),
        json!({"plugin":"gain","params":{"gain":99}}),
        json!({"plugin":"gain","params":{"gian":-6}}),
    ] {
        write_json(&config, &json!({"master":{"inserts":[bad]}}));
        assert!(!run(&failed, &[]).status.success());
        assert!(!failed.exists());
    }
    fs::write(&config, original).unwrap();
    write_bus(&stems.join("se.wav"), VOICE);
    assert!(!run(&failed, &[]).status.success());
    assert!(!failed.exists());
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn exposes_plugin_ids_and_default_controls() {
    let query = |flag: &str, value: &str| {
        public_report(
            cli_command()
                .env_remove("OTOHANE_MACHINE")
                .env_remove("OTOHANE_RECORDING")
                .env("OTOHANE_SOUNDCRAFT_BINARY", binary())
                .args(["mix", flag, value, "--json"])
                .output()
                .unwrap(),
            "mix",
            0,
        )
    };
    let plugins = query("--plugins", "builtin");
    assert!(plugins
        .as_array()
        .unwrap()
        .iter()
        .any(|p| p["id"] == "maximizer"));
    let slot = query("--describe", "maximizer");
    assert_eq!(slot["plugin"], "maximizer");
    assert!(slot["params"]["ceiling"].is_number());
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn finishes_a_published_edit_without_inheriting_approval_or_replacing_the_mix() {
    let fixture = super::support::Fixture::new();
    let build = fixture.finish(&binary()).artifact.unwrap();
    let dry = build.join("mix.wav");
    let before = file_sha(&dry);
    let temp = tempfile::tempdir().unwrap();
    let out = temp.path().join("finish");
    let result = cli_command()
        .env_remove("OTOHANE_MACHINE")
        .env_remove("OTOHANE_RECORDING")
        .env("OTOHANE_SOUNDCRAFT_BINARY", binary())
        .args(["mix", "--build-report"])
        .arg(build.join("build-report.json"))
        .arg("--config")
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/mix.example.json"))
        .arg("--out")
        .arg(&out)
        .arg("--json")
        .output()
        .unwrap();
    let report = &public_report(result, "mix", 0)["report"];
    assert_eq!(report["source_status"], "incomplete");
    assert_eq!(report["source_mix_sha256"], before);
    assert_eq!(file_sha(&dry), before);
    let wet = &report["render"]["wavs"]["mix"];
    assert!(wet["true_peak_db"].is_number());
    assert_eq!(wet["wav"]["wav_sha256"], file_sha(&out.join("mix.wav")));
    assert_ne!(
        wet["wav"]["pcm_sha256"],
        read_json(build.join("soundcraft/render-manifest.json"))["wavs"]["mix"]["pcm_sha256"]
    );
}
