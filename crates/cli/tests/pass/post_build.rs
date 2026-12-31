use super::support::*;
use serde_json::json;
use std::{fs, path::Path};

#[test]
fn build_input_failure_reports_unmeasured_acceptance_inspection() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let work = coverage_work(root, "", "おはよう。");
    save_json(
        root.join("recording.json"),
        &json!({
            "schema": "otohane.v2-recorded-inputs.v1",
            "soundcraft": root.join("missing-soundcraft"),
            "tracks": {},
        }),
    );

    let report = recording_report(
        root,
        &work,
        "build",
        &cli_args!["--edit", "edit.json", "--map", "map.json"],
        4,
    );
    let track = &report["tracks"][0];
    let error = track["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("missing-soundcraft") || error.contains("soundcraft"),
        "input failure must name the missing settings asset: {report}"
    );
    assert!(
        !work.join("build").exists(),
        "no build output on input failure"
    );
    let inspection = &track["acceptance_inspection"];
    assert_fields(
        inspection,
        json!({"schema": "otohane.acceptance-inspection.v1", "final_voice": "unmeasured"}),
    );
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn build_renders_processed_repair_without_rerecord() {
    use otohane_dsp::synchronization::SyncProfile;
    use otohane_io::{
        snapshot::ProfileInput,
        work::{PrepareOptions, Work},
    };

    fn noise_sample(frame: i64) -> i16 {
        let mut seed = (frame as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15)
            .wrapping_add(0x243F_6A88_85A3_08D3);
        seed ^= seed >> 30;
        seed = seed.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        seed ^= seed >> 27;
        seed = seed.wrapping_mul(0x94D0_49BB_1331_11EB);
        seed ^= seed >> 31;
        ((((seed >> 16) as u16) as i32 - 32_768) / 16) as i16
    }
    fn write_raw(path: &Path, _: i64) {
        write_wav_samples(path, |frame| {
            if (12_000..15_000).contains(&frame) {
                0
            } else {
                noise_sample(frame)
            }
        });
    }

    let binary = binary();
    let raw = Fixture::with(FixtureSpec {
        write_edit: &write_raw,
        ..Default::default()
    });
    let processed = Fixture::with(FixtureSpec {
        write_edit: &write_raw,
        prepare: &|work| {
            write_wav_samples(&work.join("repaired.wav"), noise_sample);
            let yaml = work.join("otohane.yaml");
            let text = fs::read_to_string(&yaml).unwrap();
            fs::write(
                &yaml,
                text.replace(
                    "audio: {edit: edit.wav}",
                    "audio: {edit: edit.wav, processed: repaired.wav}",
                ),
            )
            .unwrap();
            let loaded = Work::load(work).unwrap();
            let profile = ProfileInput::from_work(&loaded).unwrap();
            loaded
                .prepare_track_with_context(
                    "Tr1",
                    PrepareOptions {
                        clock_id: 7,
                        profile,
                        catalog_path: None,
                        catalog: &[],
                        sync_profile: Some(SyncProfile {
                            window_frames: 512,
                            search_lag_frames: 12,
                            min_ac_rms: 0.01,
                            min_correlation: 0.8,
                            min_phat_peak_margin: 0.04,
                            min_correlation_margin: 0.04,
                        }),
                    },
                    &otohane_io::work::PreparationContext::new(None),
                )
                .unwrap()
        },
        ..Default::default()
    });

    let build = |fixture: &Fixture| {
        fixture
            .build_edit(
                fixture.analysis_id,
                &fixture.edit(false),
                fixture.options(&binary),
            )
            .unwrap()
    };
    let raw_out = build(&raw);
    let processed_out = build(&processed);
    let raw_dir = raw_out.artifact.expect("raw build must publish");
    let processed_dir = processed_out
        .artifact
        .expect("processed build must publish");
    let report = |dir: &Path| load_json(dir.join("build-report.json"));
    let (raw_report, processed_report) = (report(&raw_dir), report(&processed_dir));

    let raw_inspection = &raw_report["acceptance_inspection"];
    let processed_inspection = &processed_report["acceptance_inspection"];
    let processed_sha =
        otohane_io::snapshot::hash_path(&processed.root.path().join("repaired.wav")).unwrap();
    assert_eq!(
        processed_inspection["binding"]["render_source_sha256"],
        processed_sha.to_hex()
    );
    assert_ne!(
        raw_inspection["binding"]["render_source_sha256"],
        processed_inspection["binding"]["render_source_sha256"],
        "processed render source must differ from the raw edit"
    );
    assert_ne!(
        raw_inspection["binding"]["voice_pcm_sha256"],
        processed_inspection["binding"]["voice_pcm_sha256"],
        "repaired PCM must change the voice binding"
    );
    assert_eq!(
        raw_inspection["binding"]["coverage_origin"],
        "editing_archive"
    );
    assert_eq!(
        processed_inspection["binding"]["coverage_origin"],
        "editing_archive"
    );
}
