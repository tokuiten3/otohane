use super::fixtures::{
    binary, catalog_wave, configure, full_voice_ir, place_once, prepare, render, repeated,
};
use super::test_wave::wave_samples;
use otohane_plan::interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange};
use otohane_plan::se::{Pan, SeAsset};
use otohane_plan::snapshot::ContentHash;
use otohane_plan::time::Clock;
use otohane_render::program::ProgramRender;
use std::{fs, path::Path};

fn assert_manifest_records(rendered: &ProgramRender, output: &Path) -> serde_json::Value {
    let soundcraft = output.join("soundcraft");
    let manifest: serde_json::Value =
        serde_json::from_slice(&fs::read(soundcraft.join("render-manifest.json")).unwrap())
            .unwrap();
    let report = serde_json::to_value(&rendered.se_report).unwrap();
    for field in ["se_rate_conversions", "pan_mapping", "placement_sources"] {
        assert_eq!(manifest[field], report[field], "{field}");
    }
    for media in rendered
        .soundcraft
        .media
        .iter()
        .filter(|media| media.media_id.starts_with("se:"))
    {
        let bundled = soundcraft.join("session").join(&media.path);
        assert_eq!(
            otohane_io::snapshot::hash_path(&bundled).unwrap().to_hex(),
            media.content_sha256
        );
    }
    manifest
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn finite_effects_reach_soundcraft_and_verify_against_the_ir() {
    use otohane_io::audio::{open_audio, Pcm24File};
    use otohane_plan::measurement::MeasurementState;
    use otohane_render::{
        dialogue_qc::DialogueEvidence,
        program::{archive_se_levels, check_archived_se_levels, RatioBasis},
    };

    let binary = binary();
    let root = tempfile::tempdir().unwrap();
    let work = root.path();
    configure(work, "W", "edit: edit.wav", &["tap", "edge"]);
    let pause = 38_400..48_000;
    wave_samples(&work.join("edit.wav"), 48_000, 2, 96_000, |frame, _| {
        if pause.contains(&frame) {
            0
        } else if frame % 48 < 24 {
            2048
        } else {
            -2048
        }
    });
    let (tap, asset) = catalog_wave(
        work,
        "tap",
        Some("movement_object.furniture_or_tool"),
        3,
        24_000,
        1,
        4_000,
        |frame, _| {
            if (1400..2500).contains(&frame) {
                0
            } else {
                8192
            }
        },
    );
    let (edge, clipped) = catalog_wave(
        work,
        "edge",
        Some("movement_object.clothes_rustle_or_dress"),
        4,
        24_000,
        2,
        4_000,
        |frame, ch| {
            if ch == 1 {
                8192
            } else if frame % 64 < 32 {
                i16::MAX
            } else {
                -i16::MAX
            }
        },
    );
    let track = prepare(work, &[tap, edge]);
    let bundle = track.snapshot.bundle();
    let source_clock = bundle.clock();
    let program_clock = Clock::new(2, source_clock.rate()).unwrap();
    let make_voice = |gain| full_voice_ir(bundle, gain);
    let voice = make_voice(0.0);
    let asset_clock = asset.clock();
    let crop = AssetRange::from_values(asset_clock, 601, 1001).unwrap();
    let repeat = repeated(
        "loop",
        &asset,
        crop,
        ProgramRange::from_values(program_clock, 6001, 7736).unwrap(),
        -6.0,
    )
    .with_linear_fades(0, 96)
    .unwrap();
    let once = |pan| {
        place_once(
            "layer",
            &asset,
            crop,
            program_clock.at(6301).unwrap(),
            -12.0,
            pan,
        )
    };
    let panned = voice
        .with_added_se(vec![once(Pan::new(0.5).unwrap())])
        .unwrap();
    let panned_path = work.join("derived-pan");
    let baked = render(&track, &panned, work, &binary, &panned_path).unwrap();
    assert_manifest_records(&baked, &panned_path);
    let region = baked
        .soundcraft
        .placements
        .iter()
        .find(|placement| placement.component == "se")
        .unwrap();
    assert_eq!(region.pan, 0.0);
    let baked = baked
        .soundcraft
        .media
        .iter()
        .find(|medium| medium.media_id == region.media_id)
        .unwrap();
    let mut media = open_audio(&panned_path.join("soundcraft/session").join(&baked.path)).unwrap();
    let mut stem = open_audio(&panned_path.join("soundcraft/se.wav")).unwrap();
    media.seek_frame(region.offset as u64).unwrap();
    stem.seek_frame(region.start as u64).unwrap();
    let mut source = vec![0.0; 2 * region.length as usize];
    let mut result = vec![0.0; source.len()];
    assert_eq!(
        media.read_frames(&mut source).unwrap(),
        region.length as usize
    );
    assert_eq!(
        stem.read_frames(&mut result).unwrap(),
        region.length as usize
    );
    assert!(source[1] > source[0] && source[0] > 0.0);
    for (source, actual) in source.into_iter().zip(result) {
        assert!((source * 10_f64.powf(-12.0 / 20.0) - actual).abs() <= 1.0 / 8388608.0);
    }

    let short = |index: usize, start, gain| {
        place_once(
            format!("tap-{index}"),
            &asset,
            AssetRange::from_values(asset_clock, 600, 650).unwrap(),
            program_clock.at(start).unwrap(),
            gain,
            Pan::center(),
        )
    };
    let crowded = voice
        .with_added_se((0..32).map(|index| short(index, 1000, -20.0)).collect())
        .unwrap();
    let crowded_path = work.join("unsupported-lanes");
    assert!(render(&track, &crowded, work, &binary, &crowded_path)
        .unwrap_err()
        .to_string()
        .contains("exceeds 32 session audio tracks"));
    assert!(fs::read_dir(&crowded_path).unwrap().next().is_none());

    let clipped_clock = clipped.clock();
    let clipped_effect = place_once(
        "edges",
        &clipped,
        AssetRange::from_values(clipped_clock, 600, 1000).unwrap(),
        program_clock.at(8000).unwrap(),
        -24.0,
        Pan::center(),
    );
    let mut placements = vec![repeat, once(Pan::center()), clipped_effect];
    placements.extend((0..100).map(|index| short(index, 10000 + index as i64 * 120, -20.0)));
    let ir = voice.with_added_se(placements).unwrap();
    let output = work.join("published");
    let rendered = render(&track, &ir, work, &binary, &output).unwrap();
    let manifest = assert_manifest_records(&rendered, &output);
    let media = rendered
        .soundcraft
        .media
        .iter()
        .find(|medium| medium.media_id == "se:tap")
        .unwrap();
    assert!(Path::new(&media.path).is_relative());
    let bundled = output.join("soundcraft/session").join(&media.path);
    assert_eq!(
        manifest["se_rate_conversions"]["tap"]["output"]["content_sha256"],
        media.content_sha256
    );
    assert_eq!(
        manifest["se_rate_conversions"]["tap"]["key_fields"]["runtime"]["implementation"],
        "otohane-rust-polyphase"
    );
    assert!(manifest["se_rate_conversions"]["tap"]["key_fields"]
        .get("scipy")
        .is_none());
    assert_eq!(
        manifest["placement_sources"]["loop"]["source"],
        serde_json::json!([601, 1001])
    );
    assert_eq!(manifest["placement_sources"]["loop"]["asset_rate"], 24_000);
    for (id, db) in [
        ("loop", -6.0),
        ("layer", -12.0),
        ("edges", -24.0),
        ("tap-0", -20.0),
    ] {
        assert_eq!(manifest["placement_sources"][id]["net_gain_db"], db);
    }

    assert_eq!(manifest["pan_mapping"]["mono_center"]["law"], "minus_3_db");
    let clipped_samples = rendered
        .se_report
        .as_ref()
        .unwrap()
        .findings
        .iter()
        .find(|finding| finding.asset_id == "edge")
        .unwrap()
        .clipped_samples;
    assert!(clipped_samples > 0);
    let mut segments: Vec<_> = rendered
        .soundcraft
        .placements
        .iter()
        .filter(|placement| placement.component == "se")
        .map(|placement| {
            (
                placement.start,
                placement.offset,
                placement.length,
                placement.fade_out,
            )
        })
        .collect();
    let se_lanes: std::collections::BTreeSet<_> = rendered
        .soundcraft
        .placements
        .iter()
        .filter(|placement| placement.component == "se")
        .map(|placement| placement.soundcraft_track_id)
        .collect();
    assert_eq!(se_lanes.len(), 3);
    segments.sort_unstable();
    assert_eq!(segments.len(), 105);
    assert_eq!(
        &segments[..4],
        [
            (6001, 1202, 800, 0),
            (6301, 1202, 800, 0),
            (6801, 1202, 800, 0),
            (7601, 1202, 135, 96)
        ]
    );
    let se = &rendered.soundcraft.wavs["se"];
    let mix = &rendered.soundcraft.wavs["mix"];
    assert_ne!(mix.pcm_sha256, rendered.soundcraft.wavs["voice"].pcm_sha256);
    assert_eq!(se.frame_count, 96_000);
    let pcm = Pcm24File::open(
        &output.join("soundcraft").join(&se.filename),
        ContentHash::parse_hex(&se.wav_sha256).unwrap(),
    )
    .unwrap();
    let pcm = pcm.read(0..pcm.info.frames as usize).unwrap();
    let left = |frame: usize| pcm[frame * 2];
    assert_eq!(left(5900), 0.0);
    let read_sample = |path: &Path, offset, pcm: &mut [f64]| {
        let mut reader = open_audio(path).unwrap();
        reader.seek_frame(offset).unwrap();
        assert_eq!(reader.read_frames(pcm).unwrap(), 1);
    };
    let mut mono_source = [0.0];
    read_sample(&bundled, 1202 + (6150 - 6001), &mut mono_source);
    let mono_target = mono_source[0] * 10_f64.powf((-6.0 - 3.0) / 20.0);
    assert!(
        (left(6150) - mono_target).abs() < 0.000_01,
        "mono center: actual {}, expected {mono_target}",
        left(6150)
    );
    assert_eq!(left(6150), pcm[6150 * 2 + 1]);
    let stereo_media = rendered
        .soundcraft
        .media
        .iter()
        .find(|medium| medium.media_id == "se:edge")
        .unwrap();
    let mut stereo_source = [0.0; 2];
    read_sample(
        &output.join("soundcraft/session").join(&stereo_media.path),
        1200 + 100,
        &mut stereo_source,
    );
    for (actual, original) in pcm[8100 * 2..8100 * 2 + 2].iter().zip(stereo_source) {
        assert!((*actual - original * 10_f64.powf(-24.0 / 20.0)).abs() < 0.000_01);
    }
    assert!(left(6500) > left(6150));
    assert!(left(7650) > 0.05);
    assert!(left(7735).abs() < left(7650) / 40.0);
    assert_eq!(left(7736), 0.0);
    let program = ProgramRange::from_values(program_clock, 1000, 36_000).unwrap();
    let repeat_for_qc =
        |id: &str, source: SeAsset, crop, db| repeated(id, &source, crop, program, db);
    let loud_crop = AssetRange::from_values(clipped_clock, 600, 1000).unwrap();
    let quiet_crop = AssetRange::from_values(asset_clock, 1600, 2200).unwrap();
    let make_qc_ir = |delta| {
        let short_with_window = repeated(
            "short-window",
            &clipped,
            loud_crop,
            ProgramRange::from_values(program_clock, 53_000, 67_000).unwrap(),
            -8.0 + delta,
        );
        make_voice(delta)
            .with_added_se(vec![
                repeat_for_qc("isolated-loud", clipped.clone(), loud_crop, -6.0 + delta),
                repeat_for_qc("isolated-silent", asset.clone(), quiet_crop, -6.0 + delta),
                repeat_for_qc("near-old-gate", clipped.clone(), loud_crop, -69.0 + delta),
                short_with_window,
                short(101, 80_000, -20.0 + delta),
            ])
            .unwrap()
    };
    let qc_ir = make_qc_ir(0.0);
    let qc_output = work.join("placement-qc");
    let qc_render = render(&track, &qc_ir, work, &binary, &qc_output).unwrap();
    let soundcraft = qc_output.join("soundcraft");
    let vocal = DisjointSpans::new(
        source_clock,
        vec![
            SourceRange::from_values(source_clock, 0, i64::from(pause.start)).unwrap(),
            SourceRange::from_values(source_clock, i64::from(pause.end), bundle.frames()).unwrap(),
        ],
    )
    .unwrap();
    let dialogue = DialogueEvidence {
        snapshot_sha256: track.snapshot.identity(),
        pairs: vec![],
        readings: &DisjointSpans::empty(source_clock),
        coverage: &DisjointSpans::new(source_clock, vec![bundle.extent()]).unwrap(),
        vocal: &vocal,
        nonlexical: &DisjointSpans::empty(source_clock),
    };
    let results = archive_se_levels(
        super::fixtures::se_levels(
            &super::fixtures::se_binding(&track, &qc_ir),
            &soundcraft,
            Some(&dialogue),
        ),
        &qc_render.soundcraft,
        &binary,
        None,
    )
    .unwrap();
    let archived = check_archived_se_levels(super::fixtures::se_levels(
        &super::fixtures::se_binding(&track, &qc_ir),
        &soundcraft,
        Some(&dialogue),
    ))
    .unwrap();
    assert_eq!(results, archived);
    let delta = -3.5;
    let quieter_ir = make_qc_ir(delta);
    let quieter_output = work.join("placement-qc-quieter");
    let quieter = render(&track, &quieter_ir, work, &binary, &quieter_output).unwrap();
    let quieter_results = archive_se_levels(
        super::fixtures::se_levels(
            &super::fixtures::se_binding(&track, &quieter_ir),
            &quieter_output.join("soundcraft"),
            Some(&dialogue),
        ),
        &quieter.soundcraft,
        &binary,
        None,
    )
    .unwrap();
    for (base, quieter) in results.iter().zip(&quieter_results) {
        assert_eq!(base.context().id(), quieter.context().id());
        let (MeasurementState::Measured(base_value), MeasurementState::Measured(quieter_value)) =
            (base.state(), quieter.state())
        else {
            panic!("expected measured PCM at both gains: {base:?}, {quieter:?}");
        };
        let (base_value, quieter_value) = (&base_value.levels, &quieter_value.levels);
        let gate_change =
            quieter_value.activity_gate_lufs.unwrap() - base_value.activity_gate_lufs.unwrap();
        assert!((gate_change - delta).abs() < 0.001, "{gate_change}");
        assert_eq!(base_value.active_windows, quieter_value.active_windows);
        assert_eq!(
            base_value.expected_activity_ratio,
            quieter_value.expected_activity_ratio
        );
        assert_eq!(base_value.buried_windows, quieter_value.buried_windows);
        assert_eq!(
            base_value.longest_buried_ms,
            quieter_value.longest_buried_ms
        );
        assert_eq!(
            base_value.with_voice_windows,
            quieter_value.with_voice_windows
        );
        assert_eq!(
            base_value.without_voice_windows,
            quieter_value.without_voice_windows
        );
        let findings = |result: &otohane_plan::measurement::MeasurementResult<_>| {
            result
                .findings()
                .iter()
                .map(|finding| finding.id().clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(findings(base), findings(quieter));
    }
    let result = |id: &str| {
        results
            .iter()
            .find(|result| result.context().id().as_str() == format!("se.placement.level.{id}"))
            .unwrap()
    };
    let loud = result("isolated-loud");
    let MeasurementState::Measured(loud_value) = loud.state() else {
        panic!("{loud:?}")
    };
    let ratio = loud_value
        .levels
        .with_voice
        .as_ref()
        .expect("the 200 ms pause must not hide speech from the masking check");
    assert_eq!(ratio.basis, RatioBasis::Median);
    assert!(ratio.lu > 10.0);
    assert_eq!(loud_value.mixed_windows, 0);
    assert!(loud_value.windows_excluded_by_overlap >= 5);
    assert_eq!(loud_value.isolated.as_ref().unwrap().origin_frame, 0);
    assert!(loud.findings()[0]
        .id()
        .as_str()
        .ends_with(".se_masks_voice"));

    let silent = result("isolated-silent");
    let MeasurementState::Measured(silent_value) = silent.state() else {
        panic!("{silent:?}")
    };
    assert_eq!(silent_value.levels.digital_zero, Some(true));
    assert_eq!(silent_value.levels.active_windows, 0);
    assert!(silent.findings()[0].id().as_str().ends_with(".se_silent"));
    assert_ne!(
        loud.context().target().pcm_hash(),
        silent.context().target().pcm_hash()
    );

    let short = result("short-window");
    let MeasurementState::Measured(short_value) = short.state() else {
        panic!("{short:?}")
    };
    assert!(short_value.isolated.is_none());
    assert_eq!(
        short_value.levels.with_voice.as_ref().unwrap().basis,
        RatioBasis::ShortEnergy
    );
    let short_event = result("tap-101");
    let MeasurementState::Measured(event_value) = short_event.state() else {
        panic!("{short_event:?}")
    };
    assert_eq!(event_value.levels.eligible_windows, 1);
    assert_eq!(event_value.levels.expected_active_windows, 1);
    assert_eq!(
        event_value.levels.with_voice.as_ref().unwrap().basis,
        RatioBasis::ShortEnergy
    );
    assert!(!short_event.blocks_completion());
    let assess = |binary: &Path| {
        archive_se_levels(
            super::fixtures::se_levels(
                &super::fixtures::se_binding(&track, &qc_ir),
                &soundcraft,
                None,
            ),
            &qc_render.soundcraft,
            binary,
            None,
        )
        .unwrap()
    };
    let without_renderer = assess(&work.join("missing-renderer"));
    assert!(without_renderer
        .iter()
        .find(|result| result.context().id() == loud.context().id())
        .unwrap()
        .blocks_completion());
    let independent_event = without_renderer
        .iter()
        .find(|result| result.context().id() == short_event.context().id())
        .unwrap();
    assert!(matches!(
        independent_event.state(),
        MeasurementState::Measured(_)
    ));
    let se_wav = soundcraft.join("se.wav");
    let hidden = soundcraft.join("offline.wav");
    fs::rename(&se_wav, &hidden).unwrap();
    let missing_se = assess(&binary);
    assert_eq!(missing_se.len(), qc_ir.se().len());
    assert!(missing_se.iter().all(|result| result.blocks_completion()
        && matches!(result.state(), MeasurementState::Unmeasured { reason }
            if reason.contains("se PCM could not be verified"))));
    fs::rename(hidden, se_wav).unwrap();
    let voice_wav = soundcraft.join("voice.wav");
    let voice_pcm = fs::read(&voice_wav).unwrap();
    let mut bad_voice = voice_pcm.clone();
    *bad_voice.last_mut().unwrap() ^= 1;
    fs::write(&voice_wav, bad_voice).unwrap();
    let changed_voice = assess(&binary);
    assert_eq!(changed_voice.len(), qc_ir.se().len());
    assert!(changed_voice.iter().all(|result| result.blocks_completion()
        && matches!(result.state(), MeasurementState::Unmeasured { reason }
            if reason.contains("voice PCM could not be verified"))));
    fs::write(voice_wav, voice_pcm).unwrap();
    let media = qc_render
        .soundcraft
        .media
        .iter()
        .find(|medium| medium.media_id == "se:edge")
        .unwrap();
    let bundled_edge = soundcraft.join("session").join(&media.path);
    let mut changed = fs::read(&bundled_edge).unwrap();
    *changed.last_mut().unwrap() ^= 1;
    fs::write(&bundled_edge, changed).unwrap();
    let with_changed_media = assess(&binary);
    let broken = with_changed_media
        .iter()
        .find(|result| result.context().id() == loud.context().id())
        .unwrap();
    assert!(
        matches!(broken.state(), MeasurementState::Unmeasured { reason }
        if reason.contains("media changed after program playback"))
    );
    assert!(broken.blocks_completion());
    println!(
        "CAL-22–26: isolated median {} LU over {} windows, digital zero and exact short-event energy; altered session media rejected",
        ratio.lu, ratio.windows
    );

    for directory in [work, &panned_path, &output, &qc_output] {
        assert!(!fs::read_dir(directory).unwrap().any(|entry| entry
            .unwrap()
            .file_name()
            .to_string_lossy()
            .starts_with(".otohane-")));
    }
    println!(
        "103 placements -> 3 SE lanes; first four regions {:?}; mono center gain {:.6}, stereo center 0 dB; {clipped_samples} SRC clips reported",
        &segments[..4],
        left(6150) / (mono_source[0] * 10_f64.powf(-6.0 / 20.0))
    );
}

#[test]
fn offline_effect_projection_expands_panned_loops_and_bounds_the_region_count() {
    use otohane_plan::se::{GainDb, SePlacement, SePlacementId};
    use otohane_render::{
        program::project_speaker_effects, projection::session::SessionProjection,
    };
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    configure(work, "W", "edit: edit.wav", &["tap"]);
    wave_samples(&work.join("edit.wav"), 48000, 2, 96000, |_, _| 1024);
    let (tap, asset) = catalog_wave(work, "tap", None, 3, 48000, 1, 4000, |_, _| 4096);
    let track = prepare(work, &[tap]);
    let voice = full_voice_ir(track.snapshot.bundle(), 0.0);
    let project = |crop_end, stop| {
        let effect = SePlacement::repeat(
            SePlacementId::new("loop").unwrap(),
            asset.clone(),
            AssetRange::from_values(asset.clock(), 100, crop_end).unwrap(),
            ProgramRange::from_values(voice.clock(), 6000, stop).unwrap(),
            GainDb::new(-6.).unwrap(),
            Pan::new(0.5).unwrap(),
        )
        .unwrap()
        .with_linear_fades(96, 48)
        .unwrap();
        let ir = voice.clone().with_added_se(vec![effect]).unwrap();
        let mut p = SessionProjection {
            sample_rate: 48000,
            program_frame_count: ir.length(),
            media: vec![],
            regions: vec![],
            tracks: vec![],
            se_media: vec![],
            se_regions: vec![],
            se_tracks: vec![],
            global_output_gain_db: 0.0,
        };
        let scratch = tempfile::tempdir().unwrap();
        project_speaker_effects(
            &track,
            &ir,
            &mut p,
            scratch.path(),
            otohane_render::soundcraft::render::ProjectionBinding {
                snapshot_sha256: track.snapshot.identity(),
                ir_sha256: ContentHash::from([0; 32]),
            },
        )?;
        Ok::<_, std::io::Error>(p)
    };
    let p = project(500, 6950).unwrap();
    assert_eq!(p.se_media.len(), 1);
    assert_eq!(p.se_media[0].channels, 2);
    assert!(p.se_media[0].media_id.starts_with("se:tap:pan:"));
    let spans: Vec<_> = p
        .se_regions
        .iter()
        .map(|r| {
            (
                r.region_id.as_str(),
                r.program_start_frame,
                r.source_start_frame,
                r.frame_count,
                r.fade_in_frames,
                r.fade_out_frames,
            )
        })
        .collect();
    assert_eq!(
        spans,
        [
            ("se-region:loop:0", 6000, 100, 400, 96, 0),
            ("se-region:loop:1", 6400, 100, 400, 0, 0),
            ("se-region:loop:2", 6800, 100, 150, 0, 48)
        ]
    );
    assert_eq!(
        project(101, 30000).unwrap_err().to_string(),
        "SE expansion exceeds the session region limit"
    );
}
