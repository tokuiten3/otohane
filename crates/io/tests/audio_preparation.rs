#![cfg(test)]

#[path = "support/lock.rs"]
pub mod lock;
#[path = "support/wave.rs"]
pub mod wave;
use otohane_io::{
    snapshot::{
        hash_path, preparation_io_stats, reset_preparation_io_stats, ProfileInput,
        VerifiedAudioRegistry,
    },
    work::{PreparationContext, PrepareOptions, Work},
};
use otohane_plan::snapshot::ContentHash;
use std::{fs, sync::Barrier, thread};

use lock::test_lock;

use wave::{pcm, Container};
fn fixture_audio(path: &std::path::Path, container: Container, bits: u16) {
    fs::write(
        path,
        pcm(container, 48_000, 2, bits, 4_800, |frame, channel| {
            ((frame * 1_923 + channel * 17_171) % 400_000) as i32 - 200_000
        }),
    )
    .unwrap();
}

fn fixture() -> (
    tempfile::TempDir,
    Work,
    ProfileInput,
    PrepareOptions<'static>,
) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    fixture_audio(&root.join("voice1.wav"), Container::Riff, 24);
    fs::write(root.join("script1.txt"), "hello\n").unwrap();
    fs::write(root.join("profile.json"), b"{}").unwrap();
    fs::write(
        root.join("otohane.yaml"),
        "work_id: W\noutput: out\ntracks: [Tr1]\nscript: 'script{n}.txt'\naudio: {edit: 'voice{n}.wav'}\n",
    )
    .unwrap();
    let work = Work::load(root).unwrap();
    let profile = ProfileInput {
        id: "p".into(),
        version: "v1".into(),
        path: root.join("profile.json"),
    };
    let options = PrepareOptions {
        clock_id: 7,
        profile: profile.clone(),
        catalog_path: None,
        catalog: &[],
        sync_profile: None,
    };
    (temp, work, profile, options)
}

#[test]
fn streamed_pcm_matches_decoder_and_rejects_replacement() {
    use otohane_io::audio::{read_verified_pcm24, Pcm24File};
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("bus.wav");
    let old = temp.path().join("old.wav");
    let bytes = pcm(Container::Riff, 48000, 2, 24, 131081, |i, ch| {
        [0, 8388607, -8388608, -1, 1][(i + ch) % 5]
    });
    fs::write(&path, &bytes).unwrap();
    let hash = hash_path(&path).unwrap();
    let decoded = read_verified_pcm24(&path, hash).unwrap();
    let mut blocks = 0;
    let file = Pcm24File::scan(&path, hash, |info, start, data| {
        assert_eq!(info, decoded.info);
        assert_eq!(data, &decoded.samples[start * 2..start * 2 + data.len()]);
        blocks += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(blocks, 2);
    assert_eq!(
        file.read(131070..131081).unwrap(),
        decoded.samples[262140..]
    );
    assert!(file.read(0..131082).is_err());
    assert!(Pcm24File::scan(&path, hash, |_, start, _| {
        if start == 0 {
            fs::rename(&path, &old)?;
            fs::write(&path, &bytes)?;
        }
        Ok(())
    })
    .is_err());
    assert!(file.read(0..1).is_err());
    let mut corrupt = bytes;
    *corrupt.last_mut().unwrap() ^= 1;
    fs::write(&path, corrupt).unwrap();
    assert!(Pcm24File::scan(&path, hash, |_, _, _| Ok(())).is_err());
}

#[test]
fn pcm24_preparation_hashes_once_without_full_decode_and_reuse_rechecks_source() {
    let _guard = test_lock();
    let (temp, work, profile, options) = fixture();
    let root = temp.path();
    let context = PreparationContext::new(None);
    reset_preparation_io_stats();
    let prepared = work
        .prepare_track_with_context("Tr1", options, &context)
        .unwrap();
    let stats = preparation_io_stats();
    let bytes = fs::metadata(root.join("voice1.wav")).unwrap().len();
    assert_eq!(stats.hash_calls, 1, "PCM24 fast path: {stats:?}");
    assert_eq!(stats.hash_bytes, bytes);
    assert_eq!(stats.decoded_frames, 0, "PCM24 fast path: {stats:?}");
    assert_eq!(
        prepared.snapshot.source_binding().sha256(),
        hash_path(&root.join("voice1.wav")).unwrap().to_hex()
    );
    prepared
        .verify_reusable_inputs(&work, &work.tracks[0], &profile, None)
        .unwrap();
    context
        .verify_track_audio(&work.tracks[0], &prepared.snapshot)
        .unwrap();

    let original = fs::read(root.join("voice1.wav")).unwrap();
    let mut changed = original.clone();
    changed[44] ^= 1;
    fs::write(root.join("voice1.wav"), changed).unwrap();
    assert!(context
        .verify_track_audio(&work.tracks[0], &prepared.snapshot)
        .is_err());
    fs::write(root.join("voice1.wav"), original).unwrap();
    context
        .verify_track_audio(&work.tracks[0], &prepared.snapshot)
        .unwrap();
    let fresh = PreparationContext::new(None);
    fresh
        .verify_track_audio(&work.tracks[0], &prepared.snapshot)
        .unwrap();
}

#[test]
fn rf64_pcm24_and_riff_pcm16_report_format_specific_io() {
    let _guard = test_lock();
    for (container, bits, hashes, decoded) in
        [(Container::Rf64, 24, 1, 0), (Container::Riff, 16, 2, 4_800)]
    {
        let (temp, work, _, options) = fixture();
        let path = temp.path().join("voice1.wav");
        fixture_audio(&path, container, bits);
        reset_preparation_io_stats();
        let track = work
            .prepare_track_with_context("Tr1", options, &PreparationContext::new(None))
            .unwrap();
        let stats = preparation_io_stats();
        assert_eq!(stats.hash_calls, hashes);
        assert_eq!(
            stats.hash_bytes,
            fs::metadata(&path).unwrap().len() * hashes
        );
        assert_eq!(stats.decoded_frames, decoded);
        assert_eq!(
            track.snapshot.source_binding().sha256(),
            hash_path(&path).unwrap().to_hex()
        );
    }
}

#[test]
fn concurrent_verification_checks_each_callers_expected_sha() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("source.wav");
    fixture_audio(&path, Container::Riff, 24);
    let correct = hash_path(&path).unwrap();
    let wrong = ContentHash::from([0; 32]);
    for (first, second) in [(correct, wrong), (wrong, correct)] {
        let registry = VerifiedAudioRegistry::default();
        let start = Barrier::new(2);
        let check = |expected| {
            start.wait();
            let result = registry.verify(&path, expected);
            if expected == correct {
                assert_eq!(result.unwrap().sha256, correct);
            } else {
                assert_eq!(
                    result.unwrap_err().to_string(),
                    "audio differs from the recorded SHA-256"
                );
            }
        };
        thread::scope(|scope| {
            scope.spawn(|| check(first));
            check(second);
        });
    }
}
