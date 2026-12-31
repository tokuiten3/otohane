use std::io;

use otohane_io::audio::{AudioInfo, AudioReader};

use crate::util::invalid;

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
