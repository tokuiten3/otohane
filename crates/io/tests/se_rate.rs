#![cfg(test)]

#[path = "support/wave.rs"]
pub mod wave;
use otohane_dsp::resample;
use otohane_io::{audio::read_verified_pcm24, se_rate};
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{fs, path::Path};

#[test]
fn cal27_filter_preserves_phase_and_rejects_stopband_tone() {
    let design = se_rate::design(44_100, 48_000).unwrap();
    assert_eq!((design.up, design.down), (160, 147));
    assert_eq!((design.pass_hz, design.stop_hz), (20_000.0, 22_050.0));
    assert_eq!(design.taps.len() % 2, 1);
    let mut impulse = vec![0.0; 223];
    impulse[147] = 1.0;
    let converted =
        resample::resample_poly(&impulse, design.up, design.down, &design.taps).unwrap();
    assert_eq!(converted.len(), 243);
    let (peak_frame, _) = converted
        .iter()
        .enumerate()
        .max_by(|(_, a), (_, b)| a.abs().total_cmp(&b.abs()))
        .unwrap();
    assert_eq!(peak_frame, 160);

    let downsample = se_rate::design(96_000, 48_000).unwrap();
    let tone: Vec<_> = (0..8192)
        .map(|i| (std::f64::consts::TAU * f64::from(i) * 30_000.0 / 96_000.0).sin())
        .collect();
    let converted =
        resample::resample_poly(&tone, downsample.up, downsample.down, &downsample.taps).unwrap();
    let peak = converted[512..converted.len() - 512]
        .iter()
        .map(|x| x.abs())
        .fold(0.0_f64, f64::max);
    assert!(peak <= 1e-5);
}

fn write_float_wav(path: &Path, samples: &[f32]) -> String {
    let wav = wave::float_wave(44_100, 2, samples, true);
    fs::write(path, &wav).unwrap();
    format!("{:x}", Sha256::digest(&wav))
}

#[test]
fn src_rejects_nonfinite_source_before_publication() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let source = temp.path().join("source.wav");
    let finite = [0.25, -0.5, 0.0, 0.0, -0.125, 0.0625, 0.0, 0.0];
    let sha = write_float_wav(&source, &finite);
    let root = temp.path().join("finite");
    let converted = se_rate::timeline_rate_media_native(&source, &sha, 48_000, &root).unwrap();
    assert!(converted.record_path.is_file());
    let output = read_verified_pcm24(
        &converted.path,
        ContentHash::parse_hex(&converted.content_sha256).unwrap(),
    )
    .unwrap();
    assert_eq!(
        (
            output.info.sample_rate,
            output.info.channels,
            output.info.frames
        ),
        (48_000, 2, 5)
    );
    const BASELINE_CODES: [i32; 10] = [
        2047527, -4023263, 305587, -566220, -1215122, 989062, -117759, -272835, 10344, 263601,
    ];
    assert_eq!(
        output.samples,
        BASELINE_CODES.map(|code| f64::from(code) / 8_388_608.0)
    );
    for (name, nonfinite) in [
        ("nan", f32::NAN),
        ("inf", f32::INFINITY),
        ("neg-inf", f32::NEG_INFINITY),
    ] {
        let mut samples = finite;
        samples[0] = nonfinite;
        let sha = write_float_wav(&source, &samples);
        let root = temp.path().join(name);
        let error = se_rate::timeline_rate_media_native(&source, &sha, 48_000, &root)
            .expect_err("non-finite source must be rejected");
        assert_eq!(error.to_string(), "audio contains non-finite samples");
        if root.exists() {
            for key_dir in fs::read_dir(&root).unwrap() {
                assert!(fs::read_dir(key_dir.unwrap().path())
                    .unwrap()
                    .next()
                    .is_none());
            }
        }
    }
}

#[test]
fn se_rate_cache_recovers_missing_media_without_overwriting_record() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let source = temp.path().join("source.wav");
    let sha = write_float_wav(&source, &[0.25, -0.5, 0.0, 0.0, -0.125, 0.0625, 0.0, 0.0]);
    let root = temp.path().join("cache");
    let original = se_rate::timeline_rate_media_native(&source, &sha, 48_000, &root).unwrap();
    let record_bytes = fs::read(&original.record_path).unwrap();
    let record: serde_json::Value = serde_json::from_slice(&record_bytes).unwrap();
    let media = fs::read(&original.path).unwrap();
    let media_hash = format!("{:x}", Sha256::digest(&media));
    assert_eq!(original.content_sha256, media_hash);
    assert_eq!(
        record["output"]["content_sha256"].as_str(),
        Some(media_hash.as_str())
    );
    assert_eq!(record["output"]["size"].as_u64(), Some(media.len() as u64));

    let other_dir = temp.path().join("other");
    fs::create_dir(&other_dir).unwrap();
    let other = other_dir.join("source.wav");
    fs::write(&other, fs::read(&source).unwrap()).unwrap();
    let warm = se_rate::timeline_rate_media_native(&other, &sha, 48_000, &root).unwrap();
    assert_eq!(warm, original);

    let mut corrupt = record;
    corrupt["key_fields"]["target_rate"] = serde_json::json!(44_100);
    fs::write(&original.record_path, serde_json::to_vec(&corrupt).unwrap()).unwrap();
    assert!(se_rate::timeline_rate_media_native(&other, &sha, 48_000, &root).is_err());
    fs::write(&original.record_path, &record_bytes).unwrap();

    fs::remove_file(&original.path).unwrap();
    let recovered = se_rate::timeline_rate_media_native(&other, &sha, 48_000, &root).unwrap();
    assert_eq!(recovered, original);
    assert_eq!(
        format!("{:x}", Sha256::digest(fs::read(&recovered.path).unwrap())),
        media_hash
    );
    assert_eq!(fs::read(&recovered.record_path).unwrap(), record_bytes);
}
