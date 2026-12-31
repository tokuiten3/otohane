use super::*;
use crate::test_wav::write_constant;
use crate::work::test_support::{prepare_options, write_track_decisions};

fn write_test_wav(path: &std::path::Path, frames: usize, amplitude: i32) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let samples: Vec<i32> = (0..frames)
        .map(|i| if i % 48 < 24 { amplitude } else { -amplitude })
        .collect();
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
}

#[test]
fn work_v1_loads_preset_extends_cast_se_libraries_and_resolved_settings() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work_dir = root.join("work");
    std::fs::create_dir_all(work_dir.join("script")).unwrap();
    std::fs::create_dir_all(work_dir.join("recording")).unwrap();
    std::fs::create_dir_all(work_dir.join("se")).unwrap();

    std::fs::write(
        root.join("studio.profile.toml"),
        r#"
schema = "otohane.profile.v1"

[analysis]
asr_prompt = "studio prompt"

[editing.voice]
overlay_gain_db = -8.0

[qc]
local_voice_diff_lu = 5.0
"#,
    )
    .unwrap();

    let lib_dir = root.join("se_lib");
    std::fs::create_dir_all(lib_dir.join("wav")).unwrap();
    let lib_wav = lib_dir.join("wav/rain.wav");
    write_test_wav(&lib_wav, 4_800, 10_000);
    let lib_sha = crate::snapshot::hash_path(&lib_wav).unwrap().to_hex();
    std::fs::write(
        lib_dir.join("assets.yaml"),
        format!(
            "- id: rain_loop\n  path: wav/rain.wav\n  sha256: {lib_sha}\n  category: ambient\n"
        ),
    )
    .unwrap();
    std::fs::write(
        lib_dir.join("library.yaml"),
        "schema: otohane.se-library.v1\nid: studio\nloudness_reference_lufs: -34.46\ncategories:\n  ambient: 環境音\nassets: assets.yaml\n",
    )
    .unwrap();

    write_test_wav(&work_dir.join("se/door.wav"), 4_800, 10_000);
    write_test_wav(&work_dir.join("recording/Tr1.wav"), 48_000, 50_000);
    std::fs::write(
        work_dir.join("script/Tr1.txt"),
        "こんにちは。\n[SE: ドア]{id=door-1}\n[SE: 雨]\n",
    )
    .unwrap();
    std::fs::write(
        work_dir.join("se_labels.yaml"),
        concat!(
            "schema: otohane.se-labels.v1\n",
            "labels:\n",
            "  ドア:\n",
            "    path: se/door.wav\n",
            "    gain_db: -4.0\n",
            "  雨:\n",
            "    asset: rain_loop\n",
            "    gain_db: -6.0\n",
        ),
    )
    .unwrap();
    std::fs::write(
        work_dir.join("otohane.yaml"),
        concat!(
            "schema: otohane.work.v1\n",
            "work_id: demo\n",
            "preset: narration\n",
            "extends: ../studio.profile.toml\n",
            "cast:\n",
            "  a: { name: \"葵\", acting: \"落ち着き\" }\n",
            "script: script/{track}.txt\n",
            "audio:\n",
            "  edit: recording/{track}.wav\n",
            "se:\n",
            "  libraries: [../se_lib/library.yaml]\n",
            "  labels: se_labels.yaml\n",
            "qc:\n",
            "  cross_track_diff_lu: 4.5\n",
            "tracks:\n",
            "  - id: Tr1\n",
        ),
    )
    .unwrap();

    let work = Work::load(&work_dir).unwrap();
    assert_eq!(work.output, work_dir.join("build"));
    assert_eq!(
        work.resolved_settings.preset,
        otohane_foundation::config::Preset::Narration
    );
    assert_eq!(work.resolved_settings.analysis.long_wait_s, 3.0);
    assert_eq!(
        work.resolved_settings.analysis.asr_prompt.as_deref(),
        Some("studio prompt")
    );
    assert_eq!(work.resolved_settings.editing.pause.min_s, Some(0.35));
    assert_eq!(work.resolved_settings.editing.pause.max_s, Some(0.80));
    assert_eq!(work.resolved_settings.editing.fade.quiet_crossfade_ms, 80.0);
    assert_eq!(work.resolved_settings.editing.voice.overlay_gain_db, -8.0);
    assert_eq!(work.resolved_settings.qc.local_voice_diff_lu, 5.0);
    assert_eq!(work.resolved_settings.qc.cross_track_diff_lu, 4.5);
    assert_eq!(work.cast["a"].name, "葵");
    assert_eq!(work.se_libraries.len(), 1);
    assert_eq!(
        work.project
            .se_categories
            .get("ambient")
            .map(String::as_str),
        Some("環境音")
    );
    assert_eq!(
        work.provenance.origin_of("editing.fade.quiet_crossfade_ms"),
        Some(&otohane_foundation::config::ValueOrigin::Preset(
            otohane_foundation::config::Preset::Narration
        ))
    );
    assert!(matches!(
        work.provenance.origin_of("editing.voice.overlay_gain_db"),
        Some(otohane_foundation::config::ValueOrigin::Profile(_))
    ));
    assert!(matches!(
        work.provenance.origin_of("qc.cross_track_diff_lu"),
        Some(otohane_foundation::config::ValueOrigin::Work(_))
    ));

    let prepared = work
        .prepare_lane(
            &work.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap();
    let labels = prepared.labels.as_ref().unwrap();
    assert_eq!(labels.bindings["ドア"].gain_reference_lufs, None);
    assert_eq!(labels.bindings["雨"].gain_reference_lufs, Some(-34.46));
}

#[test]
fn work_v1_four_stage_hashes_do_not_cross_invalidate() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_test_wav(&root.join("Tr1.wav"), 48_000, 50_000);
    write_test_wav(&root.join("ref.wav"), 48_000, 50_000);
    write_test_wav(&root.join("se/door.wav"), 4_800, 10_000);
    std::fs::write(
        root.join("Tr1.txt"),
        "こんにちは。\n[SE: ドア]{id=door-1}\n",
    )
    .unwrap();
    std::fs::write(
        root.join("se_labels.yaml"),
        "schema: otohane.se-labels.v1\nlabels:\n  ドア: { path: se/door.wav, gain_db: -4.0 }\n",
    )
    .unwrap();

    let write_yaml = |extra: &str| {
        std::fs::write(
            root.join("otohane.yaml"),
            format!(
                concat!(
                    "schema: otohane.work.v1\n",
                    "work_id: demo\n",
                    "script: '{{track}}.txt'\n",
                    "audio: {{ edit: '{{track}}.wav' }}\n",
                    "se: {{ labels: se_labels.yaml }}\n",
                    "tracks: [{{ id: Tr1 }}]\n",
                    "{extra}"
                ),
                extra = extra
            ),
        )
        .unwrap();
    };

    write_yaml("");
    let base = Work::load(root).unwrap();
    let base_hashes = base.stage_hashes.clone();

    write_yaml("qc: { local_voice_diff_lu: 9.0, cross_track_diff_lu: 8.0 }\n");
    let qc_changed = Work::load(root).unwrap();
    assert_eq!(qc_changed.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(qc_changed.stage_hashes.edit, base_hashes.edit);
    assert_eq!(qc_changed.stage_hashes.build, base_hashes.build);
    assert_ne!(qc_changed.stage_hashes.qc, base_hashes.qc);

    write_yaml("editing: { fade: { cut_in_ms: 30.0 } }\n");
    let editing_changed = Work::load(root).unwrap();
    assert_eq!(editing_changed.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(editing_changed.stage_hashes.edit, base_hashes.edit);
    assert_ne!(editing_changed.stage_hashes.build, base_hashes.build);
    assert_ne!(editing_changed.stage_hashes.qc, base_hashes.qc);

    write_yaml("references: [{ id: ref01, audio: ref.wav, kind: other_scene }]\n");
    let ref_changed = Work::load(root).unwrap();
    assert_eq!(ref_changed.stage_hashes, base_hashes);

    write_yaml("");
    std::fs::create_dir_all(root.join("decisions")).unwrap();
    let decisions_path = root.join("decisions/Tr1.json");
    let mut decisions = otohane_plan::edit::TrackDecisions::default();
    decisions
        .accepted_findings
        .push(otohane_plan::edit::FindingAcceptance {
            finding_id: "voice.seam.0".into(),
            fingerprint: "aa".repeat(32),
            reason: "verified".into(),
        });
    decisions
        .heard_lines
        .push(otohane_plan::edit::HeardLineAttribution {
            line_id: "pending:1".into(),
            segment_id: "seg-1".into(),
            heard: "こんにちは".into(),
            note: "clear".into(),
        });
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_verdicts = Work::load(root).unwrap();
    assert_eq!(with_verdicts.stage_hashes, base_hashes);

    decisions.se_overrides.insert(
        "door-1".into(),
        otohane_plan::edit::SeOverride {
            label: "ドア".into(),
            anchor_id: Some("door-1".into()),
            context_fingerprint: "fp-1".into(),
            gain_db: Some(-3.0),
            pan: None,
        },
    );
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_se_override = Work::load(root).unwrap();
    assert_eq!(with_se_override.stage_hashes.analysis, base_hashes.analysis);
    assert_eq!(with_se_override.stage_hashes.edit, base_hashes.edit);
    assert_ne!(with_se_override.stage_hashes.build, base_hashes.build);
    assert_ne!(with_se_override.stage_hashes.qc, base_hashes.qc);

    let prepared_with_override = with_se_override
        .prepare_lane(
            &with_se_override.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap();
    let se_line = prepared_with_override
        .script
        .lines
        .iter()
        .find(|line| matches!(line.kind, crate::script::LineKind::Se { .. }))
        .unwrap();
    let placement_id =
        otohane_plan::se::SePlacementId::new(format!("se:{}:0", se_line.id)).unwrap();
    assert_eq!(
        prepared_with_override
            .se_gain_adjustments
            .get(&placement_id),
        Some(&otohane_plan::se::GainDb::new(-3.0).unwrap())
    );
    let build_settings_before = prepared_with_override.build_settings_sha256;
    assert_eq!(
        base_hashes.analysis,
        "a7b834c83343ab69909a6aa1ffc182be8a7c3ce1f1c1754c64f8bd2bbeec5f10"
    );
    assert_eq!(
        base_hashes.edit,
        "3c8f955f0e3172844b977f4d49711646162a8e58d55a37870b56b7e490a6266e"
    );
    assert_eq!(
        base_hashes.build,
        "599e78c46f58d19a0f636e8960bd0879a81438d82a14236b7c57920e38fbd5a1"
    );
    assert_eq!(
        base_hashes.qc,
        "cc77ddf62fb65a2970356a17fdb7db2992cc1f04cbb29c4e490744a1a5e6660c"
    );
    assert_eq!(
        build_settings_before.to_hex(),
        "bb4102e09e1c400b5da12b40bfa06ee675f886d69d289a58df1e594e16481f4f"
    );
    assert_eq!(
        prepared_with_override.snapshot.identity().to_hex(),
        "2e47d7d76f40dc7de3208ef10b57e41cd6c11ae46a7438fbdaa7a8e4631cfc30"
    );

    decisions
        .accepted_findings
        .push(otohane_plan::edit::FindingAcceptance {
            finding_id: "voice.seam.1".into(),
            fingerprint: "bb".repeat(32),
            reason: "verified 2".into(),
        });
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let reloaded = Work::load(root).unwrap();
    assert_eq!(reloaded.stage_hashes, with_se_override.stage_hashes);
    let prepared_after_accept = reloaded
        .prepare_lane(
            &reloaded.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap();
    assert_eq!(
        prepared_after_accept.build_settings_sha256,
        build_settings_before
    );

    decisions.ledger = Some(serde_json::json!({ "segments": [1] }));
    std::fs::write(
        &decisions_path,
        serde_json::to_vec_pretty(&decisions).unwrap(),
    )
    .unwrap();
    let with_ledger = Work::load(root).unwrap();
    assert_eq!(with_ledger.stage_hashes.analysis, base_hashes.analysis);
    assert_ne!(with_ledger.stage_hashes.edit, base_hashes.edit);
    assert_ne!(
        with_ledger.stage_hashes.build,
        with_se_override.stage_hashes.build
    );

    write_yaml("analysis: { long_wait_s: 2.5 }\n");
    let analysis_changed = Work::load(root).unwrap();
    assert_ne!(analysis_changed.stage_hashes.analysis, base_hashes.analysis);
}

fn write_broadband_wav(path: &std::path::Path, frames: usize, seed_offset: u64) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let mut state: u64 = 0x9e37_79b9_7f4a_7c15 ^ seed_offset;
    let samples: Vec<i32> = (0..frames)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            ((state as i64) % 4_000_000) as i32
        })
        .collect();
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
}

#[test]
fn work_v1_allows_per_track_and_per_speaker_audio_processed_and_txt_voices() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_broadband_wav(&root.join("Tr1.wav"), 8_192, 1);
    write_broadband_wav(&root.join("Tr1_rx.wav"), 8_192, 1);
    write_broadband_wav(&root.join("Tr2_a.wav"), 8_192, 2);
    write_broadband_wav(&root.join("Tr2_a_rx.wav"), 8_192, 2);
    write_broadband_wav(&root.join("Tr2_b.wav"), 8_192, 3);
    std::fs::write(root.join("Tr1.txt"), "こんにちは。\n").unwrap();
    std::fs::write(root.join("Tr2.txt"), "葵：おはよう。\n凛：こんにちは。\n").unwrap();
    std::fs::write(
        root.join("otohane.yaml"),
        concat!(
            "schema: otohane.work.v1\n",
            "work_id: demo\n",
            "cast:\n",
            "  a: { name: \"葵\" }\n",
            "  b: { name: \"凛\" }\n",
            "tracks:\n",
            "  - id: Tr1\n",
            "    script: Tr1.txt\n",
            "    audio:\n",
            "      edit: Tr1.wav\n",
            "      processed: Tr1_rx.wav\n",
            "  - id: Tr2\n",
            "    script: Tr2.txt\n",
            "    voices:\n",
            "      a:\n",
            "        edit: Tr2_a.wav\n",
            "        processed: Tr2_a_rx.wav\n",
            "      b:\n",
            "        edit: Tr2_b.wav\n",
        ),
    )
    .unwrap();

    let work = Work::load(root).unwrap();
    assert!(work.tracks[0].audio.processed.is_some());
    assert!(work.tracks[1].voices["a"].processed.is_some());
    assert!(work.tracks[1].voices["b"].processed.is_none());

    let sync_profile = otohane_dsp::synchronization::SyncProfile {
        window_frames: 2_048,
        search_lag_frames: 256,
        min_ac_rms: 1e-4,
        min_correlation: 0.8,
        min_phat_peak_margin: 0.5,
        min_correlation_margin: 1e-4,
    };
    let lanes = work.tracks[1].lanes();
    assert_eq!(lanes.len(), 2);
    let context = crate::work::PreparationContext::discover();
    let lane_a = work
        .prepare_lane(
            &lanes[0],
            crate::work::PrepareOptions {
                sync_profile: Some(sync_profile),
                ..prepare_options()
            },
            &context,
        )
        .unwrap();
    assert!(lane_a.snapshot.bundle().processed().is_some());
    let lane_b = work
        .prepare_lane(
            &lanes[1],
            crate::work::PrepareOptions {
                clock_id: 2,
                ..prepare_options()
            },
            &context,
        )
        .unwrap();
    assert!(lane_b.snapshot.bundle().processed().is_none());
}

#[test]
fn per_track_build_settings_bind_local_voice_diff_lu_but_not_cross_track_diff_lu() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_test_wav(&root.join("Tr1_a.wav"), 4_800, 10_000);
    write_test_wav(&root.join("Tr1_b.wav"), 4_800, 10_000);
    std::fs::write(root.join("Tr1.txt"), "葵：おはよう。\n凛：こんにちは。\n").unwrap();

    let load_with_qc = |local: f64, cross: f64| {
        std::fs::write(
            root.join("otohane.yaml"),
            format!(
                concat!(
                    "schema: otohane.work.v1\n",
                    "work_id: demo\n",
                    "cast:\n",
                    "  a: {{ name: \"葵\" }}\n",
                    "  b: {{ name: \"凛\" }}\n",
                    "qc:\n",
                    "  local_voice_diff_lu: {local}\n",
                    "  cross_track_diff_lu: {cross}\n",
                    "tracks:\n",
                    "  - id: Tr1\n",
                    "    script: Tr1.txt\n",
                    "    voices:\n",
                    "      a: {{ edit: Tr1_a.wav }}\n",
                    "      b: {{ edit: Tr1_b.wav }}\n",
                ),
                local = local,
                cross = cross,
            ),
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let context = crate::work::PreparationContext::discover();
        let lane_a = work
            .prepare_lane(&work.tracks[0].lanes()[0], prepare_options(), &context)
            .unwrap();
        (work.stage_hashes.build, lane_a.build_settings_sha256)
    };

    let (base_stage_build, base_track_settings) = load_with_qc(6.0, 6.0);
    let (cross_stage_build, cross_track_settings) = load_with_qc(6.0, 2.5);
    let (local_stage_build, local_track_settings) = load_with_qc(3.0, 6.0);

    assert_eq!(cross_stage_build, base_stage_build);
    assert_eq!(cross_track_settings, base_track_settings);
    assert_eq!(local_stage_build, base_stage_build);
    assert_ne!(local_track_settings, base_track_settings);
}

#[test]
fn the_sign_of_zero_does_not_change_configuration_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    write_test_wav(&root.join("Tr1.wav"), 4_800, 10_000);
    write_test_wav(&root.join("rain.wav"), 4_800, 10_000);
    let sha = crate::snapshot::hash_path(&root.join("rain.wav"))
        .unwrap()
        .to_hex();
    std::fs::write(root.join("Tr1.txt"), "こんにちは。\n[SE: 雨]\n").unwrap();
    std::fs::write(
        root.join("se_labels.yaml"),
        "雨: {asset: rain, gain_db: -1}\n",
    )
    .unwrap();
    let hashes = |zero: &str| {
        std::fs::write(
            root.join("library.yaml"),
            format!(
                "schema: otohane.se-library.v1\nid: lib\nloudness_reference_lufs: {zero}\nassets:\n  - {{id: rain, path: rain.wav, sha256: {sha}}}\nsounds:\n  - {{id: s, names: [雨], mode: one_shot, asset: rain, gain_db: 0, gain_reference_lufs: {zero}}}\n"
            ),
        )
        .unwrap();
        std::fs::write(
            root.join("otohane.yaml"),
            format!(
                "schema: otohane.work.v1\nwork_id: W\nscript: '{{track}}.txt'\naudio: {{edit: '{{track}}.wav', reference_lufs: {zero}}}\nse: {{libraries: [library.yaml], labels: se_labels.yaml}}\ntracks: [{{id: Tr1, overlay_gain_db: {zero}}}]\n"
            ),
        )
        .unwrap();
        let work = Work::load(root).unwrap();
        let libraries = crate::se::library::LoadedSeLibrary::load_all(&work.se_libraries).unwrap();
        let labels = crate::se::Labels::load_with_libraries(
            work.se_labels.as_ref().unwrap(),
            root,
            &libraries,
        )
        .unwrap();
        let used = BTreeSet::from(["雨".to_owned()]);
        (
            work.build_settings_for_track("Tr1", Some(&labels), &used)
                .unwrap(),
            work.project.hash.clone(),
            work.stage_hashes,
        )
    };
    let (build, project, stages) = hashes("0.0");
    let (negative_build, negative_project, negative_stages) = hashes("-0.0");
    assert_eq!(negative_build, build);
    assert_eq!(negative_project, project);
    assert_eq!(negative_stages, stages);
}

#[test]
fn adding_tr3_or_tr2_decisions_does_not_invalidate_tr1_analysis_config_or_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for track in ["Tr1", "Tr2", "Tr3"] {
        write_constant(&root.join(format!("{track}.wav")), 4_800, 10_000);
        std::fs::write(root.join(format!("{track}.txt")), "こんにちは。\n").unwrap();
    }
    let write_work = |tracks: &str| {
        std::fs::write(
            root.join("otohane.yaml"),
            format!(
                "schema: otohane.work.v1\nwork_id: demo\nscript: '{{track}}.txt'\naudio: {{ edit: '{{track}}.wav' }}\ntracks: [{tracks}]\n"
            ),
        )
        .unwrap();
        Work::load(root).unwrap()
    };

    let base = write_work("Tr1, Tr2");
    let base_tr1_cfg = base.analysis_config_for_track("Tr1").unwrap();
    let base_tr1_snap = base
        .prepare_lane(
            &base.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap()
        .snapshot
        .identity();

    let mut tr2_decisions = TrackDecisions::default();
    tr2_decisions.script_bindings.recording_dialogue_sha256 = Some("a".repeat(64));
    write_track_decisions(root, "Tr2", &tr2_decisions);

    let with_tr3 = write_work("Tr1, Tr2, Tr3");
    assert_eq!(with_tr3.stage_hashes.analysis, base.stage_hashes.analysis);
    assert_eq!(
        with_tr3.analysis_config_for_track("Tr1").unwrap(),
        base_tr1_cfg
    );
    let new_tr1_snap = with_tr3
        .prepare_lane(
            &with_tr3.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap()
        .snapshot
        .identity();
    assert_eq!(new_tr1_snap, base_tr1_snap);

    let mut tr1_decisions = TrackDecisions::default();
    tr1_decisions.script_bindings.recording_dialogue_sha256 = Some("b".repeat(64));
    write_track_decisions(root, "Tr1", &tr1_decisions);
    assert_ne!(
        with_tr3.analysis_config_for_track("Tr1").unwrap(),
        base_tr1_cfg
    );
}

#[test]
fn load_build_work_detects_extends_profile_changes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work_dir = root.join("work");
    std::fs::create_dir_all(&work_dir).unwrap();
    write_constant(&work_dir.join("Tr1.wav"), 4_800, 10_000);
    std::fs::write(work_dir.join("Tr1.txt"), "こんにちは。\n").unwrap();
    let profile_path = root.join("studio.profile.toml");
    std::fs::write(
        &profile_path,
        "schema = \"otohane.profile.v1\"\n[editing.voice]\noverlay_gain_db = -6.0\n",
    )
    .unwrap();
    std::fs::write(
        work_dir.join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: demo\nextends: ../studio.profile.toml\nscript: '{track}.txt'\naudio: { edit: '{track}.wav' }\ntracks: [Tr1]\n",
    )
    .unwrap();

    let work = Work::load(&work_dir).unwrap();
    let prepared = work
        .prepare_lane(
            &work.tracks[0],
            prepare_options(),
            &crate::work::PreparationContext::discover(),
        )
        .unwrap();
    assert!(prepared.load_build_work(&work_dir).is_ok());

    std::fs::write(
        &profile_path,
        "schema = \"otohane.profile.v1\"\n[editing.voice]\noverlay_gain_db = -9.0\n",
    )
    .unwrap();
    assert!(prepared.load_build_work(&work_dir).is_err());
}

#[test]
fn track_settings_keep_audio_shape_and_decisions_in_their_hashes() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let raw = parse_work_document(
        r#"schema: otohane.work.v1
work_id: voices
cast: {a: {name: 葵}, b: {name: 凛}}
script: '{track}.txt'
audio: {edit: '{track}.wav', processed: processed.wav, reference_lufs: -0.0}
recording: {mute: [edit], marker_detection: {threshold: 0.25, min_gap_frames: 1}}
tracks:
  - Plain
  - {id: Override, audio: {processed: null, marker: marker.wav}, overlay_gain_db: -0.0}
  - {id: Explicit, voices: {a: {edit: a.wav}, b: {edit: b.wav, delivery: b-delivery.wav}}}
  - {id: Template, voices_template: {edit: '{speaker}.wav', processed: null}}
  - {id: Cast, audio: {edit: '{track}-{speaker}.wav'}}
"#,
    )
    .unwrap();
    let (settings, _, _) = resolve_v1_settings(root, &raw).unwrap();
    let mut decisions = TrackDecisions::default();
    decisions.script_bindings.recording_dialogue_sha256 = Some("ab".repeat(32));
    decisions.se_overrides.insert(
        "door".into(),
        otohane_plan::edit::SeOverride {
            label: "tap".into(),
            anchor_id: Some("door".into()),
            context_fingerprint: "fp".into(),
            gain_db: Some(-3.0),
            pan: None,
        },
    );
    write_track_decisions(root, "Override", &decisions);
    let all = BTreeMap::from([("Override".to_owned(), decisions)]);
    let stages = v1_stage_hashes(&raw, &settings, None, &[], &all, None).unwrap();
    let mut hashes = vec![stages.analysis, stages.edit, stages.build, stages.qc];
    for track in &raw.tracks {
        hashes.push(
            v1_analysis_config_for_track(&raw, &settings, &track.id, all.get(&track.id))
                .unwrap()
                .to_hex(),
        );
        hashes.push(
            v1_build_settings_for_track(
                root,
                &raw,
                &settings,
                &track.id,
                ContentHash::of(b"se"),
                None,
                &BTreeSet::new(),
            )
            .unwrap()
            .to_hex(),
        );
    }
    assert_eq!(
        hashes,
        [
            "5ac335603fa4764fa415094f1024ef9825c459854fdc13252fbe70eb6e6af351",
            "4ea7afa1c6d85378fd2ace44ca6621c83b4bb02b360fe6f6008a536f5672cdd2",
            "bdd2e4b94179e765cbec59152b6b907e7a14fbec71053e3b184febb87faf187d",
            "a0906ec61c8cb013e840cb7fff13a6344568b9d05fe2f2fff657f70364dce5e1",
            "2d3e3d646ea4b9c757fd67a180cd26ba90c4848ac7b8b3f1c80b18b404b0aa17",
            "82f22f0742cf058bf9e37f22b116bf40d42d963eb25f72dc73012b80424af51b",
            "b2386d7a6066eabd29f91b0023b887c13814e242aca0d831aaacceab9eaf9ebb",
            "693bcd4406147e639dd34defea65db94beefa90376f8e8c3b050fd20ad912e11",
            "d56bab00c4dac65d5088294e20387ccff224031dcfe0296480dc2dd5a55b98d8",
            "77f7c79f9a0550f2eb0da62d13a856ab325be3d3d7a76f3cfdbf03bc49bdff5d",
            "3c535137e5d0dc9a47137994393aface845b7838543db77bf3cefb9bd30bcaa5",
            "82b8af45ab15b6fad564d3256d514286b66d0bb37fd4f0c0d6e97124c079f809",
            "15acd1056fccb0968c9af2e9ec78714ef7abc523ecbfc06be407926615efb402",
            "de4e345b8bf4af8eea84ca025b5f8f8169351beb503f4f59cbe2ca3c4e82780a"
        ]
    );
}
