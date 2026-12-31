#![cfg(test)]

mod support;

use otohane_io::{
    envelope_levels::{
        read_verified_levels, read_verified_levels_with_registry, read_verified_levels_with_window,
        EnvelopeObservationStats,
    },
    observation_cache::{reset_sync_stats, sync_stats, ObservationCache},
    snapshot::{hash_path, ProfileInput, SnapshotInput, VerifiedAudioRegistry},
};
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

use support::lock::test_lock;
use support::wave::write_pcm24;
fn envelope_entry(root: &Path) -> std::path::PathBuf {
    let mut entries = fs::read_dir(root.join("envelope"))
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            (entry.path().extension().is_some_and(|ext| ext == "bin")).then_some(entry)
        })
        .collect::<Vec<_>>();
    assert_eq!(entries.len(), 1);
    entries.pop().unwrap().path()
}

fn rewrite_checksum(path: &Path, mutate: impl FnOnce(&mut Vec<u8>)) {
    let mut bytes = fs::read(path).unwrap();
    mutate(&mut bytes);
    let checksum = Sha256::digest(&bytes[..bytes.len() - 32]);
    let end = bytes.len();
    bytes[end - 32..].copy_from_slice(&checksum);
    fs::write(path, bytes).unwrap();
}

#[test]
fn envelope_cache_roundtrip_preserves_bits_and_recovers_from_corruption() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let wav = temp.path().join("source.wav");
    let frames = 1_001usize;
    write_pcm24(&wav, 48_000, 2, frames, |frame, channel| {
        let sign = if (frame + channel) % 7 == 0 { -1 } else { 1 };
        sign * ((frame * 977 + channel * 31_337) % 700_000) as i32
    });
    let sha = hash_path(&wav).unwrap();
    let root = temp.path().join("cache");
    let cache = ObservationCache::with_root_for_testing(root.clone());
    otohane_io::envelope_levels::reset_stats();
    let cold = read_verified_levels(&wav, sha, &cache).unwrap();
    let warm = read_verified_levels(&wav, sha, &cache).unwrap();
    assert_eq!(cold, warm);
    assert_eq!(cold.windows().len(), 2);
    assert_eq!(cold.key().window_frames, 960);
    assert_eq!(
        otohane_io::envelope_levels::stats(),
        EnvelopeObservationStats {
            measurements: 1,
            cache_hits: 1,
            cache_misses: 1
        }
    );

    let entry = envelope_entry(&root);
    assert_eq!(
        entry.file_name().unwrap().to_str().unwrap(),
        "646b738010986bd8aba0463c3e60e2cebf2bdd0cba9e33e7281d546aa9fc3861.bin"
    );
    assert_eq!(
        hash_path(&entry).unwrap().to_hex(),
        "0ebad7382509505f6a7b2088b7e28fd183a5ac8063e65662b3c2379766a12312"
    );
    assert_eq!(
        ContentHash::of(&fs::read(&entry).unwrap()[..137]).to_hex(),
        "b38cb0c16bf169365bd199e0b4947c174b81c3d045d92dab5948bd6ab1faaae9"
    );
    let loaded = cache.load_envelope(cold.key()).expect("valid cache entry");
    for (cached, original) in loaded.windows().iter().zip(cold.windows().iter()) {
        assert_eq!(
            cached.mean_square.map(f64::to_bits),
            original.mean_square.map(f64::to_bits)
        );
        assert_eq!(cached.rms.map(f64::to_bits), original.rms.map(f64::to_bits));
    }

    let recover = || {
        assert!(cache.load_envelope(cold.key()).is_none());
        cache.store_envelope(&cold).unwrap();
        assert!(cache.load_envelope(cold.key()).is_some());
    };
    let mut bytes = fs::read(&entry).unwrap();
    let payload_bit = bytes.len() - 40;
    bytes[payload_bit] ^= 1;
    fs::write(&entry, bytes).unwrap();
    recover();

    const V1_SCHEMA_OFFSET: usize = 8;
    const V1_WINDOW_COUNT_OFFSET: usize = 129;
    const V1_WINDOW_DATA_OFFSET: usize = 137;
    for (offset, value) in [
        (V1_WINDOW_DATA_OFFSET, f64::NAN.to_le_bytes().as_slice()),
        (V1_SCHEMA_OFFSET, &99u32.to_le_bytes()),
        (V1_WINDOW_COUNT_OFFSET, &u64::MAX.to_le_bytes()),
    ] {
        rewrite_checksum(&entry, |bytes| {
            bytes[offset..offset + value.len()].copy_from_slice(value)
        });
        recover();
    }
    let mut truncated = fs::read(&entry).unwrap();
    truncated.pop().unwrap();
    fs::write(&entry, truncated).unwrap();
    recover();

    let mut wrong_method = *cold.key();
    wrong_method.method_sha256 = ContentHash::of(b"different method");
    assert!(cache.load_envelope(&wrong_method).is_none());
    let mut wrong_geometry = *cold.key();
    wrong_geometry.frames += 1;
    assert!(cache.load_envelope(&wrong_geometry).is_none());
}

#[test]
fn envelope_cache_rejects_symlinks_and_cache_write_failure_is_nonfatal() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let wav = temp.path().join("source.wav");
    write_pcm24(&wav, 48_000, 1, 32, |frame, _| frame as i32 * 1000);
    let sha = hash_path(&wav).unwrap();
    let measured = read_verified_levels(&wav, sha, &ObservationCache::disabled()).unwrap();
    #[cfg(unix)]
    {
        let root = temp.path().join("cache");
        let cache = ObservationCache::with_root_for_testing(root.clone());
        cache.store_envelope(&measured).unwrap();
        let entry = envelope_entry(&root);
        let external = temp.path().join("external");
        fs::write(&external, b"do not replace").unwrap();
        fs::remove_file(&entry).unwrap();
        support::links::link_fixture(&external, &entry, true);
        assert!(cache.load_envelope(measured.key()).is_none());
        assert!(cache.store_envelope(&measured).is_err());
        assert_eq!(fs::read(&external).unwrap(), b"do not replace");
    }

    let not_a_directory = temp.path().join("cache-file");
    fs::write(&not_a_directory, b"x").unwrap();
    let broken = ObservationCache::with_root_for_testing(not_a_directory);
    assert!(broken.store_envelope(&measured).is_err());
    broken.store_envelope_nonfatal(&measured);
}

#[test]
fn envelope_cache_concurrent_writers_leave_one_valid_entry() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let wav = temp.path().join("source.wav");
    write_pcm24(&wav, 48_000, 2, 4_001, |frame, channel| {
        (frame as i32 * 97 + channel as i32 * 11) % 100_000
    });
    let sha = hash_path(&wav).unwrap();
    let measured = read_verified_levels(&wav, sha, &ObservationCache::disabled()).unwrap();
    let root = temp.path().join("cache");
    let cache = ObservationCache::with_root_for_testing(root.clone());
    let mut threads = Vec::new();
    for _ in 0..4 {
        let cache = cache.clone();
        let measured = measured.clone();
        threads.push(std::thread::spawn(move || {
            cache.store_envelope(&measured).unwrap()
        }));
    }
    for thread in threads {
        thread.join().unwrap();
    }
    let reopened = ObservationCache::with_root_for_testing(root);
    assert_eq!(reopened.load_envelope(measured.key()).unwrap(), measured);
    assert_eq!(
        read_verified_levels(&wav, sha, &reopened).unwrap(),
        measured
    );
}

#[test]
fn envelope_levels_preserve_partial_mono_silence_and_independent_channels() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let mono = temp.path().join("mono.wav");
    write_pcm24(&mono, 44_100, 1, 1_000, |frame, _| {
        if frame < 882 {
            0
        } else {
            100_000
        }
    });
    let sha = hash_path(&mono).unwrap();
    let levels = read_verified_levels(&mono, sha, &ObservationCache::disabled()).unwrap();
    assert_eq!(levels.key().window_frames, 882);
    assert_eq!(levels.windows().len(), 2);
    assert_eq!(levels.windows()[0].rms, [0.0, 0.0]);
    assert_eq!(levels.max_channel_dbfs()[0], -200.0);
    assert!(levels.windows()[1].rms[0] > 0.0);

    let stereo = temp.path().join("stereo.wav");
    write_pcm24(&stereo, 48_000, 2, 960, |frame, channel| {
        if channel == 1 && frame == 500 {
            7_000_000
        } else {
            0
        }
    });
    let sha = hash_path(&stereo).unwrap();
    let levels = read_verified_levels(&stereo, sha, &ObservationCache::disabled()).unwrap();
    assert_eq!(levels.channel_rms(0).unwrap(), vec![0.0]);
    assert!(levels.channel_rms(1).unwrap()[0] > 0.0);
    assert!(levels.max_channel_dbfs()[0] > -200.0);
}

#[test]
fn envelope_cache_hit_does_not_hide_live_source_replacement() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let wav = temp.path().join("source.wav");
    write_pcm24(&wav, 48_000, 2, 1_920, |frame, channel| {
        100_000 + frame as i32 * 10 + channel as i32
    });
    let sha = hash_path(&wav).unwrap();
    let cache = ObservationCache::with_root_for_testing(temp.path().join("cache"));
    let cold = read_verified_levels(&wav, sha, &cache).unwrap();
    assert_eq!(read_verified_levels(&wav, sha, &cache).unwrap(), cold);
    let mut changed = fs::read(&wav).unwrap();
    changed[44] ^= 1;
    fs::write(&wav, changed).unwrap();
    assert!(read_verified_levels(&wav, sha, &cache).is_err());
}

#[test]
fn rejected_measurement_does_not_poison_an_identical_source() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let changed = temp.path().join("changed.wav");
    let intact = temp.path().join("intact.wav");
    write_pcm24(&intact, 48_000, 1, 1_920, |_, _| 0);
    let sha = hash_path(&intact).unwrap();
    for use_registry in [false, true] {
        write_pcm24(&changed, 48_000, 1, 1_920, |_, _| 0);
        assert_eq!(hash_path(&changed).unwrap(), sha);
        let cache = ObservationCache::disabled();
        let registry = VerifiedAudioRegistry::default();
        let change_during_observation = |_| {
            use std::io::{Seek, SeekFrom, Write};
            // ext4 timestamps advance once per kernel tick, up to 10 ms.
            std::thread::sleep(std::time::Duration::from_millis(20));
            let mut wav = fs::OpenOptions::new().write(true).open(&changed).unwrap();
            wav.seek(SeekFrom::End(-960 * 3)).unwrap();
            wav.write_all(&[0, 0, 0x40].repeat(960)).unwrap();
            Ok(960)
        };
        let rejected = if use_registry {
            read_verified_levels_with_registry(
                &changed,
                sha,
                &cache,
                change_during_observation,
                &registry,
            )
        } else {
            read_verified_levels_with_window(&changed, sha, &cache, change_during_observation)
        };
        assert!(rejected.is_err());
        let levels = read_verified_levels(&intact, sha, &cache).unwrap();
        assert_eq!(levels.channel_rms(0).unwrap(), vec![0.0; 2]);

        let changed_sha = hash_path(&changed).unwrap();
        assert_ne!(changed_sha, sha);
        let levels = read_verified_levels(&changed, changed_sha, &cache).unwrap();
        assert_eq!(levels.channel_rms(0).unwrap(), vec![0.0, 0.5]);
    }
}

#[test]
fn sync_cache_roundtrip_validates_full_proof_and_recovers_from_corruption() {
    let _guard = test_lock();
    use otohane_dsp::synchronization::{
        ChannelLag, DetectorVersion, LagWindow, PeakEvidence, SyncPreprocessing, SyncProfile,
        SyncReport, SyncStatus,
    };
    use otohane_io::observation_cache::{sync_method_identity, SyncCacheKey};

    let profile = SyncProfile {
        window_frames: 64,
        search_lag_frames: 8,
        min_ac_rms: 0.00016,
        min_correlation: 0.83,
        min_phat_peak_margin: 0.91,
        min_correlation_margin: 0.00015,
    };
    let peaks = PeakEvidence {
        phat_peak: 0.99,
        other_phat_peak: 0.05,
        correlation: 0.95,
        other_correlation_magnitude: 0.2,
    };
    let report = SyncReport {
        detector_version: DetectorVersion::GccPhatV2,
        frames: 192,
        profile,
        preprocessing: SyncPreprocessing::PeakNormalizeThenRemoveMean,
        windows: (0..3)
            .map(|index| LagWindow {
                start_frame: index * 64,
                end_frame: (index + 1) * 64,
                left: ChannelLag::Measured { lag: 0, peaks },
                right: Some(ChannelLag::Measured { lag: 0, peaks }),
            })
            .collect(),
        status: SyncStatus::Synchronized,
    };
    let edit = ContentHash::of(b"edit");
    let processed = ContentHash::of(b"processed");
    let method = sync_method_identity(profile);
    let temp = tempfile::tempdir().unwrap();
    let cache = ObservationCache::with_root_for_testing(temp.path().join("cache"));
    let key = |sample_rate, frames, channels| SyncCacheKey {
        edit_sha256: edit,
        processed_sha256: processed,
        sample_rate,
        method_sha256: method,
        frames,
        channels,
    };
    let load = |sample_rate, frames, channels| {
        cache.load_sync(key(sample_rate, frames, channels), profile)
    };
    assert!(cache.store_sync(&key(48_000, 192, 1), &report).is_err());
    assert!(cache.store_sync(&key(48_000, 191, 2), &report).is_err());
    cache.store_sync(&key(48_000, 192, 2), &report).unwrap();
    assert_eq!(load(48_000, 192, 2), Some(report.clone()));
    assert_eq!(load(44_100, 192, 2), None);
    assert_eq!(load(48_000, 192, 1), None);
    assert_eq!(load(48_000, 191, 2), None);

    let entry = fs::read_dir(temp.path().join("cache/processed-sync"))
        .unwrap()
        .filter_map(|entry| {
            let entry = entry.unwrap();
            (entry.path().extension().is_some_and(|ext| ext == "json")).then_some(entry)
        })
        .next()
        .unwrap()
        .path();
    assert_eq!(
        entry.file_name().unwrap().to_str().unwrap(),
        "ae2099c38248a91a5a85f81043c768d2b9874d0c9ba90adf42e9272302a8b938.json"
    );
    for (pointer, value) in [
        ("/windows/1/left/lag", serde_json::json!(1)),
        (
            "/detector_version",
            serde_json::json!("otohane.gcc-phat.v1"),
        ),
    ] {
        let mut raw: serde_json::Value =
            serde_json::from_slice(&fs::read(&entry).unwrap()).unwrap();
        *raw["report"].pointer_mut(pointer).unwrap() = value;
        let payload = serde_json::to_vec(&raw["report"]).unwrap();
        raw["payload_sha256"] = serde_json::json!(format!("{:x}", Sha256::digest(payload)));
        fs::write(&entry, serde_json::to_vec_pretty(&raw).unwrap()).unwrap();
        assert_eq!(load(48_000, 192, 2), None);
        cache.store_sync(&key(48_000, 192, 2), &report).unwrap();
        assert_eq!(load(48_000, 192, 2), Some(report.clone()));
    }

    let mut failed = report;
    failed.status = SyncStatus::Misaligned;
    assert!(cache.store_sync(&key(48_000, 192, 2), &failed).is_err());
}

#[test]
fn processed_sync_cold_warm_and_disabled_cache_preserve_snapshot_identity() {
    let _guard = test_lock();
    let temp = tempfile::tempdir().unwrap();
    let frames = 3 * 262_144usize;
    let sample = |frame: usize, channel: usize| {
        let mut value = (frame as u64)
            .wrapping_mul(1_103_515_245)
            .wrapping_add(12_345);
        value ^= value >> 13;
        value = value.wrapping_mul(1_274_226_149);
        (value >> 16) as i32 % 200_000 + channel as i32 * 17
    };
    write_pcm24(&temp.path().join("edit.wav"), 48_000, 2, frames, sample);
    write_pcm24(
        &temp.path().join("processed.wav"),
        48_000,
        2,
        frames,
        sample,
    );
    fs::write(temp.path().join("script.txt"), "hello\n").unwrap();
    fs::write(
        temp.path().join("otohane.yaml"),
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav, processed: processed.wav}\n",
    )
    .unwrap();
    let input = SnapshotInput {
        work_id: "W".into(),
        track_id: "Tr1".into(),
        clock_id: 7,
        edit: otohane_io::snapshot::AudioInput {
            id: "W:Tr1:edit".into(),
            path: temp.path().join("edit.wav"),
        },
        delivery: None,
        processed: Some(otohane_io::snapshot::ProcessedInput {
            audio: otohane_io::snapshot::AudioInput {
                id: "W:Tr1:processed".into(),
                path: temp.path().join("processed.wav"),
            },
            sync_profile: otohane_dsp::synchronization::SyncProfile::CALIBRATED_48_KHZ,
        }),
        marker: None,
        config: temp.path().join("otohane.yaml"),
        script: temp.path().join("script.txt"),
        profile: ProfileInput {
            id: "default".into(),
            version: "otohane.work.v1".into(),
            hash: ContentHash::from([1; 32]),
        },
        se_labels: None,
        se_assets: Vec::new(),
        se_asset_categories: Default::default(),
        se_catalog: None,
    };
    reset_sync_stats();
    let root = temp.path().join("cache");
    let load =
        |cache| otohane_io::snapshot::load_snapshot(&input, &Default::default(), &cache).unwrap();
    let cold = load(ObservationCache::with_root_for_testing(root.clone()));
    assert_eq!(sync_stats().measurements, 1);
    assert_eq!(sync_stats().cache_hits, 0);
    let warm = load(ObservationCache::with_root_for_testing(root));
    assert_eq!(sync_stats().measurements, 1);
    assert_eq!(sync_stats().cache_hits, 1);
    assert_eq!(cold.snapshot.identity(), warm.snapshot.identity());
    assert_eq!(cold.processed_sync, warm.processed_sync);

    reset_sync_stats();
    let uncached = load(ObservationCache::disabled());
    assert_eq!(sync_stats().measurements, 1);
    assert_eq!(sync_stats().cache_hits, 0);
    assert_eq!(uncached.snapshot.identity(), cold.snapshot.identity());
    assert_eq!(uncached.processed_sync, cold.processed_sync);
}

#[test]
fn pause_quiet_cold_and_persistent_warm_reads_are_identical() {
    use otohane_io::envelope_levels::{reset_stats, stats};
    use otohane_plan::{
        bundle::{Channels, MediaAsset, MediaId},
        interval::SourceRange,
        snapshot::{AudioIdentity, AudioRole},
        time::{Clock, SampleRate},
    };

    let _guard = test_lock();
    reset_stats();
    let temp = tempfile::tempdir().unwrap();
    let wav = temp.path().join("pause-source.wav");
    let frames = 1_001usize;
    write_pcm24(&wav, 48_000, 2, frames, |frame, channel| {
        if (100..900).contains(&frame) {
            if channel == 0 {
                120_000
            } else {
                -90_000
            }
        } else {
            0
        }
    });
    let sha = hash_path(&wav).unwrap();
    let rate = SampleRate::new(48_000).unwrap();
    let clock = Clock::new(7, rate).unwrap();
    let media = MediaAsset::new(
        MediaId::new("raw-Tr1").unwrap(),
        rate,
        frames as i64,
        Channels::Stereo,
    )
    .unwrap();
    let audio = AudioIdentity::new(AudioRole::Edit, media, sha, clock).unwrap();
    let extent = SourceRange::from_values(clock, 0, frames as i64).unwrap();
    let root = temp.path().join("cache");
    let quiet = || {
        let cache = ObservationCache::with_root_for_testing(root.clone());
        let levels = read_verified_levels(&wav, sha, &cache).unwrap();
        otohane_io::observations::pause_quiet_from_levels(&audio, extent, &levels).unwrap()
    };
    let cold = quiet();
    let warm = quiet();
    let warm_again = quiet();
    assert_eq!(cold, warm);
    assert_eq!(warm, warm_again);
    assert_eq!(
        stats(),
        EnvelopeObservationStats {
            measurements: 1,
            cache_hits: 2,
            cache_misses: 1
        }
    );
}
