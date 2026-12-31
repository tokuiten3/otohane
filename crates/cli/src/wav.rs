use std::{io, path::Path};

use otohane_io::audio::{with_verified_audio, AudioInfo, AudioReader};
use otohane_plan::snapshot::ContentHash;

use crate::util::invalid;

const SF_FORMAT_SUBMASK: i32 = 0xffff;
const SF_FORMAT_PCM_16: i32 = 0x0002;
const SF_FORMAT_PCM_24: i32 = 0x0003;

pub(crate) fn with_pcm_wav<T>(
    audio: &Path,
    sha: ContentHash,
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    with_verified_audio(audio, sha, |reader| {
        if !matches!(
            reader.info().format & SF_FORMAT_SUBMASK,
            SF_FORMAT_PCM_16 | SF_FORMAT_PCM_24
        ) {
            return Err(invalid("切る音は PCM 16 bit か 24 bit の WAV であること"));
        }
        read(reader)
    })
}

pub(crate) fn seek_range(reader: &mut AudioReader, range: [i64; 2]) -> io::Result<i64> {
    let [start, end] = range;
    let AudioInfo { frames, .. } = reader.info();
    if start < 0 || start >= end || end as u64 > frames {
        return Err(invalid(format!(
            "範囲 {start}:{end} が音声のフレーム範囲 [0, {frames}) を超えています"
        )));
    }
    reader.seek_frame(start as u64)?;
    Ok(end - start)
}

pub(crate) fn read_exact_frames(reader: &mut AudioReader, samples: &mut [f64]) -> io::Result<()> {
    if reader.read_frames(samples)? != samples.len() / reader.info().channels as usize {
        return Err(invalid("切る音が途中で終わりました"));
    }
    Ok(())
}
