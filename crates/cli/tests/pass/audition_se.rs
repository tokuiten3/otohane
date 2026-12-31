use super::support::*;
use std::{ffi::OsStr, fs, path::Path};

use otohane_io::{
    audio::{read_verified_pcm24, VerifiedPcm24},
    se_rate::timeline_rate_media,
    snapshot::hash_path,
};
use otohane_plan::time::SampleRate;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const LABELS: &str = r"
door-open: {asset: door, source_start_s: 0.0, source_end_s: 0.01, gain_db: -6.0}
door-close: {asset: door, source_start_s: 0.01, source_end_s: 0.02}
window-open: {asset: door, source_start_s: 0.0, source_end_s: 0.01}
pattern:
  allow_nonverbal_overlap: true
  gain_db: -6.0
  patterns:
    - layers:
        - {asset: door, source_start_s: 0.0, source_end_s: 0.01, at_s: 0}
        - {asset: door, source_start_s: 0.01, source_end_s: 0.02, at_s: 0.005, gain_db: 6.020599913279624}
    - layers:
        - {asset: door, source_start_s: 0.0, source_end_s: 0.01, at_s: 0}
        - {asset: door, source_start_s: 0.01, source_end_s: 0.02, at_s: 0.005, gain_db: 6.020599913279624}
";

fn write_asset(library: &Path, amplitude: i16) {
    let path = library.join("door.wav");
    write_stereo_frames(&path, 960, |frame| {
        if frame < 480 {
            amplitude
        } else {
            amplitude / 2
        }
    });
    set_right_channel(&path, |_, left| -left / 2);
    let sha = hash_path(&path).unwrap();
    fs::write(
        library.join("library.yaml"),
        format!(
            "schema: otohane.se-library.v1\nid: fixture\nassets:\n  - id: door\n    path: door.wav\n    sha256: {sha}\n",
            sha = sha.to_hex()
        ),
    )
    .unwrap();
}

fn configure_audition(root: &Path, labels: &str, assets: &[&str]) {
    let work = root.join("work");
    let machine = root.join(".otohane");
    let se = root.join("se");
    for dir in [&work, &machine] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(
        work.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: FIXTURE\noutput: edit\ntracks: [Tr1]\n\
         se:\n  libraries: [../se/library.yaml]\n  labels: se_labels.yaml\n\
         script: script.txt\naudio: {edit: voice.wav}\n",
    )
    .unwrap();
    fs::write(work.join("se_labels.yaml"), labels).unwrap();
    let entries: Vec<_> = assets
        .iter()
        .map(|id| {
            let filename = format!("{id}.wav");
            let sha = hash_path(&se.join(&filename)).unwrap().to_hex();
            json!({"id": id, "path": filename, "sha256": sha})
        })
        .collect();
    fs::write(
        se.join("library.yaml"),
        json!({"schema": "otohane.se-library.v1", "id": "fixture", "assets": entries}).to_string(),
    )
    .unwrap();
}

fn cached_audition(root: &Path, out: &Path, cache: &Path, record: bool, expected: i32) -> Value {
    let verdict = root.join("verdict.json");
    let mut args = os_args!["--out", out, "--cache", cache].to_vec();
    if record {
        args.extend(os_args!["--record-verdict", verdict]);
    }
    se_audition_report(root, &root.join("work"), &args, expected)
}

fn audition_pattern(root: &Path, labels: &str, assets: &[&str]) -> Value {
    configure_audition(root, labels, assets);
    let manifest = se_audition_report(
        root,
        &root.join("work"),
        &os_args!["--out", root.join("preview")],
        0,
    );
    assert!(!fs::read_dir(root.join("preview")).unwrap().any(|entry| {
        entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".otohane-audition-src-")
    }));
    entry(&manifest, "pattern", Some(1))
}

fn preview_pcm(root: &Path, audio: &Value) -> VerifiedPcm24 {
    let path = root
        .join("preview")
        .join(audio["provisional_mix"]["wav"].as_str().unwrap());
    read_verified_pcm24(&path, hash_path(&path).unwrap()).unwrap()
}

#[test]
fn audition_pattern_mono_center_matches_the_minus_three_db_pan_law() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("se")).unwrap();
    write_stereo_frames(&root.join("se/stereo.wav"), 480, |_| 8192);
    write_frames(&root.join("se/mono.wav"), 1, 480, |_| 4096);
    let pattern = audition_pattern(
        root,
        r"
pattern:
  allow_nonverbal_overlap: true
  patterns:
    - layers:
        - {asset: stereo, source_start_s: 0, source_end_s: 0.01, at_s: 0}
        - {asset: mono, source_start_s: 0, source_end_s: 0.01, at_s: 0}
",
        &["stereo", "mono"],
    );
    let pcm = preview_pcm(root, &pattern["pattern_audio"]);
    assert_eq!((pcm.info.channels, pcm.info.frames), (2, 480));
    let expected = 0.25 + 0.125 * 10_f64.powf(-3.0 / 20.0);
    for value in pcm.samples {
        assert!(
            (value - expected).abs() < 1.0 / 8_388_608.0,
            "{value} != {expected}"
        );
    }
    let standalone = preview_pcm(root, &pattern["sources"][1]["audio"]);
    assert_eq!(standalone.info.channels, 1);
    assert_eq!(standalone.samples[0], 0.125);
}

#[test]
fn audition_pattern_selects_the_production_range_after_whole_asset_rate_conversion() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fs::create_dir(root.join("se")).unwrap();
    let asset = root.join("se/native.wav");
    write_stereo_frames(&asset, 1323, |frame| ((frame % 89) * 120 - 5000) as i16);
    let native_rate = 44_100u32;
    let mut wav = fs::read(&asset).unwrap();
    wav[24..28].copy_from_slice(&native_rate.to_le_bytes());
    wav[28..32].copy_from_slice(&(native_rate * 4).to_le_bytes());
    fs::write(&asset, wav).unwrap();
    let pattern = audition_pattern(
        root,
        r"
pattern:
  allow_nonverbal_overlap: true
  patterns:
    - layers:
        - {asset: native, source_start_s: 0.01002267573696145, source_end_s: 0.02, at_s: 0}
",
        &["native"],
    );
    let source = &pattern["sources"][0];
    assert_fields(
        source,
        json!({"source_start_frames": 442, "source_end_frames": 882}),
    );
    let standalone = preview_pcm(root, &source["audio"]);
    assert_eq!(
        (standalone.info.sample_rate, standalone.info.frames),
        (native_rate, 440)
    );

    let full = timeline_rate_media(
        &asset,
        hash_path(&asset).unwrap(),
        SampleRate::new(RATE).unwrap(),
        &root.join("reference"),
    )
    .unwrap();
    let production = read_verified_pcm24(&full.path, hash_path(&full.path).unwrap()).unwrap();
    let pcm = preview_pcm(root, &pattern["pattern_audio"]);
    assert_eq!((pcm.info.sample_rate, pcm.info.frames), (RATE, 479));
    assert_eq!(pcm.samples, production.samples[481 * 2..960 * 2]);
}

fn entry(manifest: &Value, label: &str, pattern: Option<usize>) -> Value {
    array(&manifest["entries"])
        .iter()
        .find(|entry| entry["label"] == label && entry["pattern_number"] == json!(pattern))
        .unwrap()
        .clone()
}

#[test]
fn audition_writes_measured_six_db_steps_and_flags_quiet_source_slices() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    let out = root.join("preview");
    fs::create_dir(root.join("se")).unwrap();
    let asset = root.join("se/effect.wav");
    write_stereo_frames(&asset, 5 * i64::from(RATE), |frame| {
        match frame / i64::from(RATE) {
            0..=2 => 0,
            3 => 4096,
            _ => 64,
        }
    });
    set_right_channel(&asset, |_, left| -left);
    configure_audition(
        root,
        r"
audible: {asset: effect, source_start_s: 3, source_end_s: 4, gain_db: -6}
quiet: {asset: effect, source_start_s: 4, source_end_s: 5}
silent: {asset: effect, source_start_s: 0, source_end_s: 3}
pattern:
  gain_db: 0
  patterns:
    - layers:
        - {asset: effect, source_start_s: 3, source_end_s: 3.1, at_s: 0, gain_db: 12}
",
        &["effect"],
    );
    let audition = |steps: Option<&str>| {
        let mut args = vec!["--out".as_ref(), out.as_os_str()];
        if let Some(steps) = steps {
            args.extend([OsStr::new("--steps"), OsStr::new(steps)]);
        }
        se_audition_report(root, &work, &args, 0)
    };
    let manifest = audition(Some("-6,0,6,12"));
    assert_eq!(manifest, read_json(out.join("audition-manifest.json")));
    let audible = entry(&manifest, "audible", None);
    let silent = entry(&manifest, "silent", None);
    let quiet = entry(&manifest, "quiet", None);
    let pattern = entry(&manifest, "pattern", Some(1));
    assert_eq!(audible["warnings"], json!([]));
    assert_eq!(pattern["warnings"], json!([]));
    assert_eq!(
        manifest["warnings"],
        json!([quiet["warnings"][0], silent["warnings"][0]])
    );
    let near = |actual: f64, expected: f64| {
        assert!((actual - expected).abs() < 0.0001, "{actual} != {expected}");
    };
    for warning in array(&manifest["warnings"]) {
        assert_fields(
            warning,
            json!({"kind": "se_slice_mostly_silent", "recommended_active_range_s": [3.0, 4.0]}),
        );
        near(
            warning["asset_peak_dbfs"].as_f64().unwrap(),
            20.0 * 0.125_f64.log10(),
        );
        near(
            warning["asset_peak_window_rms_dbfs"].as_f64().unwrap(),
            20.0 * 0.125_f64.log10(),
        );
    }
    assert!(silent["warnings"][0]["slice_rms_dbfs"].is_null());
    assert!(silent["warnings"][0]["slice_peak_dbfs"].is_null());
    near(
        quiet["warnings"][0]["slice_rms_dbfs"].as_f64().unwrap(),
        20.0 * (64.0_f64 / 32768.0).log10(),
    );

    for (entry, frames, limited) in [(&audible, u64::from(RATE), false), (&pattern, 4_800, true)] {
        let steps = array(&entry["steps"]);
        assert_eq!(steps.len(), 4);
        let mut previous = None;
        for (step, offset) in steps.iter().zip([-6, 0, 6, 12]) {
            assert_eq!(step["offset_db"], f64::from(offset));
            let path = out.join(step["wav"].as_str().unwrap());
            assert_eq!(
                path.file_name().unwrap(),
                format!("step_{offset}.wav").as_str()
            );
            let sha = hash_path(&path).unwrap();
            assert_eq!(step["wav_sha256"], sha.to_hex());
            let pcm = read_verified_pcm24(&path, sha).unwrap();
            assert_eq!(
                (pcm.info.frames, pcm.info.sample_rate, pcm.info.channels),
                (frames, RATE, 2)
            );
            let peak = pcm.samples.iter().map(|v| v.abs()).fold(0.0, f64::max);
            let power = pcm.samples.iter().map(|v| v * v).sum::<f64>() / pcm.samples.len() as f64;
            let (peak, rms) = (20.0 * peak.log10(), 10.0 * power.log10());
            near(step["peak_dbfs"].as_f64().unwrap(), peak);
            near(step["rms_dbfs"].as_f64().unwrap(), rms);
            if let Some((lower_peak, lower_rms)) = previous {
                near(peak - lower_peak, 6.0);
                near(rms - lower_rms, 6.0);
            }
            if limited && offset == 12 {
                near(peak, -1.0);
            } else if !limited {
                near(
                    step["effective_gain_db"].as_f64().unwrap(),
                    f64::from(offset - 6),
                );
            }
            previous = Some((peak, rms));
        }
    }
    let default = audition(None);
    assert_eq!(entry(&default, "audible", None)["steps"], json!([]));
    assert_eq!(default["warnings"], manifest["warnings"]);
}

#[test]
fn check_reports_pending_labels_until_all_current_patterns_have_a_verdict() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    let out = root.join("preview");
    let cache = root.join("cache.json");
    let verdict = root.join("verdict.json");
    fs::create_dir(root.join("se")).unwrap();
    write_stereo_frames(&root.join("se/effect.wav"), 4_800, |_| 4096);
    let labels = r"
effect: {asset: effect}
pattern:
  patterns:
    - layers:
        - {asset: effect, source_start_s: 0, source_end_s: 0.01, at_s: 0}
    - layers:
        - {asset: effect, source_start_s: 0, source_end_s: 0.02, at_s: 0}
";
    configure_audition(root, labels, &["effect"]);
    write_stereo_frames(&work.join("voice.wav"), 4_800, |_| 0);
    fs::write(work.join("script.txt"), "はじめのことばです\n").unwrap();
    let check = |args: &[&OsStr], exit| {
        cli_report(unrecorded_command(), root, &work, "check", args, exit)["reasons"].clone()
    };
    let pending = |labels: &[&str], blocking| {
        json!([{
            "kind": "edit_finding",
            "detail": {
                "track": "Tr1", "blocking": blocking,
                "finding": {"kind": "se_audition_pending", "labels": labels}
            }
        }])
    };
    let cache_args = os_args!["--audition-cache", cache];
    let gate_args = [
        cache_args[0],
        cache_args[1],
        "--require-se-audition".as_ref(),
    ];
    assert_eq!(check(&[], 0), pending(&["effect", "pattern"], false));
    assert_eq!(
        check(&cache_args, 0),
        pending(&["effect", "pattern"], false)
    );
    assert_eq!(check(&gate_args, 2), pending(&["effect", "pattern"], true));
    assert!(!cache.exists());

    let audition = |record| cached_audition(root, &out, &cache, record, 0);
    let manifest = audition(false);
    let record = |entries: &[Value]| {
        let verdicts: Vec<_> = entries
            .iter()
            .map(|entry| {
                json!({
                    "cache_key":entry["cache_key"],"authority":"owner","verdict":"verified"
                })
            })
            .collect();
        write_json(
            &verdict,
            &json!({"schema":"otohane.se-audition-verdicts.v1","verdicts":verdicts}),
        );
        audition(true);
    };
    record(&[
        entry(&manifest, "effect", None),
        entry(&manifest, "pattern", Some(1)),
    ]);
    assert_eq!(check(&gate_args, 2), pending(&["pattern"], true));
    record(&[entry(&manifest, "pattern", Some(2))]);
    assert_eq!(check(&gate_args, 0), json!([]));
    assert_eq!(check(&cache_args, 0), json!([]));
    fs::write(work.join("se_labels.yaml"), labels.replace("0.02", "0.03")).unwrap();
    assert_eq!(check(&cache_args, 0), pending(&["pattern"], false));
}

#[test]
fn audition_pack_pcm_and_cache_follow_the_current_ranges_and_roles() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    let library = root.join("se");
    let out = root.join("out");
    for dir in [&work, &library, &root.join(".otohane")] {
        fs::create_dir(dir).unwrap();
    }
    fs::write(
        work.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: TEST\noutput: edit\ntracks: [Tr1]\n\
         se:\n  libraries: [../se/library.yaml]\n  labels: se_labels.yaml\n",
    )
    .unwrap();
    let labels = work.join("se_labels.yaml");
    fs::write(&labels, LABELS).unwrap();
    write_asset(&library, 8192);

    let cache = root.join("cache.json");
    let verdict = root.join("verdict.json");
    let cli = |out: &Path, cache: &Path, record, expected| {
        cached_audition(root, out, cache, record, expected)
    };
    let manifest = cli(&out, &cache, false, 0);
    assert_eq!(manifest, read_json(out.join("audition-manifest.json")));
    assert_eq!(array(&manifest["entries"]).len(), 5);
    assert_eq!(manifest["mix_reference"]["kind"], "standard_voice");
    assert!(!cache.exists());
    assert!(!work.join("edit").exists());

    let open = entry(&manifest, "door-open", None);
    let shut = entry(&manifest, "door-close", None);
    let other_role = entry(&manifest, "window-open", None);
    let pattern = entry(&manifest, "pattern", Some(1));
    let open_source = &open["sources"][0];
    assert_eq!(
        open_source["asset_sha256"],
        shut["sources"][0]["asset_sha256"]
    );
    assert_eq!(open_source["asset_id"], "door");
    assert_eq!(open["role"], "door-open");
    assert_fields(
        open_source,
        json!({"source_start_frames": 0, "source_end_frames": 480}),
    );
    assert_eq!(shut["sources"][0]["source_start_frames"], 480);
    assert_ne!(open["cache_key"], shut["cache_key"]);
    assert_ne!(open["cache_key"], other_role["cache_key"]);
    assert_ne!(
        pattern["cache_key"],
        entry(&manifest, "pattern", Some(2))["cache_key"]
    );

    let pcm = |record: &Value| {
        let path = out.join(record["wav"].as_str().unwrap());
        read_verified_pcm24(&path, hash_path(&path).unwrap()).unwrap()
    };
    let near = |actual: f64, expected: f64| {
        assert!((actual - expected).abs() < 2e-7, "{actual} != {expected}")
    };
    let audio = &open_source["audio"];
    assert_eq!(audio["provisional_mix"]["provisional"], true);
    assert_eq!(audio["provisional_mix"]["gain_db"], -6.0);
    near(
        audio["original_peak_dbfs"].as_f64().unwrap(),
        20.0 * 0.25_f64.log10(),
    );
    near(
        audio["original_rms_dbfs"].as_f64().unwrap(),
        10.0 * ((0.25_f64.powi(2) + 0.125_f64.powi(2)) / 2.0).log10(),
    );
    let normalized = pcm(&audio["normalized"]);
    let peak = 10.0_f64.powf(-1.0 / 20.0);
    assert_eq!(
        (
            normalized.info.frames,
            normalized.info.sample_rate,
            normalized.info.channels
        ),
        (480, RATE, 2)
    );
    near(normalized.samples[0], peak);
    near(normalized.samples[1], -peak / 2.0);

    assert_eq!(array(&pattern["sources"]).len(), 2);
    assert_eq!(pattern["sources"][1]["at_s"], 0.005);
    assert_eq!(
        pcm(&pattern["sources"][1]["audio"]["normalized"])
            .info
            .frames,
        480
    );
    assert_eq!(
        pcm(&pattern["sources"][1]["audio"]["provisional_mix"])
            .info
            .frames,
        480
    );
    let mixed = pcm(&pattern["pattern_audio"]["provisional_mix"]);
    let layer0 = 0.25 * 10.0_f64.powf(-6.0 / 20.0);
    let layer1 = 0.125 * 10.0_f64.powf(0.0 / 20.0);
    assert_eq!(
        (
            mixed.info.frames,
            mixed.info.sample_rate,
            mixed.info.channels
        ),
        (720, RATE, 2)
    );
    for (frame, expected) in [
        (0, layer0),
        (239, layer0),
        (240, layer0 + layer1),
        (479, layer0 + layer1),
        (480, layer1),
    ] {
        near(mixed.samples[frame * 2], expected);
        near(mixed.samples[frame * 2 + 1], -expected / 2.0);
    }
    let pattern_normalized = pcm(&pattern["pattern_audio"]["normalized"]);
    near(pattern_normalized.samples[480], peak);
    near(pattern_normalized.samples[481], -peak / 2.0);

    let submitted = json!({"schema":"otohane.se-audition-verdicts.v1","verdicts":[
        {"cache_key":open["cache_key"],"authority":"owner","verdict":"verified"},
        {"cache_key":open["cache_key"],"authority":"ai","verdict":"rejected","note":"check"},
        {"cache_key":shut["cache_key"],"authority":"ai","verdict":"rejected"},
        {"cache_key":other_role["cache_key"],"authority":"ai","verdict":"verified"},
        {"cache_key":pattern["cache_key"],"authority":"owner","verdict":"verified"}
    ]});
    fs::write(&verdict, submitted.to_string()).unwrap();
    cli(&out, &work.join("fit.json"), true, 4);
    assert!(!work.join("fit.json").exists());
    let alias = root.join("source-alias");
    io_fixture::links::link_fixture(&work, &alias, true);
    cli(&alias.join("preview"), &cache, false, 4);
    assert!(!work.join("preview").exists());
    let recorded = cli(&out, &cache, true, 0);
    assert_eq!(recorded, cli(&out, &cache, false, 0));
    for (name, status, warned) in [
        ("door-open", "verified", true),
        ("door-close", "unheard", true),
        ("window-open", "unheard", false),
    ] {
        let fit = &entry(&recorded, name, None)["fit"];
        assert_eq!(fit["status"], status);
        assert_eq!(fit["ai"]["warning"], warned);
    }
    assert_eq!(
        entry(&recorded, "pattern", Some(1))["fit"]["status"],
        "verified"
    );

    let original_cache = fs::read(&cache).unwrap();
    for (revision, name, number, previous) in [
        (
            LABELS.replace(
                "door-open: {asset: door, source_start_s: 0.0",
                "door-open: {asset: door, source_start_s: 0.001",
            ),
            "door-open",
            None,
            &open,
        ),
        (
            LABELS.replace("door-open:", "main-door-open:"),
            "main-door-open",
            None,
            &open,
        ),
        (
            LABELS.replace("at_s: 0.005", "at_s: 0.006"),
            "pattern",
            Some(1),
            &pattern,
        ),
        (
            LABELS.replace("gain_db: 6.020599913279624", "gain_db: 5.0"),
            "pattern",
            Some(1),
            &pattern,
        ),
    ] {
        fs::write(&labels, revision).unwrap();
        let changed = entry(&cli(&out, &cache, false, 0), name, number);
        assert_ne!(changed["cache_key"], previous["cache_key"]);
        assert_eq!(changed["fit"]["status"], "unheard");
    }
    fs::write(&labels, LABELS).unwrap();
    write_asset(&library, 8194);
    let changed = entry(&cli(&out, &cache, false, 0), "door-open", None);
    assert_ne!(
        changed["sources"][0]["asset_sha256"],
        open_source["asset_sha256"]
    );
    assert_ne!(changed["cache_key"], open["cache_key"]);
    assert_eq!(changed["fit"]["status"], "unheard");
    cli(&out, &cache, true, 4);
    assert_eq!(fs::read(&cache).unwrap(), original_cache);

    let build = "a".repeat(64);
    let project = "TEST_Tr1";
    let artifacts = work.join("edit").join(project).join(&build);
    let publications = work.join("edit/.otohane");
    fs::create_dir_all(&artifacts).unwrap();
    fs::create_dir(&publications).unwrap();
    let mix = artifacts.join("mix.wav");
    write_stereo_frames(&mix, 960, |_| 8192);
    let mix_sha = hash_path(&mix).unwrap().to_hex();
    let report = json!({
        "build_id":build,"status":"incomplete","reasons":[],"checks":{},"snapshot_sha256":build,
        "analysis_id":build,"timeline_sha256":build,"decisions_sha256":build,"output_wav_sha256":{"mix":mix_sha},
        "gain":{"median_lufs":-41.0,"common_gain_db":10.0,"tracks":{}}
    }).to_string();
    fs::write(artifacts.join("build-report.json"), &report).unwrap();
    fs::write(
        artifacts.join("build-report.sha256"),
        format!("{:x}", Sha256::digest(&report)),
    )
    .unwrap();
    fs::write(
        publications.join(format!("{project}.json")),
        json!({"build_id":build,"analysis_id":build,"analysis_root":"analysis","edit_ledger":"decisions"})
            .to_string(),
    )
    .unwrap();
    let referenced = cli(&out, &cache, false, 0);
    assert_eq!(referenced["mix_reference"]["kind"], "published_build");
    assert_eq!(referenced["mix_reference"]["build_id"], build);
    assert_eq!(referenced["mix_reference"]["voice_median_lufs"], -41.0);
    assert_eq!(
        entry(&referenced, "door-open", None)["sources"][0]["audio"]["provisional_mix"]["gain_db"],
        4.0
    );
}

#[test]
fn generated_take_stays_separate_until_adoption_and_requires_fresh_audition() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let work = root.join("work");
    fs::create_dir(root.join("se")).unwrap();
    configure_audition(root, "schema: otohane.se-labels.v1\nlabels: {}\n", &[]);
    fs::write(work.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: FIXTURE\noutput: edit\ntracks: [Tr1]\nse: {labels: se_labels.yaml}\nscript: script.txt\naudio: {edit: voice.wav}\n").unwrap();
    write_stereo_frames(&work.join("voice.wav"), 4800, |_| 0);
    fs::write(work.join("script.txt"), "はじめのことばです\n").unwrap();
    let source = root.join("raw.wav");
    write_stereo_frames(&source, 24000, |i| if i % 96 < 48 { 1000 } else { -1000 });
    let call = |args: &[&OsStr], code| {
        let result = unrecorded_command()
            .current_dir(root)
            .env("OTOHANE_HOME", root.join(".otohane"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(code), "{result:?}");
        serde_json::from_slice::<Value>(&result.stdout).unwrap()
    };
    let crop = root.join("crop.wav");
    let trim = os_args![
        "audio",
        "trim",
        source,
        "--start",
        "0.01",
        "--end",
        "0.41",
        "--fade-in",
        "0.001",
        "--out",
        crop
    ];
    assert_eq!(call(&trim, 0)["frames"], 19200);
    call(&trim, 4);
    call(
        &os_args!["audio", "trim", source, "--start", "0", "--end", "1", "--out", "bad.wav"],
        4,
    );
    assert!(!root.join("bad.wav").exists());
    assert_eq!(call(&os_args!["audio", "inspect", crop], 0)["channels"], 2);
    assert_eq!(
        call(
            &os_args!["audio", "compare", "--reference", crop, "--candidate", crop],
            0
        )["candidate_minus_reference"]["peak_dbfs"],
        0.0
    );
    assert!(call(&os_args!["audio", "loop-check", crop], 0)["findings"].is_array());
    let cache = root.join("cache.json");
    let check = |exit| {
        cli_report(
            unrecorded_command(),
            root,
            &work,
            "check",
            &os_args!["--audition-cache", cache, "--require-se-audition"],
            exit,
        )["reasons"]
            .clone()
    };
    let before = check(0);
    let take = work.join("selected");
    let import = os_args!["se", "import", crop, "--label", "door", "--out", take];
    assert_eq!(call(&import, 0)["adopted"], false);
    call(&import, 4);
    assert_eq!(check(0), before);
    fs::write(
        work.join("script.txt"),
        "[SE: door]\nはじめのことばです\n[SE: door]\n",
    )
    .unwrap();
    let brief = os_args!["se", "brief", work];
    let cues = call(&brief, 0);
    assert_eq!(cues["cues"].as_array().unwrap().len(), 2);
    assert_eq!(cues["cues"][0]["state"], "unresolved");
    fs::write(
        work.join("se_labels.yaml"),
        "schema: otohane.se-labels.v1\nlabels:\n  door: {path: selected/take.wav}\n",
    )
    .unwrap();
    assert_eq!(call(&brief, 0)["cues"][1]["state"], "bound");
    check(2);
    let out = root.join("preview");
    let manifest = cached_audition(root, &out, &cache, false, 0);
    let key = entry(&manifest, "door", None)["cache_key"].clone();
    write_json(
        root.join("verdict.json"),
        &json!({"schema":"otohane.se-audition-verdicts.v1","verdicts":[{"cache_key":key,"authority":"owner","verdict":"verified"}]}),
    );
    cached_audition(root, &out, &cache, true, 0);
    check(0);
    write_stereo_frames(&take.join("take.wav"), 19200, |_| 123);
    check(2);
}

#[test]
fn brief_preserves_inline_and_standalone_event_positions() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: FIXTURE\noutput: edit\ntracks: [Tr1]\nscript: script.yaml\naudio: {edit: voice.wav}\n").unwrap();
    fs::write(
        root.join("script.yaml"),
        r#"schema: otohane.script.v1
variant: recording
cast: {a: {}}
timeline:
  - {id: b0001, kind: se_event, mode: standalone_gap, se: {id: se0001, label: door, at: start}}
  - id: b0002
    kind: utterance
    speaker: a
    text: はじめのことばです
    cues: {q: {codepoint_offset: 1}}
    se_events:
      - {id: se0002, label: door, at: "cue:q"}
      - {id: se0003, label: door, at: end}
  - {id: b0003, kind: se_event, mode: standalone_gap, se: {id: se0004, label: door, at: end}}
"#,
    )
    .unwrap();
    let result = unrecorded_command()
        .current_dir(root)
        .env("OTOHANE_HOME", root.join(".otohane"))
        .args(["se", "brief", ".", "--json"])
        .output()
        .unwrap();
    assert!(result.status.success(), "{result:?}");
    let brief: Value = serde_json::from_slice(&result.stdout).unwrap();
    let positions: Vec<_> = brief["cues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|cue| cue["script_at"].as_str().unwrap())
        .collect();
    assert_eq!(positions, ["start", "cue:q", "end", "end"]);
}
