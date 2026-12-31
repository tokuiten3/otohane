use crate::numeric::sum64;

pub const SE_STOPBAND_DB: f64 = 100.0;

fn gcd(mut a: usize, mut b: usize) -> usize {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a
}

fn resample_poly(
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

#[rustfmt::skip]
const SCIPY_1_18_1_KAISER5_HALF_TAPS: [f64; 61] = [
    -2.386658979446687e-19, -0.00012064891574580955, -0.0002538010664388514, -0.00035053550832083434,
    -0.00035859934984561485, -0.0002420291630450089, 6.181867976123226e-19, 0.0003224647869636836,
    0.0006379485459567337, 0.0008364397917559092, 0.0008182053063797842, 0.000531068415718478,
    -1.1648787451871564e-18, -0.0006629341547083762, -0.00127591126883879, -0.0016318407224879317,
    -0.0015606638850059916, -0.000992350491901375, 1.8690796626090928e-18, 0.0011948241321321324,
    0.002263328719821822, 0.0028525871269122734, 0.0026915131134799142, 0.0016901687742989578,
    -2.6973833512071795e-18, -0.0019904621984481717, -0.003733837921945209, -0.004663979708926695,
    -0.004364782916022078, -0.0027206540806046066, 3.594215664127143e-18, 0.003163846874848603,
    0.005904124401176295, 0.007342071763406697, 0.006845690151631534, 0.004254634692593459,
    -4.48718959780612e-18, -0.0049313297752206445, -0.009199721276235338, -0.011448335135433467,
    -0.010693469351331598, -0.0066659608271432145, 5.29561093556375e-18, 0.007805099484978099,
    0.014671280010927034, 0.018432017696634478, 0.01742157282759363, 0.011019258415261444,
    -5.940903735164012e-18, -0.013423602107523448, -0.025915389817816072, -0.033648126744640634,
    -0.033133337578732935, -0.02206815240778464, 6.357325493214643e-18, 0.03136098232854937,
    0.06827964834002696, 0.10558161626821042, 0.13758099585924438, 0.15916089649992363,
    0.16677634409144326,
];

pub fn resample_mono8(signal: &[f64]) -> Vec<f64> {
    (0..signal.len().div_ceil(6))
        .map(|i| {
            let center = i * 6;
            let start = center.saturating_sub(60);
            let end = (center + 61).min(signal.len());
            let mut value = 0.0;
            for (j, &sample) in signal.iter().enumerate().take(end).skip(start) {
                let distance = j.abs_diff(center);
                value += sample * SCIPY_1_18_1_KAISER5_HALF_TAPS[60 - distance];
            }
            value
        })
        .collect()
}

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

impl FilterDesign {
    pub fn resample(&self, input: &[f64]) -> Result<Vec<f64>, &'static str> {
        resample_poly(input, self.up, self.down, &self.taps)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn polyphase_impulse_stays_centered() {
        assert_eq!(
            resample_poly(&[1.0, 0.0], 2, 1, &[0.25, 0.5, 0.25]).unwrap(),
            vec![1.0, 0.5, 0.0, 0.0]
        );
    }

    #[test]
    fn scipy_short_input_keeps_zero_padding_phase_and_ceil_length() {
        assert_eq!(resample_mono8(&[1.0]), vec![0.16677634409144326]);
        assert_eq!(
            resample_mono8(&[0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0]),
            vec![1.1809912420258983, 2.83145165829849]
        );
        assert_eq!(
            resample_mono8(&[0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0]),
            vec![0.13758099585924438, 0.06827964834002696]
        );
    }
}
