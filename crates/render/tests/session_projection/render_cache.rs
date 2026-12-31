use super::fixtures::{
    background_noise, binary, catalog_wave, configure, full_voice_ir, place_once, prepare, voice_ir,
};
use super::test_wave::wave_samples;
use otohane_plan::interval::{AssetRange, DisjointSpans};
use otohane_plan::se::Pan;
use otohane_plan::time::Clock;
use otohane_plan::timeline::TimelineIr;
use std::{fs, path::Path};

const TEST: &str =
    "render_cache::soundcraft_se_gain_only_rebuild_reuses_voice_and_matches_cold_build";
const ROOT: &str = "OTOHANE_RENDER_CACHE_TEST_ROOT";

fn run_child(root: &Path, cache: &str) {
    let status = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--ignored", "--exact", TEST])
        .env(ROOT, root)
        .env("OTOHANE_BUILD_CACHE_DIR", root.join("cache"))
        .env("OTOHANE_BUILD_CACHE", cache)
        .env("OTOHANE_BUILD_TIMING", "1")
        .env_remove("OTOHANE_BUILD_TIMING_JSON")
        .status()
        .unwrap();
    assert!(status.success(), "cache test child failed ({cache})");
}

fn timed<T>(run: impl FnOnce() -> T) -> (T, serde_json::Value) {
    use otohane_render::build_timing;
    let _guard = build_timing::install().unwrap();
    let value = run();
    let stages = build_timing::finish().unwrap()["stages"].clone();
    (value, stages)
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn soundcraft_se_gain_only_rebuild_reuses_voice_and_matches_cold_build() {
    use otohane_plan::measurement::MeasurementState;

    use otohane_render::{
        dialogue_qc::DialogueEvidence,
        program::{archive_se_levels, render_program},
        voice_build::render_with_work_and_qc_with_runtime,
    };

    let binary = binary();
    let Some(work) = std::env::var_os(ROOT).map(std::path::PathBuf::from) else {
        let root = tempfile::tempdir().unwrap();
        run_child(root.path(), "on");
        return;
    };
    let work = work.as_path();
    let cache = work.join("cache");
    let cold = std::env::var("OTOHANE_BUILD_CACHE").as_deref() == Ok("off");
    configure(work, "cachetest", "edit: edit.wav", &["tap"]);
    let rate = 48_000u32;
    wave_samples(
        &work.join("edit.wav"),
        rate,
        2,
        10 * rate,
        |frame, channel| background_noise(frame) + 100 * channel as i16,
    );
    let (entry, asset) = catalog_wave(work, "tap", None, 3, rate, 1, rate, |frame, _| {
        if frame % 48 < 24 {
            2500
        } else {
            -2500
        }
    });
    let track = prepare(work, &[entry]);
    let bundle = track.snapshot.bundle();
    let source_clock = bundle.clock();
    let program_clock = Clock::new(2, source_clock.rate()).unwrap();
    let make_voice = |gain| full_voice_ir(bundle, gain);
    let asset_clock = asset.clock();
    let crop = asset.extent();
    let with_se = |voice: &TimelineIr, crop, gain| {
        let placements = [("tap", 0, gain), ("steady", 48000, -20.0)].map(|(id, start, gain)| {
            place_once(
                id,
                &asset,
                crop,
                program_clock.at(start).unwrap(),
                gain,
                Pan::center(),
            )
        });
        voice.clone().with_added_se(placements.into()).unwrap()
    };
    let voice = make_voice(0.0);
    let initial_ir = with_se(&voice, crop, -6.0);
    let final_ir = with_se(&voice, crop, -12.0);
    let empty_spans = DisjointSpans::empty(source_clock);
    let coverage = DisjointSpans::new(source_clock, vec![bundle.extent()]).unwrap();
    let dialogue = DialogueEvidence {
        snapshot_sha256: track.snapshot.identity(),
        pairs: vec![],
        readings: &empty_spans,
        coverage: &coverage,
        vocal: &coverage,
        nonlexical: &empty_spans,
    };
    let render = |ir: &TimelineIr, name: &str| {
        render_program(&track, ir, work, &binary, &work.join(name)).unwrap()
    };
    let measure = |ir: &TimelineIr, name: &str| {
        let built = render(ir, name);
        let levels = archive_se_levels(
            &track.snapshot,
            ir,
            &built.soundcraft,
            &work.join(name).join("soundcraft"),
            &binary,
            Some(&dialogue),
            (None, None),
        )
        .unwrap();
        (built, levels)
    };
    let split = voice_ir(
        bundle,
        0.0,
        &[("first", 0, 192000), ("second", 288000, 480000)],
    );
    let qc_ir = |gain| {
        with_se(
            &split,
            AssetRange::from_values(asset_clock, 0, 24000).unwrap(),
            gain,
        )
    };
    let voice_build = |ir: &TimelineIr, name: &str| {
        render_with_work_and_qc_with_runtime(
            &track,
            ir,
            &track.load_build_work(work).unwrap(),
            Path::new(&binary),
            &work.join(name),
            None,
            otohane_render::voice_build::VoiceQcInputs {
                dialogue: Some(&dialogue),
                ledger: None,
            },
            None,
        )
        .unwrap()
    };
    if cold {
        let (_, levels) = measure(&final_ir, "cold-final");
        fs::write(work.join("cold-final.levels"), format!("{levels:?}")).unwrap();
        let qc = voice_build(&qc_ir(-12.0), "qc-cold");
        fs::write(work.join("qc-cold.measurements"), format!("{:?}", qc.qc)).unwrap();
        return;
    }
    let entries = |kind: &str| {
        fs::read_dir(cache.join("v1").join(kind))
            .map(|dir| dir.count())
            .unwrap_or(0)
    };
    measure(&initial_ir, "initial");
    assert_eq!(entries("voice-render"), 1);
    let ((_, warm_levels), stages) = timed(|| measure(&final_ir, "warm-final"));
    assert!(stages["soundcraft_bounce_voice"].is_null());
    for stage in [
        "soundcraft_bounce_se",
        "soundcraft_bounce_mix",
        "isolated_se_bounce",
    ] {
        assert_eq!(stages[stage]["process_launches"], 1);
    }
    assert_eq!(entries("voice-render"), 1);
    run_child(work, "off");
    assert_eq!(
        format!("{warm_levels:?}"),
        fs::read_to_string(work.join("cold-final.levels")).unwrap()
    );
    let sc = work.join("warm-final/soundcraft");
    let recheck = || {
        otohane_render::program::check_archived_se_levels(
            &track.snapshot,
            &final_ir,
            &sc,
            Some(&dialogue),
            None,
        )
        .unwrap()
    };
    assert_eq!(warm_levels, recheck());
    let mut receipts: Vec<_> = fs::read_dir(sc.join("se-stems"))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
        .collect();
    receipts.sort();
    let [first, second] = receipts.as_slice() else {
        panic!("expected two isolated stems")
    };
    let bytes = fs::read(first).unwrap();
    fs::write(first, fs::read(second).unwrap()).unwrap();
    assert!(recheck().iter().any(|result| matches!(result.state(),
        MeasurementState::Unmeasured { reason } if reason.contains("receipt hash differs"))));
    fs::write(first, bytes).unwrap();

    let program_receipt = sc.join("se-qc.json");
    let bytes = fs::read(&program_receipt).unwrap();
    let mut legacy: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    legacy.as_object_mut().unwrap().remove("isolated_receipts");
    fs::write(&program_receipt, serde_json::to_vec(&legacy).unwrap()).unwrap();
    assert!(recheck().iter().all(|result| matches!(result.state(),
        MeasurementState::Unmeasured { reason } if reason.contains("legacy SE stem receipt"))));
    fs::write(program_receipt, bytes).unwrap();
    let compare = |build: &str, file: &str| {
        assert_eq!(
            fs::read(work.join(build).join(file)).unwrap(),
            fs::read(work.join("cold-final").join(file)).unwrap(),
            "{build}/{file}"
        )
    };
    for file in [
        "soundcraft/voice.wav",
        "soundcraft/se.wav",
        "soundcraft/mix.wav",
        "build-report.json",
        "soundcraft/render-manifest.json",
    ] {
        compare("warm-final", file);
    }
    let payload = fs::read_dir(cache.join("v1/voice-render"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path()
        .join("voice.wav");
    let mut corrupt = fs::read(&payload).unwrap();
    *corrupt.last_mut().unwrap() ^= 0xff;
    fs::write(payload, corrupt).unwrap();
    for (name, launches) in [("corrupt-final", Some(1)), ("repaired-final", None)] {
        let (_, stages) = timed(|| render(&final_ir, name));
        assert_eq!(
            stages["soundcraft_bounce_voice"]["process_launches"].as_u64(),
            launches
        );
        for file in [
            "soundcraft/voice.wav",
            "soundcraft/se.wav",
            "soundcraft/mix.wav",
        ] {
            compare(name, file);
        }
    }
    render(&with_se(&make_voice(-1.0), crop, -6.0), "voice-changed");
    assert_eq!(entries("voice-render"), 2);
    let qc_entries = || entries("voice-qc");
    let before_qc = qc_entries();
    let initial_qc = voice_build(&qc_ir(-6.0), "qc-initial");
    assert!(
        matches!(
            initial_qc.qc.cutcheck.state(),
            MeasurementState::Measured(_)
        ),
        "the synthetic source must be alignable: {:?}",
        initial_qc.qc.cutcheck.state()
    );
    assert_eq!(
        qc_entries(),
        before_qc + 2,
        "the cold Voice build stores the alignment and the seam levels"
    );
    let (warm_qc, stages) = timed(|| voice_build(&qc_ir(-12.0), "qc-warm"));
    for stage in ["soundcraft_bounce_voice", "cutcheck_alignment"] {
        assert!(stages[stage].is_null());
    }
    assert_eq!(
        qc_entries(),
        before_qc + 2,
        "warm Voice QC must reuse its entries"
    );
    assert!(
        warm_qc
            .qc
            .seams
            .iter()
            .any(|seam| matches!(seam.state(), MeasurementState::Measured(_))),
        "the split timeline must measure its seam: {:?}",
        warm_qc.qc.seams
    );
    assert_eq!(
        format!("{:?}", warm_qc.qc),
        fs::read_to_string(work.join("qc-cold.measurements")).unwrap(),
        "cached Voice QC measurements differ from a cold build"
    );
    for file in [
        "timeline.json",
        "soundcraft/voice.wav",
        "soundcraft/se.wav",
        "soundcraft/mix.wav",
    ] {
        assert_eq!(
            fs::read(work.join("qc-warm").join(file)).unwrap(),
            fs::read(work.join("qc-cold").join(file)).unwrap(),
            "{file}"
        );
    }
}
