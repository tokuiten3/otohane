use crate::types::qc_support::write_pcm16;

use otohane_io::{
    audio::{with_verified_audio, AudioReader},
    snapshot::hash_path,
};

use super::{read_source, Reduced};
use otohane_dsp::ncc::Signal;

#[test]
fn long_recording_cache_bounds_and_backward_seek() {
    let frames = 130 * 60 * 48000;
    let mut source = Reduced::new(frames, |r, out| {
        out.extend(r.map(|i| (i % 101) as f64));
        Ok(())
    });
    let total = source.sample_count();
    let first = source.read(0..4000).unwrap().to_vec();
    for start in [super::CACHE - 100, total - 4000, 0] {
        let block = source.read(start..start + 4000).unwrap();
        if start == 0 {
            assert_eq!(block, first);
        }
        assert!(source.data.capacity() <= super::CACHE);
    }
}

#[test]
fn streaming_source_decimation_matches_whole_file_bits_across_chunk_edges() {
    const BLOCK: usize = 6 * 16_384;
    const FRAMES: usize = 2 * BLOCK + 31;
    let directory = tempfile::tempdir().unwrap();
    for channels in [1, 2] {
        let path = directory.path().join(format!("source-{channels}.wav"));
        let mut samples: Vec<_> = (0..FRAMES)
            .flat_map(|frame| {
                let left = ((frame * 173 + 79) % 65_521) as i32 - 32_760;
                let right = ((frame * 283 + 71) % 65_519) as i32 - 32_759;
                [left as i16, right as i16].into_iter().take(channels)
            })
            .collect();
        for frame in [0, BLOCK - 1, BLOCK, 2 * BLOCK - 1, 2 * BLOCK, FRAMES - 1] {
            samples[frame * channels] = 32_767;
        }
        write_pcm16(&path, &samples, channels as u16);
        let whole: Vec<f64> = samples
            .chunks_exact(channels)
            .map(|frame| {
                let pcm = |sample: i16| f32::from(sample) / 32_768.0;
                f64::from(frame.iter().map(|&sample| pcm(sample)).sum::<f32>() / channels as f32)
            })
            .collect();
        let expected = otohane_dsp::resample::resample_mono8(&whole);
        let actual = with_verified_audio(
            &path,
            hash_path(&path).unwrap(),
            |reader: &mut AudioReader| {
                let mut reduced =
                    Reduced::new(FRAMES, |r, out| read_source(reader, channels, r, out));
                Ok(reduced.read(0..FRAMES.div_ceil(6)).unwrap().to_vec())
            },
        )
        .unwrap();
        assert_eq!(actual.len(), FRAMES.div_ceil(6));
        assert_eq!(actual.len(), expected.len());
        for (index, (&streamed, &whole)) in actual.iter().zip(&expected).enumerate() {
            assert_eq!(
                streamed.to_bits(),
                whole.to_bits(),
                "{channels}ch output frame {index}"
            );
        }
        println!(
            "{channels}ch: {FRAMES} source frames, {} bit-identical 8 kHz frames",
            actual.len()
        );
    }
}
