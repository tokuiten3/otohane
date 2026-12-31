#![cfg(test)]

mod support;

use otohane_io::{
    audio::Pcm24File,
    se_rate::{timeline_rate_media, RateConvertedMedia},
    snapshot::hash_path,
};
use otohane_plan::{snapshot::ContentHash, time::SampleRate};
use std::{fs, io, path::Path};
use support::wave;

fn write_float_wav(path: &Path, samples: &[f32]) -> ContentHash {
    let wav = wave::float_wave(44_100, 2, samples, true);
    fs::write(path, &wav).unwrap();
    hash_path(path).unwrap()
}

fn convert(source: &Path, sha: ContentHash, root: &Path) -> io::Result<RateConvertedMedia> {
    let target = SampleRate::new(48_000).map_err(io::Error::other)?;
    timeline_rate_media(source, sha, target, root)
}

#[test]
fn src_rejects_nonfinite_source_before_publication() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let source = temp.path().join("source.wav");
    let finite = [0.25, -0.5, 0.0, 0.0, -0.125, 0.0625, 0.0, 0.0];
    let sha = write_float_wav(&source, &finite);
    let root = temp.path().join("finite");
    let converted = convert(&source, sha, &root).unwrap();
    let output = Pcm24File::open(&converted.path, converted.record.output.content_sha256).unwrap();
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
        output.read(0..output.info.frames as usize).unwrap(),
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
        let error = convert(&source, sha, &root)
            .err()
            .expect("non-finite source must be rejected");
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
fn converting_the_same_content_again_reuses_the_first_media_and_record() {
    let temp = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let source = temp.path().join("source.wav");
    let sha = write_float_wav(&source, &[0.25, -0.5, 0.0, 0.0, -0.125, 0.0625, 0.0, 0.0]);
    let root = temp.path().join("converted");
    let original = convert(&source, sha, &root).unwrap();
    let media = fs::read(&original.path).unwrap();
    let record = serde_json::to_value(&original.record).unwrap();
    assert_eq!(
        original.record.output.content_sha256,
        hash_path(&original.path).unwrap()
    );
    assert_eq!(record["output"]["size"].as_u64(), Some(media.len() as u64));
    assert_eq!(record["output"]["frame_count"], 5);
    assert_eq!(record["origin"]["path"].as_str(), source.to_str());

    let other_dir = temp.path().join("other");
    fs::create_dir(&other_dir).unwrap();
    let other = other_dir.join("source.wav");
    fs::write(&other, fs::read(&source).unwrap()).unwrap();
    let repeated = convert(&other, sha, &root).unwrap();
    assert_eq!(repeated.path, original.path);
    assert_eq!(serde_json::to_value(&repeated.record).unwrap(), record);
    assert_eq!(fs::read(&repeated.path).unwrap(), media);
}
