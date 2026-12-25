use std::io;

use otohane_io::audio::AudioReader;

use crate::commands::wav::{read_exact_frames, seek_range};

// Four confirmed performance cuts peaked above −38 dBFS. The 12 dB margin matches the silence detector.
const NON_QUIET_PEAK_DBFS: f64 = -38.0;
const NON_QUIET_FLOOR_EXCESS_DB: f64 = 12.0;

pub(super) struct Levels {
    pub(super) peak_dbfs: [f64; 2],
    pub(super) rms_dbfs: f64,
    pub(super) max_window_dbfs: f64,
    pub(super) floor_excess_db: Option<f64>,
}

impl Levels {
    pub(super) fn peak(&self) -> f64 {
        self.peak_dbfs[0].max(self.peak_dbfs[1])
    }

    pub(super) fn non_quiet(&self) -> bool {
        self.peak() > NON_QUIET_PEAK_DBFS || self.exceeds_floor()
    }

    pub(super) fn exceeds_floor(&self) -> bool {
        self.floor_excess_db
            .is_some_and(|excess| excess > NON_QUIET_FLOOR_EXCESS_DB)
    }
}

pub(super) fn measure(
    reader: &mut AudioReader,
    range: [i64; 2],
    applied_gain_db: f64,
    quiet_floor_dbfs: Option<f64>,
) -> io::Result<Levels> {
    let levels = measure_power(reader, range)?;
    Ok(apply_gain_and_floor(
        &levels,
        applied_gain_db,
        quiet_floor_dbfs,
    ))
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Power {
    peak_power: [f64; 2],
    rms_power: f64,
    max_window_power: f64,
}

pub(super) fn apply_gain_and_floor(
    levels: &Power,
    applied_gain_db: f64,
    quiet_floor_dbfs: Option<f64>,
) -> Levels {
    let dbfs = |power: f64| (10.0 * power.log10() + applied_gain_db).max(-200.0);
    let max_window_dbfs = dbfs(levels.max_window_power);
    Levels {
        peak_dbfs: levels.peak_power.map(dbfs),
        rms_dbfs: dbfs(levels.rms_power),
        max_window_dbfs,
        floor_excess_db: quiet_floor_dbfs
            .map(|floor| max_window_dbfs - (floor + applied_gain_db).max(-200.0)),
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
    let mut total = [0.0; 2];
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
                total[channel] += power[channel];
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
        rms_power: total[0].max(total[1]) / frames as f64,
        max_window_power: max_window / window_frames as f64,
    })
}
