use super::support::*;
use std::{ffi::OsStr, fs, sync::Arc};

use otohane_io::{audio::read_verified_pcm24, snapshot::hash_path, timeline};
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId, SourceMaterial},
    interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange},
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    time::{Clock, SampleRate},
    timeline::{
        ClipRequest, FadeLaw, GapPurpose, ItemRequest, SeamRequest, SilentGap, TimelineIr,
        TransitionRequest,
    },
};
use serde_json::{json, Value};

#[test]
fn probe_rejects_build_report_without_parent() {
    let fixture = Fixture::new();
    let root = fixture.root.path();
    let report = cli_report(
        cli_command(),
        root,
        root,
        "probe",
        &cli_args![
            "--track",
            "Tr1",
            "--from",
            "build",
            "--build-report",
            "/",
            "--range",
            "0:1"
        ],
        4,
    );
    assert_eq!(
        report["error"],
        "--build-report には親ディレクトリのあるファイルを指定します"
    );
}

#[test]
fn probe_connects_pcm_and_sealed_timeline_in_both_directions() {
    let source_start = 7;
    let sample = |frame: i64| {
        let offset = frame - source_start;
        let frequency = match offset {
            0..960 => 100.0,
            1920..2880 => 1000.0,
            _ => return 0,
        };
        (8000.0 * (std::f64::consts::TAU * frequency * offset as f64 / f64::from(RATE)).sin())
            .round() as i16
    };
    let fixture = Fixture::with_prepared(
        false,
        false,
        48_960,
        |path, _, _, _| {
            write_stereo_frames(path, FRAMES, sample);
            set_right_channel(path, |_, left| left / 2);
        },
        prepared,
    );
    let root = fixture.root.path();
    let snapshot = &fixture.track.snapshot;
    let bundle = snapshot.bundle();
    let source = |lo, hi| SourceRange::from_values(bundle.clock(), lo, hi).unwrap();
    let clean =
        DisjointSpans::new(bundle.clock(), vec![source(2007, 2087), source(2807, 2907)]).unwrap();
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle.clone(),
            DisjointSpans::empty(bundle.clock()),
            DisjointSpans::empty(bundle.clock()),
            clean,
        )
        .unwrap(),
    );
    let program = Clock::new(8, bundle.clock().rate()).unwrap();
    let asset_rate = SampleRate::new(24_000).unwrap();
    let asset_clock = Clock::new(9, asset_rate).unwrap();
    let asset = SeAsset::new(
        asset_clock,
        MediaAsset::new(
            MediaId::new("tap").unwrap(),
            asset_rate,
            100,
            Channels::Stereo,
        )
        .unwrap(),
    )
    .unwrap();
    let effect = SePlacement::repeat(
        SePlacementId::new("placement").unwrap(),
        asset,
        AssetRange::from_values(asset_clock, 10, 40).unwrap(),
        ProgramRange::from_values(program, 3750, 3950).unwrap(),
        GainDb::new(-6.0).unwrap(),
        Pan::center(),
    )
    .unwrap()
    .with_linear_fades(0, 48)
    .unwrap();
    assert_eq!(effect.loop_offset_frames(), 28);
    let clip = |id, range| {
        ItemRequest::Voice(
            ClipRequest::new(id, Arc::clone(&material), range, GainDb::unity()).unwrap(),
        )
    };
    let ramps = |index, left_out, right_in| {
        SeamRequest::new(
            index,
            TransitionRequest::Ramps {
                left_out,
                right_in,
                law: FadeLaw::Linear,
            },
        )
    };
    let gap = |frames, purpose| {
        ItemRequest::Silence(SilentGap::new(frames, purpose, "test-gap").unwrap())
    };
    let ir = TimelineIr::new(
        program,
        vec![
            clip("left", source(7, 2007)),
            clip("right", source(2907, 4707)),
            gap(150, GapPurpose::DeclaredPause),
            gap(50, GapPurpose::SeSpacing),
            clip("after", source(4707, 4807)),
            gap(50, GapPurpose::Tail),
        ],
        vec![
            SeamRequest::new(
                0,
                TransitionRequest::Crossfade {
                    before: 100,
                    after: 80,
                    law: FadeLaw::EqualPower,
                },
            ),
            ramps(1, 96, 0),
            ramps(3, 0, 48),
            ramps(4, 48, 0),
        ],
        vec![effect],
    )
    .unwrap();
    let published = timeline::encode(snapshot, &ir).unwrap();
    let analysis = fixture.analysis.join(fixture.analysis_id.to_hex());
    let build_id = "a".repeat(64);
    let build = root.join(&build_id);
    fs::create_dir(&build).unwrap();
    let timeline_file = build.join("timeline.json");
    fs::write(&timeline_file, published.bytes.as_slice()).unwrap();
    let mix = build.join("mix.wav");
    write_stereo_frames(&mix, ir.length(), |frame| frame as i16);
    let build_report = build.join("build-report.json");
    let seal = build.join("build-report.sha256");
    save_pretty_json(
        &build_report,
        &json!({
            "build_id": build_id, "snapshot_sha256": snapshot.identity().to_hex(), "analysis_id": fixture.analysis_id.to_hex(),
            "timeline_sha256": published.sha256.to_hex(), "decisions_sha256": "d".repeat(64),
            "gain": {"median_lufs": -25.0, "common_gain_db": 0.0, "tracks": {}},
            "status": "incomplete", "reasons": [], "checks": {}, "output_wav_sha256": {"mix": hash_path(&mix).unwrap().to_hex()},
        }),
    );
    fs::write(&seal, hash_path(&build_report).unwrap().to_hex()).unwrap();
    let probe = |args: &[&OsStr], exit| {
        let mut full_args = vec!["--track".as_ref(), "Tr1".as_ref()];
        full_args.extend(args);
        cli_report(cli_command(), root, root, "probe", &full_args, exit)
    };
    let run_build = |range: &str, exit| {
        probe(
            &cli_args![
                "--from",
                "build",
                "--build-report",
                build_report,
                "--range",
                range
            ],
            exit,
        )
    };
    let run_source = |range: &str, extra: &[&OsStr], exit| {
        let mut args = cli_args![
            "--from",
            "source",
            "--analysis",
            analysis,
            "--build-report",
            build_report,
            "--range",
            range
        ]
        .to_vec();
        args.extend(extra);
        probe(&args, exit)
    };
    let output = root.join("probe-output");
    let result = run_source("7:2888", &cli_args!["--out", output], 0);
    assert_fields(
        &result,
        json!({"schema": "otohane.probe.v1", "window_frames": 960}),
    );
    assert_eq!(result["build"]["measured_status"], "incomplete");
    assert_eq!(result["windows"][3]["range"], json!([2887, 2888]));
    assert!((result["windows"][0]["l_minus_r_db"].as_f64().unwrap() - 6.02).abs() < 0.01);
    assert!(result["windows"][0]["low_band_ratio"].as_f64().unwrap() > 0.999);
    assert!(result["windows"][2]["low_band_ratio"].as_f64().unwrap() < 1e-6);
    assert_eq!(
        result["summary"]["active_ranges"],
        json!([[7, 967], [1927, 2887]])
    );
    let cut = output.join("probe.wav");
    let pcm = read_verified_pcm24(&cut, hash_path(&cut).unwrap()).unwrap();
    assert_eq!(pcm.info.frames, 2881);
    for (frame, stereo) in (7..2888).zip(pcm.samples.as_chunks::<2>().0) {
        let left = sample(frame);
        assert_eq!(
            *stereo,
            [f64::from(left) / 32768.0, f64::from(left / 2) / 32768.0]
        );
    }
    let minted = run_source("7:4800", &cli_args!["--mint", "2880:4800"], 0);
    let mint = &minted["mint"];
    assert_fields(mint, json!({"frame": 4320, "window": [3840, 4800]}));
    assert_eq!(
        mint["id"],
        format!(
            "mint:{}:4320",
            hash_path(&root.join("edit.wav")).unwrap().to_hex()
        )
    );
    let loud = run_source("7:2888", &cli_args!["--mint", "1920:2880"], 4);
    assert!(loud["error"].as_str().unwrap().contains("静かな 20 ms 窓"));
    run_source("7:2888", &cli_args!["--mint", "1927:1928"], 4);
    run_source("7:2888", &cli_args!["--mint", "0:7"], 4);
    run_source("0:384001", &cli_args!["--mint"], 4);
    run_build("0:4151", 4);
    let source_only = probe(
        &cli_args![
            "--from",
            "source",
            "--analysis",
            analysis,
            "--range",
            "7:967"
        ],
        0,
    );
    assert_eq!(source_only["mapping"], Value::Null);
    assert_eq!(source_only["summary"]["active_ranges"], json!([[7, 967]]));

    let mapping = |segments: Value, unmapped: Value| {
        json!({
            "source_clock": {
                "id": 7, "sample_rate": 48000,
                "sha256": hash_path(&root.join("edit.wav")).unwrap().to_hex(), "frames": 384_000,
            },
            "build_clock": {"id": 8, "sample_rate": 48000, "frames": 4150},
            "segments": segments,
            "unmapped_source": unmapped,
        })
        .to_string()
    };
    assert_eq!(
        run_build("1890:1910", 0)["mapping"].to_string(),
        mapping(
            json!([
                {
                    "program": [1890, 1900],
                    "voice": {"kind": "voice", "source": [1897, 1907], "clip_id": "left", "gain_db": 0.0},
                    "se": [],
                },
                {
                    "program": [1900, 1910],
                    "voice": {
                        "kind": "crossfade", "program": [1900, 2080], "seam_frame": 2000, "law": "equal_power",
                        "left": {
                            "clip_id": "left", "source": [1907, 1917], "gain_db": 0.0,
                            "weight_first": 1.0, "weight_last": 0.996_882_812_280_002_2,
                        },
                        "right": {
                            "clip_id": "right", "source": [2807, 2817], "gain_db": 0.0,
                            "weight_first": 0.0, "weight_last": 0.078_896_505_503_817_81,
                        },
                    },
                    "se": [],
                },
            ]),
            json!([])
        )
    );
    let effect = |source: [i64; 2]| {
        json!([{
            "placement_id": "placement", "asset_id": "tap", "asset_clock_id": 9, "asset_sample_rate": 24000,
            "source": source, "iteration": 1, "gain_db": -6.0, "pan": 0.0, "asset_channels": 2,
            "measured_levels": null,
        }])
    };
    assert_eq!(
        run_build("3790:3801", 0)["mapping"].to_string(),
        mapping(
            json!([
                {
                    "program": [3790, 3800],
                    "voice": {"kind": "voice", "source": [4697, 4707], "clip_id": "right", "gain_db": 0.0},
                    "se": effect([14, 19]),
                },
                {
                    "program": [3800, 3801],
                    "voice": {
                        "kind": "silence", "source": null,
                        "gap_purpose": "declared_pause", "reference_id": "test-gap",
                    },
                    "se": effect([19, 20]),
                },
            ]),
            json!([])
        )
    );
    let mapped = run_build("1850:4150", 0);
    let segments = array(&mapped["mapping"]["segments"]);
    assert_eq!(segments[0]["voice"]["source"], json!([1857, 1907]));
    let back = |voice: &Value| {
        let span = &voice["source"];
        run_source(&format!("{}:{}", span[0], span[1]), &[], 0)["mapping"]["segments"][0]["program"]
            .clone()
    };
    assert_eq!(back(&segments[0]["voice"]), segments[0]["program"]);
    let crossfade = &segments[1];
    assert_eq!(crossfade["program"], json!([1900, 2080]));
    for (side, source, first, last) in [
        ("left", [1907, 2087], 1.0, 0.0),
        ("right", [2807, 2987], 0.0, 1.0),
    ] {
        let voice = &crossfade["voice"][side];
        assert_fields(
            voice,
            json!({"source":source,"weight_first":first,"weight_last":last}),
        );
        assert_eq!(back(voice), crossfade["program"]);
    }
    assert_eq!(
        run_source("2087:2807", &[], 0)["mapping"]["unmapped_source"],
        json!([[2087, 2807]])
    );
    let at = |start| {
        segments
            .iter()
            .find(|row| row["program"][0] == start)
            .unwrap()
    };
    for (at_frame, source, iteration) in [
        (3750, [24, 40], 0),
        (3782, [10, 19], 1),
        (3842, [10, 40], 2),
    ] {
        assert_fields(
            &at(at_frame)["se"][0],
            json!({"source":source,"iteration":iteration}),
        );
    }
    assert_eq!(at(3800)["se"][0]["source"], json!([19, 40]));
    assert_fields(
        &at(3842)["se"][0],
        json!({"gain_db":-6.0,"asset_sample_rate":24000}),
    );
    for (start, purpose) in [
        (3800, "declared_pause"),
        (3950, "se_spacing"),
        (4100, "tail"),
    ] {
        assert_eq!(at(start)["voice"]["source"], Value::Null);
        assert_eq!(at(start)["voice"]["gap_purpose"], purpose);
    }
    assert_eq!(at(4000)["voice"]["clip_id"], "after");
    assert_eq!(at(4000)["voice"]["source"], json!([4707, 4807]));
    assert_eq!(back(&at(4000)["voice"]), json!([4000, 4100]));
    assert_eq!(
        run_source("4657:4707", &[], 0)["mapping"]["segments"][0],
        *at(3750)
    );

    let sealed_report = fs::read(&build_report).unwrap();
    for (pointer, value, message) in [
        (
            "/schema",
            json!("otohane.timeline.v1"),
            "timeline.json が指定の build とトラックに一致しません",
        ),
        (
            "/program_frames",
            json!(4151),
            "timeline のフレーム範囲が不正です",
        ),
        (
            "/audio/0/role",
            json!("delivery"),
            "timeline に原音の参照がありません",
        ),
        (
            "/audio/0/media_id",
            json!("another:edit"),
            "timeline.json が指定の build とトラックに一致しません",
        ),
    ] {
        let mut document: Value = serde_json::from_slice(&published.bytes).unwrap();
        *document.pointer_mut(pointer).unwrap() = value;
        save_pretty_json(&timeline_file, &document);
        assert_eq!(
            run_build("0:4", 4)["error"],
            "timeline.json が build-report の SHA-256 と一致しません"
        );
        let mut report: Value = serde_json::from_slice(&sealed_report).unwrap();
        report["timeline_sha256"] = json!(hash_path(&timeline_file).unwrap().to_hex());
        save_pretty_json(&build_report, &report);
        fs::write(&seal, hash_path(&build_report).unwrap().to_hex()).unwrap();
        assert_eq!(run_build("0:4", 4)["error"], message);
        fs::write(&build_report, &sealed_report).unwrap();
        fs::write(&seal, hash_path(&build_report).unwrap().to_hex()).unwrap();
    }
    fs::write(&timeline_file, &published.bytes).unwrap();

    fs::write(&seal, "0".repeat(64)).unwrap();
    run_build("0:4", 4);
    fs::write(&seal, hash_path(&build_report).unwrap().to_hex()).unwrap();
    fs::write(&timeline_file, b"{}").unwrap();
    run_build("0:4", 4);
}

#[test]
fn probe_mint_accepts_pause_valley_up_to_spike_margin_and_rejects_speech() {
    let sample = |frame: i64| {
        let polarity = if frame % 4 < 2 { 1 } else { -1 };
        let amplitude = match frame {
            9_600..11_520 => 600,
            11_520..19_200 => 1_000,
            _ => 100,
        };
        amplitude * polarity
    };
    let fixture = Fixture::with_prepared(
        false,
        false,
        48_960,
        |path, _, _, _| write_stereo_frames(path, FRAMES, sample),
        prepared,
    );
    let root = fixture.root.path();
    let analysis = fixture.analysis.join(fixture.analysis_id.to_hex());
    let run_mint = |range: &str, exit| {
        cli_report(
            cli_command(),
            root,
            root,
            "probe",
            &cli_args![
                "--track",
                "Tr1",
                "--from",
                "source",
                "--analysis",
                analysis,
                "--range",
                "9600:19200",
                "--mint",
                range
            ],
            exit,
        )
    };
    let valley = run_mint("9600:11520", 0);
    assert_eq!(valley["mint"]["frame"], 10_080);
    assert_eq!(valley["mint"]["window"], json!([9_600, 10_560]));
    let speech = run_mint("11520:19200", 4);
    assert!(speech["error"]
        .as_str()
        .unwrap()
        .contains("静かな 20 ms 窓"));
}
