use otohane_dsp::synchronization::SyncProfile;
use otohane_io::script::LineKind;
use otohane_io::snapshot::ProfileInput;
use otohane_io::work::PrepareOptions;
use otohane_io::work::Work;
use std::{fs, path::Path};

use super::fixtures::{
    catalog_entry, prepare_options, prepare_track, project, wav, write, SINGLE_TRACK,
};
use super::support::{links::link_fixture, wave};

const SHORT_SYNC_PROFILE: SyncProfile = SyncProfile {
    window_frames: 512,
    search_lag_frames: 12,
    min_ac_rms: 0.01,
    min_correlation: 0.8,
    min_phat_peak_margin: 0.04,
    min_correlation_margin: 0.04,
};

fn interrupted_noise() -> Vec<[i16; 2]> {
    let mut seed = 23u32;
    (0..4800)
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
        .collect()
}

fn write_frames(root: &Path, name: &str, frames: &[[i16; 2]]) {
    write(
        root,
        name,
        wave::pcm(
            wave::Container::Riff,
            48_000,
            2,
            16,
            frames.len(),
            |frame, channel| i32::from(frames[frame][channel]),
        ),
    );
}

#[test]
fn snapshot_identity_covers_every_bound_input() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let source = interrupted_noise();
    write_frames(root, "edit.wav", &source);
    let processed: Vec<_> = source.iter().map(|[l, r]| [l / 2, r / 2]).collect();
    write_frames(root, "processed.wav", &processed);
    write(
        root,
        "delivery.wav",
        wave::pcm(wave::Container::Riff, 48_000, 1, 16, 4800, |_, _| 0),
    );
    for name in ["marker.wav", "effect.wav"] {
        wav(&root.join(name), 4800);
    }
    write(root, "script.txt", "hello\n[SE: door]\n");
    write(root, "labels.yaml", "door: {asset: effect}\n");
    write(root, "catalog.json", "synthetic catalog");
    write(
        root,
        "otohane.yaml",
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav, delivery: delivery.wav, processed: processed.wav, marker: marker.wav}\nrecording: {marker_detection: {threshold: 0.25, min_gap_frames: 1}}\nse: {labels: labels.yaml}\n",
    );
    let mut catalog = [catalog_entry("effect", &root.join("effect.wav"))];
    catalog[0].category_id = Some("foley.door".into());
    let work = Work::load(root).unwrap();
    let prepared = prepare_track(
        &work,
        "Tr1",
        PrepareOptions {
            sync_profile: Some(SHORT_SYNC_PROFILE),
            ..prepare_options(&work, Some(root.join("catalog.json")), &catalog)
        },
    )
    .unwrap();
    assert_eq!(
        prepared.snapshot.identity().to_hex(),
        "af6ebd30ae0254448462b923b3e93cdbd4a5d441d9c6883e9878101762ec91df"
    );
}

#[test]
fn overrides_marker_and_measured_processed_audio() {
    use otohane_dsp::synchronization::{ChannelLag, SyncStatus};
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
    let source = interrupted_noise();
    let write_frames = |name, frames: &[[i16; 2]]| write_frames(root, name, frames);
    write_frames("special.wav", &source);
    let processed: Vec<_> = source.iter().map(|[l, r]| [l / 2, r / 2]).collect();
    write_frames("processed.wav", &processed);
    write(root, "script1.txt", "hello\n");
    write(root, "special.txt", "【左・近・有声音囁き】\nhello\n");
    write(
        root,
        "otohane.yaml",
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks:\n  - Tr1\n  - id: Tr2\n    script: special.txt\n    audio: {edit: special.wav, processed: processed.wav, marker: marker.wav}\nscript: 'script{n}.txt'\naudio: {edit: 'voice{n}.wav', processed: processed.wav}\nrecording:\n  marker_detection: {threshold: 0.25, min_gap_frames: 1}\n",
    );
    let work = Work::load(root).unwrap();
    assert_eq!(work.tracks[1].audio.edit, root.join("special.wav"));
    let profile = || ProfileInput::from_work(&work).unwrap();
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
    let sync_profile = SHORT_SYNC_PROFILE;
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
        serde_json::to_value(evidence.report.detector_version).unwrap(),
        evidence.report.detector_version.as_str()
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

#[test]
fn explicit_null_override_clears_inherited_marker() {
    let dir = project(
        &[("voice.wav", 4800), ("marker.wav", 4800)],
        &[
            ("script", "hello"),
            (
                "otohane.yaml",
                "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks:\n - id: Tr1\n   audio: {marker: null}\n - id: Tr2\nscript: script\naudio: {edit: voice.wav, marker: marker.wav}\nrecording:\n  marker_detection: {threshold: 0.25, min_gap_frames: 1}\n",
            ),
        ],
    );
    let work = Work::load(dir.path()).unwrap();
    assert!(work.tracks[0].audio.marker.is_none());
    assert!(work.tracks[1].audio.marker.is_some());
}

#[test]
fn processed_is_allowed_per_track_after_overrides() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    for name in ["voice1.wav", "voice2.wav", "processed.wav"] {
        wav(&root.join(name), 4800);
    }
    write(root, "script", "hello");
    let base = "schema: otohane.work.v1\nwork_id: W\noutput: out\nscript: script\naudio: {edit: 'voice{n}.wav'}\n";
    let config = root.join("otohane.yaml");
    let processed = " - id: Tr1\n   audio: {processed: processed.wav}\n";
    for (tracks, expected) in [
        (" [Tr1, Tr2]\n".into(), [false, false]),
        (
            format!("\n{processed}{}", processed.replace("Tr1", "Tr2")),
            [true, true],
        ),
        (format!("\n{processed} - Tr2\n"), [true, false]),
    ] {
        fs::write(&config, format!("{base}tracks:{tracks}")).unwrap();
        let work = Work::load(root).unwrap();
        let actual: Vec<bool> = work
            .tracks
            .iter()
            .map(|t| t.audio.processed.is_some())
            .collect();
        assert_eq!(actual, expected);
    }
}

#[test]
fn explicit_delivery_mute_requires_delivery() {
    let dir = project(
        &[("voice.wav", 4800), ("center.wav", 4800)],
        &[("script", "hello")],
    );
    let root = dir.path();
    let base = SINGLE_TRACK;
    for (config, valid) in [
        (base.to_owned(), true),
        (format!("{base}recording:\n  mute: [delivery]\n"), false),
        (
            format!("{base}recording:\n  mute: [delivery]\n")
                .replace("edit: voice.wav", "edit: voice.wav, delivery: center.wav"),
            true,
        ),
    ] {
        write(root, "otohane.yaml", config);
        assert_eq!(Work::load(root).is_ok(), valid);
    }
}

#[test]
fn audio_roles_cannot_share_same_file_or_inode() {
    let dir = project(
        &[("voice.wav", 4800), ("center.wav", 4800)],
        &[("script", "hello")],
    );
    let root = dir.path();
    link_fixture(root.join("voice.wav"), root.join("alias.wav"), false);
    let base = "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks: [Tr1]\nscript: script\n";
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
