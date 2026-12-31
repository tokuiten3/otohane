use super::super::wav::{scan_soundcraft_wav, WavReadback};
use super::SoundcraftError;
use otohane_dsp::loudness::{energy_to_lufs, LoudnessMeter};
use std::{io, path::Path};

#[derive(Default)]
struct Stereo {
    left: f64,
    right: f64,
    cross: f64,
}

impl Stereo {
    fn consume(&mut self, pcm: &[f64]) {
        for frame in pcm.as_chunks::<2>().0 {
            self.left += frame[0] * frame[0];
            self.right += frame[1] * frame[1];
            self.cross += frame[0] * frame[1];
        }
    }

    fn correlation(&self) -> Option<f64> {
        let norm = (self.left * self.right).sqrt();
        (norm > 0.).then(|| (self.cross / norm).clamp(-1., 1.))
    }
}

fn range(energies: impl Iterator<Item = f64>) -> Option<f64> {
    let mut gated: Vec<_> = energies.filter(|&e| energy_to_lufs(e) >= -70.).collect();
    if gated.is_empty() {
        return None;
    }
    let relative = gated.iter().sum::<f64>() / gated.len() as f64 * 0.01;
    gated.retain(|&e| e >= relative);
    gated.sort_by(f64::total_cmp);
    let percentile = |p: f64| gated[((gated.len() - 1) as f64 * p).round() as usize];
    Some(10. * (percentile(0.95) / percentile(0.10)).log10())
}

pub(super) struct MeteredWav {
    pub wav: WavReadback,
    pub lra_lu: Option<f64>,
    pub correlation: Option<f64>,
}
pub(super) fn read(path: &Path, frames: i64) -> Result<MeteredWav, SoundcraftError> {
    let mut meter =
        LoudnessMeter::with_window(&[1., 1.], 48_000, 3000).map_err(io::Error::other)?;
    let mut stereo = Stereo::default();
    let mut pcm = Vec::with_capacity(8192);
    let wav = scan_soundcraft_wav(path, frames, |chunk| {
        pcm.clear();
        pcm.extend(
            chunk
                .as_chunks::<3>()
                .0
                .iter()
                .map(|s| f64::from(i32::from_le_bytes([0, s[0], s[1], s[2]])) / 2147483648.),
        );
        stereo.consume(&pcm);
        meter.consume(&pcm).map_err(io::Error::other)?;
        Ok(())
    })?;
    let short = meter.finish().map_err(io::Error::other)?;
    Ok(MeteredWav {
        wav,
        lra_lu: range(short.blocks.iter().step_by(10).map(|b| b.weighted_energy)),
        correlation: stereo.correlation(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gated_range_and_stereo_polarity() {
        assert_eq!(range([0., 1e-6, 0.01, 0.1].into_iter()), Some(10.));
        assert_eq!(range([0.].into_iter()), None);
        for polarity in [-1., 1.] {
            let mut stereo = Stereo::default();
            assert_eq!(stereo.correlation(), None);
            stereo.consume(&[1., polarity, -1., -polarity]);
            assert_eq!(stereo.correlation(), Some(polarity));
        }
    }
}
