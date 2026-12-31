use std::{
    io::{self, Write},
    path::Path,
};

use otohane_dsp::{
    ncc::Workspace,
    resample::{kaiser_polyphase_100db, resample_poly},
};
use otohane_io::audio::AudioReader;

use crate::util::{dbfs, invalid};

pub(super) const LOG_VERIFIED_NCC_MIN: f64 = 0.99;
const LAG_SEARCH_SEC: f64 = 0.05;
const SILENCE_DBFS: f64 = -90.0;
const GAIN_TOLERANCE_DB: f64 = 3.0;
const BLOCK_SEC: f64 = 0.5;
const BLOCK_ACTIVE_DBFS: f64 = -60.0;
const BLOCK_RESIDUAL_MAX_DB: f64 = -9.0;

pub(super) struct Mono {
    pub sample_rate: u32,
    pub samples: Vec<f64>,
}

#[derive(Clone, Copy, Debug)]
pub(super) struct WaveformMatch {
    /// `None` means both sides are below the silence floor.
    pub ncc: Option<f64>,
    pub lag_seconds: f64,
}

fn read_mono(reader: &mut AudioReader, start: i64, frames: usize) -> io::Result<Vec<f64>> {
    let info = reader.info();
    let channels = info.channels as usize;
    let mut mono = vec![0.0; frames];
    let first = start.max(0);
    let last = (start + frames as i64).min(info.frames as i64);
    if last <= first {
        return Ok(mono);
    }
    reader.seek_frame(first as u64)?;
    let mut buffer = vec![0.0; 4096 * channels];
    let mut at = (first - start) as usize;
    let mut left = (last - first) as usize;
    while left > 0 {
        let count = reader.read_frames(&mut buffer[..left.min(4096) * channels])?;
        if count == 0 {
            return Err(invalid("聴取範囲の音声が途切れています"));
        }
        for frame in buffer[..count * channels].chunks_exact(channels) {
            mono[at] = frame.iter().sum::<f64>() / channels as f64;
            at += 1;
        }
        left -= count;
    }
    Ok(mono)
}

pub(super) fn decode_chunk(wav: &[u8]) -> io::Result<Mono> {
    let mut file = super::scratch_file()?;
    file.write_all(wav)?;
    let mut reader = AudioReader::open_file(file)?;
    let info = reader.info();
    let samples = read_mono(&mut reader, 0, info.frames as usize)?;
    if samples.is_empty() || samples.iter().any(|sample| !sample.is_finite()) {
        return Err(invalid("returned audio has no finite samples"));
    }
    Ok(Mono {
        sample_rate: info.sample_rate,
        samples,
    })
}

fn power(samples: &[f64]) -> f64 {
    samples.iter().map(|s| s * s).sum::<f64>() / samples.len().max(1) as f64
}

fn resample(samples: &[f64], from: u32, to: u32) -> io::Result<Vec<f64>> {
    if from == to {
        return Ok(samples.to_vec());
    }
    let (mut a, mut b) = (from, to);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let (up, down) = ((to / a) as usize, (from / a) as usize);
    let upsampled = f64::from(from) * up as f64;
    let filter = kaiser_polyphase_100db(
        up,
        down,
        f64::from(from.min(to)) / 2.0,
        upsampled,
        upsampled / 2.0,
    )
    .map_err(invalid)?;
    resample_poly(samples, up, down, &filter.taps).map_err(invalid)
}

fn altered_block(reference: &[f64], chunk: &[f64], gain: f64, block: usize) -> Option<usize> {
    reference
        .chunks(block)
        .zip(chunk.chunks(block))
        .position(|(expected, heard)| {
            let level = dbfs((power(expected) * gain * gain).max(power(heard)));
            let residual = expected
                .iter()
                .zip(heard)
                .map(|(a, b)| (a * gain - b).powi(2))
                .sum::<f64>()
                / expected.len() as f64;
            level > BLOCK_ACTIVE_DBFS && dbfs(residual) - level > BLOCK_RESIDUAL_MAX_DB
        })
}

pub(super) fn compare(
    reference: &Path,
    start_seconds: f64,
    chunk: &Mono,
    min_ncc: f64,
) -> io::Result<Result<WaveformMatch, String>> {
    let mut reader = AudioReader::open(reference)?;
    let rate = reader.info().sample_rate;
    let source_rate = f64::from(rate);
    let chunk_rate = f64::from(chunk.sample_rate);
    let width = chunk.samples.len();
    let pad = (LAG_SEARCH_SEC * source_rate).round() as i64;
    let start = (start_seconds * source_rate).round() as i64;
    let length = (width as f64 / chunk_rate * source_rate).ceil() as usize;
    let window = read_mono(&mut reader, start - pad, length + 2 * pad as usize)?;
    let window = resample(&window, rate, chunk.sample_rate)?;
    if window.len() < width {
        return Err(invalid("reference window is shorter than returned audio"));
    }
    let centre = (pad as f64 / source_rate * chunk_rate).round() as usize;
    let centre = centre.min(window.len() - width);
    let expected_level = dbfs(power(&window[centre..centre + width]));
    let heard_level = dbfs(power(&chunk.samples));
    if expected_level < SILENCE_DBFS && heard_level < SILENCE_DBFS {
        return Ok(Ok(WaveformMatch {
            ncc: None,
            lag_seconds: 0.0,
        }));
    }
    let Some((offset, ncc)) = Workspace::default().search(
        &mut window.as_slice(),
        &chunk.samples,
        0..window.len(),
        None,
    ) else {
        return Ok(Err("waveform correlation is not finite".into()));
    };
    if ncc < min_ncc {
        return Ok(Err(format!("ncc={ncc:.4} < {min_ncc:.4}")));
    }
    let aligned = &window[offset..offset + width];
    let gain_db = heard_level - dbfs(power(aligned));
    if gain_db.abs() > GAIN_TOLERANCE_DB {
        return Ok(Err(format!("level differs by {gain_db:.2} dB")));
    }
    let block = ((BLOCK_SEC * chunk_rate) as usize).max(1);
    let gain = 10_f64.powf(gain_db / 20.0);
    if let Some(index) = altered_block(aligned, &chunk.samples, gain, block) {
        return Ok(Err(format!(
            "audio differs near {:.1}s",
            start_seconds + index as f64 * BLOCK_SEC
        )));
    }
    Ok(Ok(WaveformMatch {
        ncc: Some(ncc),
        lag_seconds: offset as f64 / chunk_rate - pad as f64 / source_rate,
    }))
}
