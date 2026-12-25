pub const SEAM_LEVEL_SECONDS: f64 = 0.02;
pub const SEAM_FLOOR_SECONDS: f64 = 5.0;
pub const SEAM_FLOOR_WINDOW_SECONDS: f64 = 0.02;
pub const SEAM_FLOOR_QUANTILE: f64 = 0.05;
pub const SEAM_FLOOR_MIN_WINDOWS: usize = 25;
pub const SEAM_ACTIVE_MARGIN_DB: f64 = 15.0;
pub const SEAM_LEVEL_STEP_DB: f64 = 24.0;
pub const SEAM_FLOOR_STEP_DB: f64 = 30.0;
pub const JOIN_CENTER_WINDOW_SECONDS: f64 = 0.01;
pub const JOIN_SIDE_WINDOW_SECONDS: f64 = 0.03;
pub const JOIN_SOUNDING_MARGIN_DB: f64 = 10.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SeamLevels {
    pub level_before_db: Option<f64>,
    pub level_after_db: Option<f64>,
    pub floor_before_db: Option<f64>,
    pub floor_after_db: Option<f64>,
}

impl SeamLevels {
    pub fn level_step_db(self) -> Option<f64> {
        let before = self.level_before_db?;
        let after = self.level_after_db?;
        if before > self.floor_before_db? + SEAM_ACTIVE_MARGIN_DB
            && after > self.floor_after_db? + SEAM_ACTIVE_MARGIN_DB
        {
            return Some(round1(after - before));
        }
        None
    }

    pub fn floor_step_db(self) -> Option<f64> {
        Some(round1(self.floor_after_db? - self.floor_before_db?))
    }
}

fn round1(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}

fn rms_db(samples: &[f64]) -> Result<Option<f64>, &'static str> {
    rms_db_for(samples.iter(), samples.len())
}

fn rms_db_for<'a>(
    samples: impl Iterator<Item = &'a f64>,
    count: usize,
) -> Result<Option<f64>, &'static str> {
    if count == 0 {
        return Ok(None);
    }
    let energy = samples.map(|x| x * x).sum::<f64>() / count as f64;
    if !energy.is_finite() {
        return Err("nonfinite seam energy");
    }
    Ok((energy > 0.0).then(|| 10.0 * energy.log10()))
}

pub fn window_levels(samples: &[f64], window: usize) -> Result<Vec<f64>, &'static str> {
    samples
        .chunks_exact(window)
        .map(rms_db)
        .filter_map(Result::transpose)
        .collect()
}

fn floor_db(samples: &[f64], window: usize) -> Result<Option<f64>, &'static str> {
    let mut levels = window_levels(samples, window)?;
    Ok(if levels.len() >= SEAM_FLOOR_MIN_WINDOWS {
        quantile(&mut levels, SEAM_FLOOR_QUANTILE)
    } else {
        None
    })
}

pub fn quantile(levels: &mut [f64], q: f64) -> Option<f64> {
    if levels.is_empty() {
        return None;
    }
    levels.sort_by(f64::total_cmp);
    let pos = q * (levels.len() - 1) as f64;
    let (lo, hi) = (pos.floor() as usize, pos.ceil() as usize);
    Some(levels[lo] + (levels[hi] - levels[lo]) * (pos - lo as f64))
}

pub fn join_attenuation(
    out: &[f64],
    reference: &[f64],
    center: usize,
    zone: (usize, usize),
    rate: f64,
    floor: Option<f64>,
) -> Option<f64> {
    if !rate.is_finite() || rate <= 0.0 {
        return None;
    }
    let half = ((JOIN_CENTER_WINDOW_SECONDS * rate) / 2.0).round() as usize;
    let side = (JOIN_SIDE_WINDOW_SECONDS * rate).round() as usize;
    let (start, end) = zone;
    if start > center || center > end {
        return None;
    }
    let left = start.checked_sub(side)?..start;
    let right = end..end.checked_add(side)?;
    let center_window = center.checked_sub(half)?..center.checked_add(half)?;
    let out_left = out.get(left.clone())?;
    let out_right = out.get(right.clone())?;
    let floor = floor?;
    if !(rms_db(out_left).ok()?? > floor + JOIN_SOUNDING_MARGIN_DB
        && rms_db(out_right).ok()?? > floor + JOIN_SOUNDING_MARGIN_DB)
    {
        return None;
    }
    let joined_rms = |left: &[f64], right: &[f64]| {
        rms_db_for(left.iter().chain(right), left.len() + right.len())
            .ok()
            .flatten()
    };
    let gain =
        joined_rms(out_left, out_right)? - joined_rms(reference.get(left)?, reference.get(right)?)?;
    let reference = rms_db(reference.get(center_window.clone())?).ok()??;
    let output = rms_db(out.get(center_window)?).ok()?.unwrap_or(-200.0);
    Some(round1(reference + gain - output))
}

pub fn measure(before: &[f64], after: &[f64], rate: f64) -> Option<SeamLevels> {
    let w = (rate * SEAM_LEVEL_SECONDS).round() as usize;
    let fw = (rate * SEAM_FLOOR_WINDOW_SECONDS).round() as usize;
    if w == 0 || fw == 0 || !rate.is_finite() {
        return None;
    }
    Some(SeamLevels {
        level_before_db: before
            .len()
            .checked_sub(w)
            .map(|start| rms_db(&before[start..]))
            .transpose()
            .ok()?
            .flatten(),
        level_after_db: after.get(..w).map(rms_db).transpose().ok()?.flatten(),
        floor_before_db: floor_db(&before[before.len() % fw..], fw).ok()?,
        floor_after_db: floor_db(after, fw).ok()?,
    })
}
