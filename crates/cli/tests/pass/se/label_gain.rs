use super::fixtures::{
    analyze_selected_se, archive_selected_se, placement_cue, se_catalog, se_fixture,
    se_fixture_with_labels, se_prepared, selected_edit, set_placement_gain, track_settings,
    SE_ANCHORS,
};
use crate::support::{
    binary, load_edit, public_cli, public_report, read_json, verified_pcm, write_wav, Fixture,
    JsonFields,
};
use otohane_io::work::PreparedTrack;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::process::Command;

pub(super) fn label_gain_matches_equivalent_individual_adjustments() {
    const LABELS: &str = "loop: {asset: effect, source_start_s: 0, source_end_s: 0.4, gain_db: -25, after_voice_gap_s: 0.05, end_post_roll_s: 0.2}
accent:
  end_post_roll_s: 0.2
  default_length_s: 0.2
  repeat_gap_s: 0.02
  patterns:
    - layers:
        - {asset: effect, source_start_s: 0, source_end_s: 0.05, at_s: 0, gain_db: -30}
        - {asset: accent, source_start_s: 0.1, source_end_s: 0.15, at_s: 0.04, gain_db: -36}
";
    let binary = binary();
    let fixture = se_fixture_with_labels(false, None, false, write_wav, LABELS, "[SE: accent]\n");
    let work = fixture.root.path();
    let set_config = track_settings(work);
    let (analysis_id, archive, ids) = archive_selected_se(&fixture, &fixture.asr);
    let build = selection_renderer(&fixture, &binary, analysis_id, &archive, &SE_ANCHORS);
    use crate::support::read_json as read;

    let baseline = build(&fixture.track);
    let baseline_placements = read(baseline.join("se-placements.json"));
    let baseline_gains = placement_gains(&baseline_placements);
    let accent_id = format!("se:{}:0", ids[&3]);
    let overridden = format!("se:{}:1", ids[&3]);
    let accent_prefix = format!("se:{}:", ids[&3]);
    let mut accent_ids = baseline_placements["placements"]
        .rows()
        .iter()
        .filter(|placement| {
            placement["id"]
                .as_str()
                .is_some_and(|id| id.starts_with(&accent_prefix))
        })
        .map(|placement| placement["id"].text().to_owned())
        .collect::<Vec<_>>();
    assert!(
        accent_ids.len() > 2,
        "repetition must expand layers: {accent_ids:?}"
    );
    assert!(accent_ids.contains(&overridden));
    accent_ids.sort();

    set_config("    se_label_gain_adjustments_db: {}\n");
    let empty = se_prepared(work);
    assert_eq!(
        empty.build_settings_sha256,
        fixture.track.build_settings_sha256
    );
    let empty_artifact = build(&empty);
    assert_eq!(
        read(empty_artifact.join("se-placements.json")),
        baseline_placements
    );
    compare_audio(&empty_artifact, &baseline, IDENTICAL_AUDIO);

    set_config(&format!(
        "    se_label_gain_adjustments_db: {{accent: 6}}\n    se_gain_adjustments_db: {{'{}': 0}}\n",
        overridden
    ));
    let labeled = se_prepared(work);
    let labeled_artifact = build(&labeled);
    let labeled_placements = read(labeled_artifact.join("se-placements.json"));
    let labeled_gains = placement_gains(&labeled_placements);
    for (id, before) in &baseline_gains {
        let delta = if accent_ids.contains(id) && id != &overridden {
            6.0
        } else {
            0.0
        };
        assert!((labeled_gains[id] - before - delta).abs() < 1e-9, "{id}");
    }
    assert!(accent_ids.iter().any(|id| id != &accent_id));

    let individual = accent_ids
        .iter()
        .map(|id| format!("'{}': {}", id, if id == &overridden { 0 } else { 6 }))
        .collect::<Vec<_>>()
        .join(", ");
    set_config(&format!("    se_gain_adjustments_db: {{{individual}}}\n"));
    let individual_track = se_prepared(work);
    let individual_artifact = build(&individual_track);
    assert_eq!(
        read(individual_artifact.join("se-placements.json")),
        labeled_placements
    );
    compare_audio(&individual_artifact, &labeled_artifact, IDENTICAL_AUDIO);
    assert_eq!(
        verified_pcm(&individual_artifact.join("mix.wav")).samples,
        verified_pcm(&labeled_artifact.join("mix.wav")).samples
    );
    println!(
        "label gain and equivalent individual adjustments produced identical placements and PCM"
    );
}

pub(super) fn label_gain_applies_to_continuous_se() {
    const ANCHORS: [(usize, i64); 5] = [
        (2, 10_000),
        (3, 12_000),
        (5, 42_000),
        (6, 240_000),
        (8, 300_000),
    ];

    let binary = binary();
    let fixture = se_fixture(true);
    let work = fixture.root.path();
    let (analysis_id, archive) = analyze_selected_se(&fixture, &fixture.asr);
    let build = selection_renderer(&fixture, &binary, analysis_id, &archive, &ANCHORS);
    use crate::support::read_json as read;
    let baseline = build(&fixture.track);
    let baseline_json = read(baseline.join("se-placements.json"));
    track_settings(work)("    se_label_gain_adjustments_db: {loop: 6, fast: -3, accent: 0}\n");
    let adjusted = build(&se_prepared(work));
    let adjusted_json = read(adjusted.join("se-placements.json"));
    assert_eq!(adjusted_json["stops"], baseline_json["stops"]);
    let labels = fixture
        .track
        .script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            otohane_io::script::LineKind::Se { label, .. } => {
                Some((line.id.as_str(), label.as_str()))
            }
            _ => None,
        })
        .collect::<BTreeMap<_, _>>();
    let baseline_rows = baseline_json["placements"].rows();
    let adjusted_rows = adjusted_json["placements"].rows();
    assert_eq!(baseline_rows.len(), adjusted_rows.len());
    for (before, after) in baseline_rows.iter().zip(adjusted_rows) {
        assert_eq!(before["id"], after["id"]);
        let delta = match labels[placement_cue(before["id"].text())] {
            "loop" => 6.0,
            "fast" => -3.0,
            _ => 0.0,
        };
        assert!((after["gain_db"].number() - before["gain_db"].number() - delta).abs() < 1e-9);
        let mut geometry = before.clone();
        geometry.fields_mut().remove("gain_db");
        let mut adjusted_geometry = after.clone();
        adjusted_geometry.fields_mut().remove("gain_db");
        assert_eq!(geometry, adjusted_geometry);
    }
    compare_audio(
        &baseline,
        &adjusted,
        &[
            ("soundcraft/voice.wav", true),
            ("soundcraft/se.wav", false),
            ("mix.wav", false),
        ],
    );
}

pub(super) fn vocabulary_gain_matches_manual_soundcraft_build_and_published_audition() {
    const LABELS: &str = "loop: {asset: effect, source_start_s: 0, source_end_s: 0.4, vocabulary_gain_db: -7.1, after_voice_gap_s: 0.05, end_post_roll_s: 0.2}
accent:
  vocabulary_gain_db: -6.4
  vocabulary_reference_lufs: -39.6
  end_post_roll_s: 0.2
  spans_performed_sound: true
  patterns:
    - layers:
        - {asset: accent, source_start_s: 0, source_end_s: 0.10, at_s: 0}
        - {asset: accent, source_start_s: 0.10, source_end_s: 0.19, at_s: 0.08, gain_db: -2.23}
";
    let binary = binary();
    let fixture = se_fixture_with_labels(
        false,
        None,
        false,
        |path, _, _, head| {
            write_wav(path, false, 45.0, head);
            let mut wav = fs::read(path).unwrap();
            let at = 44 + 24_000 * 4;
            for channel in wav[at..at + 4].as_chunks_mut::<2>().0 {
                channel.copy_from_slice(&1_400_i16.to_le_bytes());
            }
            fs::write(path, wav).unwrap();
        },
        LABELS,
        "[SE: accent]\n",
    );
    let work = fixture.root.path();
    let (analysis_id, archive, ids) = archive_selected_se(&fixture, &fixture.asr);
    let ready = selected_edit(&fixture.track, &archive, true, &SE_ANCHORS);
    let build = |track: &PreparedTrack, active: Option<&Path>| {
        fixture
            .pass(&binary)
            .track(track)
            .analysis(analysis_id)
            .build(&active.map_or_else(|| ready.clone(), load_edit))
            .unwrap()
    };
    let read = |path: &Path, name: &str| -> Value { read_json(path.join(name)) };

    let machine = work.join(".otohane");
    fs::create_dir(&machine).unwrap();
    fs::write(
        machine.join("machine.json"),
        r#"{"schema_version":"otohane_machine_v1","work":{"se_catalog":"../audition-catalog.json"}}"#,
    )
    .unwrap();
    let materials: Vec<_> = se_catalog(work)
        .into_iter()
        .map(|asset| {
            json!({"id":asset.id,"path":asset.path.file_name().unwrap().to_str().unwrap(),"content_sha256":asset.sha256})
        })
        .collect();
    fs::write(
        work.join("audition-catalog.json"),
        json!({"materials":materials}).to_string(),
    )
    .unwrap();
    let preview = tempfile::tempdir().unwrap();
    let audition = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_otohane"));
        command
            .env_remove("OTOHANE_RECORDING")
            .env_remove("OTOHANE_MACHINE");
        public_report(
            public_cli(
                command,
                work,
                work,
                "audition-se",
                &[OsStr::new("--out"), preview.path().as_os_str()],
            ),
            "audition-se",
            0,
        )
    };
    let entry =
        |manifest: &Value, label: &str| manifest["entries"].row("label", &json!(label)).clone();
    let fallback = audition();
    assert_eq!(fallback["mix_reference"]["kind"], "standard_voice");
    assert_eq!(fallback["mix_reference"]["voice_median_lufs"], -34.46);
    let fallback_loop = entry(&fallback, "loop");
    assert_eq!(fallback_loop["label_gain_db"], -7.1);
    assert_eq!(
        fallback_loop["sources"][0]["audio"]["provisional_mix"]["requested_gain_db"],
        -7.1
    );

    let first = build(&fixture.track, None);
    let a = first.artifact.unwrap();
    let active = a.join("edit.json");
    let report_a = read(&a, "build-report.json");
    let placements_a = read(&a, "se-placements.json");
    let median = report_a["gain"]["median_lufs"].number();
    let common = report_a["gain"]["common_gain_db"].number();
    assert!((-60.0..=-55.0).contains(&median), "median {median}");
    assert!(common > 20.0, "common {common}");
    let loop_word = -7.1 + (median - (-34.46));
    let pattern_word = -6.4 + (median - (-39.6));
    let loop_id = format!("se:{}:0", ids[&2]);
    let pattern_ids = [format!("se:{}:0", ids[&3]), format!("se:{}:1", ids[&3])];
    let gains_a = placement_gains(&placements_a);
    assert_eq!(gains_a.len(), 3);
    for (id, word, layer) in [
        (&loop_id, loop_word, 0.0),
        (&pattern_ids[0], pattern_word, 0.0),
        (&pattern_ids[1], pattern_word, -2.23),
    ] {
        assert_eq!(
            gains_a[id],
            ((common + (word + layer)) * 10.0).round_ties_even() / 10.0
        );
    }

    let publication = fixture.output.join(".otohane-v2");
    fs::create_dir(&publication).unwrap();
    fs::write(
        publication.join("synthetic_Tr1.json"),
        json!({
            "build_id":first.build_id.unwrap().to_hex(),"analysis_id":analysis_id.to_hex(),
            "analysis_root":fixture.analysis,"edit_ledger":active,
        })
        .to_string(),
    )
    .unwrap();
    let published = audition();
    assert_eq!(published["mix_reference"]["kind"], "published_build");
    assert_eq!(published["mix_reference"]["voice_median_lufs"], median);
    for (label, word, ids) in [
        ("loop", loop_word, std::slice::from_ref(&loop_id)),
        ("accent", pattern_word, pattern_ids.as_slice()),
    ] {
        let preview_entry = entry(&published, label);
        assert_eq!(preview_entry["label_gain_db"], word);
        for (source, id) in preview_entry["sources"].rows().iter().zip(ids) {
            let mix = &source["audio"]["provisional_mix"];
            assert_eq!(mix["requested_gain_db"], gains_a[id]);
            assert_eq!(mix["headroom_reduction_db"], 0.0);
        }
    }
    let pattern = entry(&published, "accent");
    let preview_pcm = |audio: &Value| {
        let path = preview.path().join(audio["provisional_mix"]["wav"].text());
        verified_pcm(&path).samples
    };
    let composite = preview_pcm(&pattern["pattern_audio"]);
    let second_layer = preview_pcm(&pattern["sources"][1]["audio"]);
    assert_eq!(composite[4_800 * 2..], second_layer[(4_800 - 3_840) * 2..]);

    let labels = work.join("labels.yaml");
    fs::write(
        &labels,
        LABELS
            .replace("vocabulary_gain_db: -7.1", &format!("gain_db: {loop_word}"))
            .replace(
                "vocabulary_gain_db: -6.4\n  vocabulary_reference_lufs: -39.6",
                &format!("gain_db: {pattern_word}"),
            ),
    )
    .unwrap();
    let manual = se_prepared(work);
    assert_ne!(
        manual.build_settings_sha256,
        fixture.track.build_settings_sha256
    );
    assert_eq!(
        manual.snapshot.identity(),
        fixture.track.snapshot.identity()
    );
    let b = build(&manual, Some(&active)).artifact.unwrap();
    assert_eq!(read(&b, "se-placements.json"), placements_a);
    compare_audio(&a, &b, &[("mix.wav", true)]);

    fs::write(labels, LABELS).unwrap();
    set_placement_gain(work, &pattern_ids[1], 4.0);
    let adjusted = se_prepared(work);
    assert_ne!(
        adjusted.build_settings_sha256,
        fixture.track.build_settings_sha256
    );
    let c = build(&adjusted, Some(&active)).artifact.unwrap();
    assert_eq!(
        read(&c, "build-report.json")["snapshot_sha256"],
        report_a["snapshot_sha256"]
    );
    let mut expected = gains_a;
    let second_gain = expected.get_mut(&pattern_ids[1]).unwrap();
    *second_gain = ((*second_gain + 4.0) * 10.0).round() / 10.0;
    assert_eq!(placement_gains(&read(&c, "se-placements.json")), expected);
    println!("median {median} LUFS, common gain {common} dB, manual and vocabulary mixes match");
}

fn compare_audio(first: &Path, second: &Path, expected: &[(&str, bool)]) {
    for &(file, identical) in expected {
        let left = fs::read(first.join(file)).unwrap();
        let right = fs::read(second.join(file)).unwrap();
        assert_eq!(left == right, identical, "{file}");
    }
}

const IDENTICAL_AUDIO: &[(&str, bool)] = &[
    ("soundcraft/voice.wav", true),
    ("soundcraft/se.wav", true),
    ("mix.wav", true),
];

fn placement_gains(placements: &Value) -> BTreeMap<String, f64> {
    placements["placements"]
        .rows()
        .iter()
        .map(|p| (p["id"].text().to_owned(), p["gain_db"].number()))
        .collect()
}

fn selection_renderer<'a>(
    fixture: &'a Fixture,
    binary: &'a Path,
    id: otohane_plan::snapshot::ContentHash,
    archive: &otohane_io::analysis::AnalysisArtifact,
    anchors: &[(usize, i64)],
) -> impl Fn(&PreparedTrack) -> std::path::PathBuf + 'a {
    let ready = selected_edit(&fixture.track, archive, false, anchors);
    move |track| {
        fixture
            .pass(binary)
            .analysis(id)
            .track(track)
            .build(&ready)
            .unwrap()
            .artifact
            .unwrap()
    }
}
