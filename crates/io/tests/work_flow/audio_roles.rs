use otohane_io::script::LineKind;
use otohane_io::snapshot::ProfileInput;
use otohane_io::work::PrepareOptions;
use otohane_io::work::Work;
use std::fs;

use super::fixtures::{prepare_track, project, wav, write, SINGLE_TRACK};
use super::support;

pub(super) fn overrides_marker_and_measured_processed_audio() {
    use otohane_dsp::synchronization::{ChannelLag, SyncProfile, SyncStatus};
    use otohane_io::snapshot::ProcessedSyncFailure;
    use otohane_plan::snapshot::AudioRole;
    use sha2::{Digest, Sha256};
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in [
        "voice1.wav",
        "voice2.wav",
        "special.wav",
        "processed.wav",
        "marker.wav",
    ] {
        wav(&root.join(name), 4800);
    }
    let mut seed = 23u32;
    let source: Vec<_> = (0..4800)
        .map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let left = ((seed >> 16) as i16) / 2;
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let right = ((seed >> 16) as i16) / 2;
            if (512..1024).contains(&(i % 1600)) {
                [0, 0]
            } else {
                [left, right]
            }
        })
        .collect();
    let write_frames = |name, frames: &[[i16; 2]]| {
        write(
            root,
            name,
            support::pcm(
                support::Container::Riff,
                48_000,
                2,
                16,
                frames.len(),
                |frame, channel| i32::from(frames[frame][channel]),
            ),
        );
    };
    write_frames("special.wav", &source);
    let processed: Vec<_> = source.iter().map(|[l, r]| [l / 2, r / 2]).collect();
    write_frames("processed.wav", &processed);
    write(root, "script1.txt", "hello\n");
    write(
        root,
        "special.txt",
        "[BINAURAL angle=left distance=near voice=soft]\nhello\n",
    );
    write(root, "profile", b"profile");
    write(root, "otohane.yaml", "work_id: W\noutput: out\ntracks:\n  - Tr1\n  - track: Tr2\n    script: special.txt\n    audio: {edit: special.wav, processed: processed.wav, marker: marker.wav}\nscript: 'script{n}.txt'\naudio: {edit: 'voice{n}.wav', processed: processed.wav}\nmarker_detection: {threshold: 0.25, min_gap_frames: 1}\n");
    let work = Work::load(root).unwrap();
    assert_eq!(work.tracks[1].audio.edit, root.join("special.wav"));
    let profile = || ProfileInput {
        id: "p".into(),
        version: "v1".into(),
        path: root.join("profile"),
    };
    let opts = || PrepareOptions {
        clock_id: 7,
        profile: profile(),
        catalog_path: None,
        catalog: &[],
        sync_profile: None,
    };
    assert!(work
        .prepare_track_with_context(
            "Tr2",
            opts(),
            &otohane_io::work::PreparationContext::new(None)
        )
        .is_err());
    let sync_profile = SyncProfile {
        window_frames: 512,
        search_lag_frames: 12,
        min_ac_rms: 0.01,
        min_correlation: 0.8,
        min_phat_peak_margin: 0.04,
        min_correlation_margin: 0.04,
    };
    let measured = || PrepareOptions {
        sync_profile: Some(sync_profile),
        ..opts()
    };
    let prepared = prepare_track(&work, "Tr2", measured()).unwrap();
    assert!(matches!(
        prepared.script.lines[0].kind,
        LineKind::Binaural { .. }
    ));
    assert!(prepared.snapshot.audio(AudioRole::Marker).is_some());
    assert!(prepared.snapshot.audio(AudioRole::Processed).is_some());
    let proof = prepared.snapshot.bundle().processed().unwrap();
    let evidence = prepared.processed_sync.unwrap();
    let hash = |path| format!("{:x}", Sha256::digest(fs::read(root.join(path)).unwrap()));
    assert_eq!(evidence.edit_sha256.to_hex(), hash("special.wav"));
    assert_eq!(evidence.processed_sha256.to_hex(), hash("processed.wav"));
    assert_eq!(
        evidence.edit_sha256,
        prepared.snapshot.audio(AudioRole::Edit).unwrap().sha256()
    );
    assert_eq!(
        evidence.processed_sha256,
        prepared
            .snapshot
            .audio(AudioRole::Processed)
            .unwrap()
            .sha256()
    );
    assert_eq!(evidence.report.status, SyncStatus::Synchronized);
    assert_eq!(
        evidence.report.detector_version,
        otohane_dsp::synchronization::DETECTOR_VERSION
    );
    assert_eq!(evidence.report.windows.len(), 13);
    assert_eq!(
        proof
            .windows()
            .iter()
            .map(|window| {
                assert_eq!(window.lags(), (Some(0), Some(0)));
                window.range().start().value()
            })
            .collect::<Vec<_>>(),
        [0, 1024, 1600, 2144, 2688, 3200, 4224],
    );
    let alternate = prepare_track(
        &work,
        "Tr2",
        PrepareOptions {
            sync_profile: Some(SyncProfile {
                min_correlation: 0.75,
                ..sync_profile
            }),
            ..opts()
        },
    )
    .unwrap();
    assert_eq!(
        alternate.snapshot.source_binding(),
        prepared.snapshot.source_binding()
    );
    assert_ne!(alternate.snapshot.identity(), prepared.snapshot.identity());

    let shifted: Vec<_> = std::iter::repeat_n([0, 0], 4)
        .chain(processed.iter().copied())
        .take(source.len())
        .collect();
    let failure = |frames: &[[i16; 2]], status| {
        write_frames("processed.wav", frames);
        let Err(error) = prepare_track(&work, "Tr2", measured()) else {
            panic!("processed audio with status {status:?} must fail");
        };
        let failure = error
            .into_inner()
            .unwrap()
            .downcast::<ProcessedSyncFailure>()
            .unwrap();
        assert_eq!(failure.0.report.status, status);
        failure
    };
    let inverted: Vec<_> = processed.iter().map(|[l, r]| [*l, -*r]).collect();
    let mismatch = failure(&inverted, SyncStatus::Misaligned);
    assert_eq!(mismatch.0.processed_sha256.to_hex(), hash("processed.wav"));
    assert_ne!(mismatch.0.processed_sha256, evidence.processed_sha256);
    assert!(matches!(
        mismatch.0.report.windows[0].right,
        Some(ChannelLag::PolarityInverted { lag: 0, .. })
    ));
    failure(&vec![[0, 0]; source.len()], SyncStatus::Unmeasured);
    let failure = failure(&shifted, SyncStatus::Misaligned);
    for window in &failure.0.report.windows {
        if window.start_frame % 1600 == 512 {
            assert!(matches!(window.left, ChannelLag::Unmeasured { .. }));
            assert!(matches!(window.right, Some(ChannelLag::Unmeasured { .. })));
        } else {
            assert!(matches!(window.left, ChannelLag::Measured { lag: 4, .. }));
            assert!(matches!(
                window.right,
                Some(ChannelLag::Measured { lag: 4, .. })
            ));
        }
    }
}

pub(super) fn explicit_null_override_and_unsupported_interpretation() {
    let dir = project(&[("voice.wav", 4800), ("marker.wav", 4800)], &[("script", "hello"), ("profile", "profile"), ("interpretation.json", "{}"), ("otohane.yaml", "work_id: W\noutput: out\ntracks:\n - track: Tr1\n   audio: {marker: null}\n - track: Tr2\n   se_interpretation: interpretation.json\nscript: script\naudio: {edit: voice.wav, marker: marker.wav}\nmarker_detection: {threshold: 0.25, min_gap_frames: 1}\n")]);
    let root = dir.path();
    let error = Work::load(root).unwrap_err();
    let config = root.join("otohane.yaml");
    let content = std::fs::read_to_string(&config).unwrap();
    std::fs::write(
        config,
        content.replace(
            "   se_interpretation: interpretation.json
",
            "",
        ),
    )
    .unwrap();
    let work = Work::load(root).unwrap();
    assert!(work.tracks[0].audio.marker.is_none());
    assert!(work.tracks[1].audio.marker.is_some());
    assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
    assert_eq!(
        error.to_string(),
        "SE interpretation input (otohane.se-interpretation.v2) is not supported by this version"
    );
}
pub(super) fn processed_is_consistent_across_tracks_after_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["voice1.wav", "voice2.wav", "processed.wav"] {
        wav(&root.join(name), 4800);
    }
    write(root, "script", "hello");
    let base = "work_id: W\noutput: out\nscript: script\naudio: {edit: 'voice{n}.wav'}\n";
    let config = root.join("otohane.yaml");
    let processed = " - track: Tr1\n   audio: {processed: processed.wav}\n";
    for (tracks, expected) in [
        (" [Tr1, Tr2]\n".into(), Some(false)),
        (
            format!("\n{processed}{}", processed.replace("Tr1", "Tr2")),
            Some(true),
        ),
        (format!("\n{processed} - Tr2\n"), None),
    ] {
        fs::write(&config, format!("{base}tracks:{tracks}")).unwrap();
        let result = Work::load(root);
        if let Some(expected) = expected {
            assert!(result
                .unwrap()
                .tracks
                .iter()
                .all(|t| t.audio.processed.is_some() == expected));
        } else {
            assert!(result.is_err());
        }
    }
}

pub(super) fn explicit_delivery_mute_requires_delivery() {
    let dir = project(
        &[("voice.wav", 4800), ("center.wav", 4800)],
        &[("script", "hello")],
    );
    let root = dir.path();
    let base = SINGLE_TRACK;
    for (config, valid) in [
        (base.to_owned(), true),
        (format!("{base}mute: [delivery]\n"), false),
        (
            format!("{base}mute: [delivery]\n")
                .replace("edit: voice.wav", "edit: voice.wav, delivery: center.wav"),
            true,
        ),
    ] {
        write(root, "otohane.yaml", config);
        assert_eq!(Work::load(root).is_ok(), valid);
    }
}
pub(super) fn audio_roles_cannot_share_same_file_or_inode() {
    let dir = project(
        &[("voice.wav", 4800), ("center.wav", 4800)],
        &[("script", "hello")],
    );
    let root = dir.path();
    support::link_fixture(root.join("voice.wav"), root.join("alias.wav"), false);
    let base = "work_id: W\noutput: out\ntracks: [Tr1]\nscript: script\n";
    for audio in [
        "{edit: voice.wav, marker: ./voice.wav}",
        "{edit: voice.wav, delivery: alias.wav}",
        "{edit: voice.wav, processed: ./voice.wav}",
        "{edit: voice.wav, processed: alias.wav}",
        "{edit: voice.wav, delivery: center.wav, marker: center.wav}",
    ] {
        write(root, "otohane.yaml", format!("{base}audio: {audio}\n"));
        assert!(Work::load(root)
            .unwrap_err()
            .to_string()
            .contains("same file"));
    }
}
