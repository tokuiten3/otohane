use crate::numeric::sum64;

pub const SE_STOPBAND_DB: f64 = 100.0;

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

pub fn resample_poly(
    input: &[f64],
    up: usize,
    down: usize,
    taps: &[f64],
) -> Result<Vec<f64>, &'static str> {
    if up == 0 || down == 0 || taps.is_empty() || taps.len().is_multiple_of(2) {
        return Err("invalid resampling factors or filter");
    }
    let gcd = gcd(up, down);
    let (up, down) = (up / gcd, down / gcd);
    if up == 1 && down == 1 {
        if input.iter().any(|sample| !sample.is_finite()) {
            return Err("nonfinite resampling input");
        }
        let mut output = Vec::new();
        output
            .try_reserve_exact(input.len())
            .map_err(|_| "resampled audio allocation failed")?;
        output.extend_from_slice(input);
        return Ok(output);
    }
    let count = input
        .len()
        .checked_mul(up)
        .and_then(|n| n.checked_add(down - 1))
        .ok_or("resampled length overflow")?
        / down;
    let half = (taps.len() - 1) / 2;
    let mut output = Vec::new();
    output
        .try_reserve_exact(count)
        .map_err(|_| "resampled audio allocation failed")?;
    for j in 0..count {
        let center = j
            .checked_mul(down)
            .and_then(|x| x.checked_add(half))
            .ok_or("resampling index overflow")?;
        let lo = center.saturating_sub(taps.len() - 1).div_ceil(up);
        let hi = (center / up).min(input.len().saturating_sub(1));
        let mut sum = 0.0;
        if !input.is_empty() && lo <= hi {
            for i in lo..=hi {
                sum = input[i].mul_add(taps[center - i * up] * up as f64, sum);
            }
        }
        if !sum.is_finite() {
            return Err("nonfinite resampling output");
        }
        output.push(sum);
    }
    Ok(output)
}

/// Modified Bessel function of the first kind, order zero: the sum over k of
/// ((x / 2)^k / k!)^2. Every term is positive, so the series has no cancellation.
fn bessel_i0(x: f64) -> f64 {
    let quarter_square = x * x / 4.0;
    let (mut term, mut sum, mut k) = (1.0, 1.0, 1.0);
    while term > sum * f64::EPSILON / 4.0 {
        term *= quarter_square / (k * k);
        sum += term;
        k += 1.0;
    }
    sum
}

pub fn kaiser_polyphase_100db(
    up: usize,
    down: usize,
    stop_hz: f64,
    fs_up: f64,
    fs_half: f64,
) -> Result<FilterDesign, String> {
    if up == 0
        || down == 0
        || !stop_hz.is_finite()
        || stop_hz <= 0.0
        || !fs_up.is_finite()
        || fs_up <= 0.0
        || !fs_half.is_finite()
        || fs_half < stop_hz
    {
        return Err("invalid polyphase filter rates".into());
    }
    let pass_hz = if stop_hz > 21000.0 {
        20000.0
    } else {
        0.9 * stop_hz
    };
    let width = (stop_hz - pass_hz) / fs_half;
    let taps_f = ((SE_STOPBAND_DB - 7.95) / 2.285 / (std::f64::consts::PI * width) + 1.0).ceil();
    if !taps_f.is_finite() || taps_f >= usize::MAX as f64 {
        return Err("filter too large".into());
    }
    let count = (taps_f as usize) | 1;
    let beta = 0.1102 * (SE_STOPBAND_DB - 8.7);
    let cutoff = ((pass_hz + stop_hz) / 2.0) / (0.5 * fs_up);
    if !cutoff.is_finite() || cutoff <= 0.0 {
        return Err("invalid polyphase cutoff".into());
    }
    let alpha = (count - 1) as f64 / 2.0;
    let denom = bessel_i0(beta);
    let mut taps = Vec::new();
    taps.try_reserve_exact(count).map_err(|e| e.to_string())?;
    for i in 0..count {
        let m = i as f64 - alpha;
        let x = cutoff * m;
        let sinc = if x == 0.0 {
            1.0
        } else {
            let z = std::f64::consts::PI * x;
            z.sin() / z
        };
        let win = bessel_i0(beta * (1.0 - (m / alpha).powi(2)).sqrt()) / denom;
        taps.push((cutoff * sinc) * win);
    }
    let sum = sum64(&taps);
    if !sum.is_finite() || sum == 0.0 {
        return Err("invalid polyphase filter normalization".into());
    }
    for x in &mut taps {
        *x /= sum;
        if !x.is_finite() {
            return Err("nonfinite polyphase filter tap".into());
        }
    }
    Ok(FilterDesign {
        up,
        down,
        taps,
        beta,
        pass_hz,
        stop_hz,
    })
}

#[derive(Debug, Clone)]
pub struct FilterDesign {
    pub up: usize,
    pub down: usize,
    pub taps: Vec<f64>,
    pub beta: f64,
    pub pass_hz: f64,
    pub stop_hz: f64,
}
