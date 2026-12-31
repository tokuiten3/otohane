use std::io;

use otohane_dsp::silence::DIGITAL_SILENCE_DBFS;
use otohane_io::audio::AudioReader;

use crate::wav::{read_exact_frames, seek_range};

const NON_QUIET_PEAK_DBFS: f64 = -38.0;
const NON_QUIET_FLOOR_EXCESS_DB: f64 = 12.0;

#[derive(Debug, Clone, Copy)]
pub(super) struct Power {
    peak_power: [f64; 2],
    max_window_power: f64,
}

impl Power {
    pub(super) fn exceeds_floor(&self, gain_db: f64, floor_dbfs: f64) -> bool {
        let window = (10.0 * self.max_window_power.log10() + gain_db).max(DIGITAL_SILENCE_DBFS);
        let floor = (floor_dbfs + gain_db).max(DIGITAL_SILENCE_DBFS);
        window - floor > NON_QUIET_FLOOR_EXCESS_DB
    }

    pub(super) fn non_quiet(&self, gain_db: f64, floor_dbfs: f64) -> bool {
        let [left, right] = self
            .peak_power
            .map(|power| (10.0 * power.log10() + gain_db).max(DIGITAL_SILENCE_DBFS));
        left.max(right) > NON_QUIET_PEAK_DBFS || self.exceeds_floor(gain_db, floor_dbfs)
    }
}

pub(super) fn measure_power(reader: &mut AudioReader, range: [i64; 2]) -> io::Result<Power> {
    let info = reader.info();
    let frames = seek_range(reader, range)? as usize;
    let channels = info.channels as usize;
    let window_frames = frames.min((info.sample_rate as usize / 5).max(1));
    let mut window = vec![[0.0; 2]; window_frames];
    let mut position = 0;
    let mut peak: [f64; 2] = [0.0; 2];
    let mut window_sum: [f64; 2] = [0.0; 2];
    let mut max_window: f64 = 0.0;
    let mut samples = vec![0.0; 4096 * channels];
    while position < frames {
        let count = (frames - position).min(4096);
        let block = &mut samples[..count * channels];
        read_exact_frames(reader, block)?;
        for frame in block.chunks_exact(channels) {
            let power = [
                frame[0] * frame[0],
                frame[channels - 1] * frame[channels - 1],
            ];
            let oldest = &mut window[position % window_frames];
            for channel in 0..2 {
                peak[channel] = peak[channel].max(power[channel]);
                window_sum[channel] += power[channel] - oldest[channel];
            }
            *oldest = power;
            position += 1;
            if position >= window_frames {
                max_window = max_window.max(window_sum[0].max(window_sum[1]));
            }
        }
    }
    Ok(Power {
        peak_power: peak,
        max_window_power: max_window / window_frames as f64,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn non_quiet_thresholds_are_strict_and_clamp_the_floor_after_gain() {
        for (peak, window, gain, floor, excess, non_quiet) in [
            (-38.0, -50.0, 0.0, -62.0, false, false),
            (-38.0, -50.0, 0.1, -62.0, false, true),
            (-40.0, -50.0, 0.0, -62.1, true, true),
            (-180.0, -188.0, 0.0, -210.0, false, false),
            (-180.0, -188.0, 1.0, -210.0, true, true),
        ] {
            let power = Power {
                peak_power: [0.0, 10f64.powf(peak / 10.0)],
                max_window_power: 10f64.powf(window / 10.0),
            };
            assert_eq!(power.exceeds_floor(gain, floor), excess);
            assert_eq!(power.non_quiet(gain, floor), non_quiet);
        }
    }
}
