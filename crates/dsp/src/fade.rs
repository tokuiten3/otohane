#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FadeLaw {
    Linear,
    EqualPower,
}

pub fn envelope(
    frame_count: usize,
    fade_in: usize,
    fade_out: usize,
    offset: usize,
    count: usize,
    law: FadeLaw,
) -> Result<Vec<f64>, &'static str> {
    let end = offset
        .checked_add(count)
        .ok_or("invalid envelope geometry")?;
    if end > frame_count
        || fade_in > frame_count
        || fade_out > frame_count
        || fade_in == 1
        || fade_out == 1
        || fade_in > frame_count - fade_out
    {
        return Err("invalid envelope geometry");
    }
    let mut gains = vec![1.0; count];
    for (frames, out) in [(fade_in, false), (fade_out, true)] {
        if frames == 0 {
            continue;
        }
        let origin = if out { frame_count - frames } else { 0 };
        for (i, gain) in gains.iter_mut().enumerate() {
            let position = offset + i;
            if position >= origin && position - origin < frames {
                let t = (position - origin) as f64 / (frames - 1) as f64;
                if t == 0.0 {
                    *gain = if out { 1.0 } else { 0.0 };
                    continue;
                }
                if t == 1.0 {
                    *gain = if out { 0.0 } else { 1.0 };
                    continue;
                }
                *gain = match (law, out) {
                    (FadeLaw::Linear, false) => t,
                    (FadeLaw::Linear, true) => 1.0 - t,
                    (FadeLaw::EqualPower, false) => (std::f64::consts::FRAC_PI_2 * t).sin(),
                    (FadeLaw::EqualPower, true) => (std::f64::consts::FRAC_PI_2 * t).cos(),
                };
            }
        }
    }
    Ok(gains)
}
