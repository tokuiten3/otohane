use super::{invalid, Asset, SampleRate};
use otohane_audio::output::wav::float_wave_header;
use otohane_io::{audio::with_verified_audio, snapshot::hash_path};
use otohane_plan::snapshot::ContentHash;
use std::{
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

pub(super) const METHOD: &str = "soundcraft-dual-panner-v1";

pub(super) fn output_channels(channels: u32, pan: f64) -> u32 {
    if pan == 0.0 {
        channels
    } else {
        2
    }
}
pub(super) fn asset_key(id: &str, pan: f64) -> String {
    if pan == 0.0 {
        id.to_owned()
    } else {
        format!("{id}:pan:{:016x}", pan.to_bits())
    }
}

pub(super) fn bake(
    asset: &Asset,
    path: &Path,
    hash: ContentHash,
    rate: SampleRate,
    pan: f64,
    directory: &Path,
) -> io::Result<(PathBuf, ContentHash)> {
    let name = format!(
        "{METHOD}-{}-{}-{}-{:016x}.wav",
        asset.sha256.to_hex(),
        rate.hz(),
        asset.channels,
        pan.to_bits()
    );
    let output = directory.join(name);
    if !output.exists() {
        let mut stage = tempfile::NamedTempFile::new_in(directory)?;
        with_verified_audio(path, hash, |reader| {
            let info = reader.info();
            let count = info.channels as usize;
            if info.channels != asset.channels
                || !matches!(count, 1 | 2)
                || info.sample_rate != rate.hz()
            {
                return Err(invalid("pan input geometry differs from asset"));
            }
            let mut wav = BufWriter::new(stage.as_file_mut());
            wav.write_all(&float_wave_header(
                2,
                rate.hz(),
                i64::try_from(info.frames).map_err(invalid)?,
            )?)?;
            let p = pan as f32;
            let theta = (p + 1.0) * std::f32::consts::FRAC_PI_4;
            let exponent = 3.0 / 3.010_3;
            let gains = if count == 1 {
                [
                    [
                        theta.cos().max(0.0).powf(exponent),
                        theta.sin().max(0.0).powf(exponent),
                    ],
                    [0.0, 0.0],
                ]
            } else {
                let x = (2.0 * p - 1.0).max(-1.0);
                let y = (2.0 * p + 1.0).min(1.0);
                [x, y].map(|v| [(1.0 - v).min(1.0), (1.0 + v).min(1.0)])
            };
            let mut buffer = vec![0.0; 8192 * count];
            let mut written = 0;
            loop {
                let frames = reader.read_frames(&mut buffer)?;
                if frames == 0 {
                    break;
                }
                written += frames as u64;
                for frame in buffer[..frames * count].chunks_exact(count) {
                    let a = frame[0] as f32;
                    let b = frame.get(1).copied().unwrap_or(0.0) as f32;
                    for ear in 0..2 {
                        wav.write_all(&(a * gains[0][ear] + b * gains[1][ear]).to_le_bytes())?;
                    }
                }
            }
            if written != info.frames {
                return Err(invalid("incomplete pan input"));
            }
            wav.flush()
        })?;
        stage.persist(&output)?;
    }
    let digest = hash_path(&output)?;
    Ok((output, digest))
}
