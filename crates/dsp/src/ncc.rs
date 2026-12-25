use std::{ops::Range, sync::Arc};

use rustfft::{num_complex::Complex, Fft, FftPlanner};

const PEAK_RELATIVE_TOLERANCE: f64 = 1e-12;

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

fn real_fft_len(minimum: usize) -> Option<usize> {
    let mut best = minimum.checked_next_power_of_two()?;
    let mut p5 = 1usize;
    while p5 < best {
        let mut p3 = p5;
        while p3 < best {
            let mut p2 = p3;
            while p2 < minimum {
                p2 *= 2;
            }
            best = best.min(p2);
            let Some(next) = p3.checked_mul(3) else { break };
            p3 = next;
        }
        let Some(next) = p5.checked_mul(5) else { break };
        p5 = next;
    }
    Some(best)
}

fn first_peak(scores: impl Iterator<Item = f64> + Clone) -> (usize, f64) {
    let mut maximum = f64::NEG_INFINITY;
    for (index, score) in scores.clone().enumerate() {
        if score.is_nan() {
            return (index, score);
        }
        maximum = maximum.max(score);
    }
    let tolerance = maximum.abs() * PEAK_RELATIVE_TOLERANCE;
    scores
        .enumerate()
        .find(|&(_, score)| {
            score == maximum || (maximum.is_finite() && maximum - score <= tolerance)
        })
        .unwrap_or((0, maximum))
}

const BLOCK: usize = 32768;

struct Plans {
    forward: Arc<dyn Fft<f64>>,
    inverse: Arc<dyn Fft<f64>>,
    data: Vec<Complex<f64>>,
    scratch: Vec<Complex<f64>>,
    kernel: Vec<Complex<f64>>,
}

impl Plans {
    fn new(n: usize) -> Self {
        let mut planner = FftPlanner::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let len = forward
            .get_inplace_scratch_len()
            .max(inverse.get_inplace_scratch_len());
        Self {
            forward,
            inverse,
            data: vec![Complex::default(); n],
            scratch: vec![Complex::default(); len],
            kernel: vec![Complex::default(); n],
        }
    }
    fn prepare(&mut self, w: &[f64]) {
        self.kernel.fill(Complex::default());
        for (bin, &v) in self.kernel.iter_mut().zip(w.iter().rev()) {
            bin.re = v;
        }
        self.forward
            .process_with_scratch(&mut self.kernel, &mut self.scratch);
    }
    fn correlate(&mut self, samples: &[f64], width: usize) -> &[Complex<f64>] {
        self.data.fill(Complex::default());
        for (bin, &v) in self.data.iter_mut().zip(samples) {
            bin.re = v;
        }
        self.forward
            .process_with_scratch(&mut self.data, &mut self.scratch);
        for (bin, &v) in self.data.iter_mut().zip(&self.kernel) {
            *bin *= v;
        }
        self.inverse
            .process_with_scratch(&mut self.data, &mut self.scratch);
        &self.data[width - 1..samples.len()]
    }
}

#[derive(Default, Clone, Copy)]
struct Sums {
    sum: f64,
    squares: f64,
}

impl Sums {
    fn add(&mut self, x: f64) {
        self.sum += x;
        self.squares += x * x;
    }
    fn variance(self, begin: Self, width: usize) -> f64 {
        let sum = self.sum - begin.sum;
        self.squares - begin.squares - sum * sum / width as f64
    }
}

pub trait Signal {
    fn sample_count(&self) -> usize;
    fn read(&mut self, range: Range<usize>) -> Option<&[f64]>;
}

impl Signal for &[f64] {
    fn sample_count(&self) -> usize {
        self.len()
    }
    fn read(&mut self, range: Range<usize>) -> Option<&[f64]> {
        self.get(range)
    }
}

pub struct NccSearch<'a> {
    source: &'a [f64],
    workspace: Workspace,
}

#[derive(Default)]
pub struct Workspace {
    plans: Option<Plans>,
    sums: Vec<Sums>,
    scores: Vec<f64>,
}

impl<'a> NccSearch<'a> {
    pub fn new(source: &'a [f64]) -> Self {
        Self {
            source,
            workspace: Workspace::default(),
        }
    }
    pub fn search(&mut self, w: &[f64], range: Range<usize>) -> (usize, f64) {
        self.try_search(w, range).unwrap_or((0, f64::NAN))
    }
    pub fn try_search(&mut self, w: &[f64], range: Range<usize>) -> Option<(usize, f64)> {
        self.search_near(w, range, None)
    }
    pub fn search_near(
        &mut self,
        w: &[f64],
        range: Range<usize>,
        predicted: Option<usize>,
    ) -> Option<(usize, f64)> {
        self.workspace.search(&mut self.source, w, range, predicted)
    }
}

impl Workspace {
    pub fn search(
        &mut self,
        source: &mut impl Signal,
        w: &[f64],
        range: Range<usize>,
        predicted: Option<usize>,
    ) -> Option<(usize, f64)> {
        use crate::numeric::sum64;
        if range.start > range.end || range.end > source.sample_count() {
            return None;
        }
        let len = range.len();
        let width = w.len();
        if width == 0 || len < width {
            return Some((0, 0.));
        }
        let mean = sum64(w) / width as f64;
        let centered: Vec<_> = w.iter().map(|x| x - mean).collect();
        let mut squares: Vec<_> = centered.iter().map(|x| x * x).collect();
        let norm = sum64(&squares).sqrt();
        if !norm.is_finite() {
            return None;
        }
        if norm <= 0. {
            return Some((0, 0.));
        }
        let n = if len <= BLOCK {
            real_fft_len(len.checked_add(width - 1)?)?
        } else {
            BLOCK.max(width.checked_mul(2)?.checked_next_power_of_two()?)
        };
        let stride = n - width + 1;
        let threshold = width as f64 * 1e-10;
        let residual = sum64(&centered).abs() / norm;
        let mut dot = |x: &[f64]| {
            for ((v, a), b) in squares.iter_mut().zip(x).zip(&centered) {
                *v = a * b;
            }
            sum64(&squares)
        };
        let hint = predicted
            .and_then(|p| p.checked_sub(range.start))
            .filter(|&p| p <= len - width && p <= 120000);
        let lower = hint
            .and_then(|p| {
                let seg = source.read(range.start..range.start + p + width)?;
                let mut s = Sums::default();
                for &v in &seg[..p] {
                    s.add(v);
                }
                let begin = s;
                for &v in &seg[p..p + width] {
                    s.add(v);
                }
                let var = s.variance(begin, width);
                (var >= threshold).then(|| dot(&seg[p..p + width]) / (var.sqrt() * norm))
            })
            .filter(|&c| width >= 8 && width.is_multiple_of(4) && c > 0.9999 && c < 1.0001);
        let mut probes = [0; 4];
        if lower.is_some() {
            for (i, part) in centered.chunks(width.div_ceil(4)).enumerate() {
                probes[i] = i * width.div_ceil(4)
                    + part
                        .iter()
                        .enumerate()
                        .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?
                        .0;
            }
        }
        let mut prepared = false;
        let mut target = None;
        loop {
            let mut carry = Sums::default();
            let mut best = (0, f64::NEG_INFINITY);
            let mut maximum = f64::NEG_INFINITY;
            let mut ambiguous = false;
            for start in (0..=len - width).step_by(stride) {
                let block = source.read(range.start + start..range.start + len.min(start + n))?;
                self.sums.clear();
                self.sums.push(carry);
                for &v in block {
                    carry.add(v);
                    self.sums.push(carry);
                }
                if !carry.sum.is_finite() || !carry.squares.is_finite() {
                    return None;
                }
                let count = block.len() - width + 1;
                carry = self.sums[count];
                self.scores.clear();
                if let Some(bound) = lower {
                    let mut candidates = 0;
                    for k in 0..count {
                        let before = self.sums[k];
                        let after = self.sums[k + width];
                        let var = after.variance(before, width);
                        if var < threshold {
                            self.scores.push(0.);
                            continue;
                        }
                        let scale = var.sqrt();
                        let avg = (after.sum - before.sum) / width as f64;
                        // Unit-vector squared distance is 2(1-NCC). Allow for prefix-sum cancellation.
                        let budget = 2. * (1. - bound + 1e-10) * var
                            + 2. * avg.abs() * scale * residual
                            + 16. * f64::EPSILON * width as f64 * after.squares;
                        let mut distance = 0.;
                        for &j in &probes {
                            let d = block[k + j] - avg - centered[j] * (scale / norm);
                            distance += d * d;
                            if distance > budget {
                                break;
                            }
                        }
                        if distance > budget && hint != Some(start + k) {
                            self.scores.push(0.);
                            continue;
                        }
                        candidates += 1;
                        if candidates > 64 {
                            self.scores.clear();
                            break;
                        }
                        self.scores.push(dot(&block[k..k + width]) / (scale * norm));
                    }
                }
                if self.scores.is_empty() {
                    if self.plans.as_ref().is_none_or(|p| p.data.len() != n) {
                        self.plans = Some(Plans::new(n));
                    }
                    let plans = self.plans.as_mut()?;
                    if !prepared {
                        plans.prepare(&centered);
                        prepared = true;
                    }
                    for (k, bin) in plans.correlate(block, width).iter().enumerate() {
                        let var = self.sums[k + width].variance(self.sums[k], width);
                        self.scores.push(if var < threshold {
                            0.
                        } else {
                            (bin.re / n as f64) / (var.sqrt() * norm)
                        });
                    }
                }
                if let Some(goal) = target {
                    if let Some(k) = self
                        .scores
                        .iter()
                        .position(|&v| goal - v <= f64::abs(goal) * PEAK_RELATIVE_TOLERANCE)
                    {
                        return Some((start + k, self.scores[k]));
                    }
                    continue;
                }

                let high = self
                    .scores
                    .iter()
                    .copied()
                    .try_fold(f64::NEG_INFINITY, |m, x| x.is_finite().then_some(m.max(x)))?;
                if high > maximum {
                    let tol = high.abs() * PEAK_RELATIVE_TOLERANCE;
                    if high - best.1 > tol {
                        ambiguous = high - maximum <= tol;
                        let (k, c) = first_peak(self.scores.iter().copied());
                        best = (start + k, c);
                    }
                    maximum = high;
                }
            }
            if !ambiguous {
                return best.1.is_finite().then_some(best);
            }
            target = Some(maximum);
        }
    }
}

pub fn ncc_search(w: &[f64], seg: &[f64]) -> (usize, f64) {
    NccSearch::new(seg).search(w, 0..seg.len())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ncc_finds_the_expected_offsets() {
        let window: Vec<f64> = (0..257)
            .map(|i| ((i * 37 % 101) as f64 - 50.0) / 73.0 + 0.01)
            .collect();
        let source: Vec<f64> = (0..700)
            .map(|i| ((i * 17 % 113) as f64 - 56.0) / 83.0)
            .collect();
        let cases = [
            ("curve", window.clone(), source.clone(), 100),
            (
                "exact",
                window.clone(),
                [vec![0.0; 31], window.clone(), vec![0.0; 29]].concat(),
                31,
            ),
            ("repeat", window.clone(), window.repeat(3), 0),
            ("zero", vec![1.0; 30], source.clone(), 0),
            ("empty", vec![], source.clone(), 0),
            ("short", window, vec![0.0; 8], 0),
        ];
        for (name, w, s, expected_index) in cases {
            assert_eq!(ncc_search(&w, &s).0, expected_index, "{name}");
        }
    }

    #[test]
    fn predicted_search_preserves_first_peak_across_block_boundaries() {
        let w: Vec<_> = (0..4000)
            .map(|i| ((i * 37 % 101) as f64 - 50.) / 64.)
            .collect();
        let mut source = vec![0.; BLOCK * 4];
        let first = BLOCK - w.len() + 2;
        let last = source.len() - w.len();
        for i in [first, last] {
            source[i..i + w.len()].copy_from_slice(&w);
        }
        let mut search = NccSearch::new(&source);
        for hint in [None, Some(last), Some(first + 1)] {
            let (i, score) = search.search_near(&w, 3..source.len(), hint).unwrap();
            assert_eq!(i + 3, first);
            assert!((score - 1.).abs() < 1e-12);
        }
        assert_eq!(search.workspace.plans.unwrap().data.len(), BLOCK);
    }

    #[test]
    fn local_prediction_does_not_hide_better_matches_or_move_thresholds() {
        let mut state = 17_u64;
        let mut next = || {
            state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
            ((state >> 32) as i32) as f64 / i32::MAX as f64
        };
        let w: Vec<_> = (0..4000).map(|_| next()).collect();
        let mut source: Vec<_> = (0..BLOCK * 4).map(|_| next()).collect();
        let predicted = BLOCK * 2;
        let exact = BLOCK - 30;
        source[exact..exact + w.len()].copy_from_slice(&w);
        for (i, &v) in w.iter().enumerate() {
            source[predicted + i] = v + next() * 0.001;
        }
        let mut search = NccSearch::new(&source);
        let range = 7..source.len() - 4;
        let fast = search
            .search_near(&w, range.clone(), Some(predicted))
            .unwrap();
        let full = search.search(&w, range);
        assert_eq!(fast.0 + 7, exact);
        assert_eq!(full.0, fast.0);
        assert!((fast.1 - full.1).abs() < 1e-12);
        for limit in [0.6_f64, 0.75, 0.9, 0.97] {
            for delta in [-1e-8, 1e-8] {
                let c = limit + delta;
                let orthogonal = (1. - c * c).sqrt();
                let x = [c, orthogonal, -c, -orthogonal];
                let (_, score) = ncc_search(&[1., 0., -1., 0.], &x);
                assert_eq!(score >= limit, delta > 0.);
            }
        }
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

    #[test]
    fn repeated_peaks_choose_the_first_source_position() {
        for length in [3, 4, 7, 32, 4000] {
            let window: Vec<_> = (0..length).map(|i| (i % 3) as f64 - 1.0).collect();
            let repeated = window.repeat(5);
            let separate: Vec<_> = [
                vec![0.0; 11],
                window.clone(),
                vec![0.0; 7],
                window.clone(),
                vec![0.0; 19],
            ]
            .concat();
            for (source, expected) in [(&repeated, 0), (&separate, 11)] {
                let (position, score) = ncc_search(&window, source);
                assert_eq!(position, expected, "length={length}");
                assert!(
                    (score - 1.0).abs() < 1e-12,
                    "length={length}, score={score}"
                );
            }
        }
    }

    #[test]
    fn peak_width_is_relative_inclusive_and_does_not_drift() {
        let inside: f64 = 1.0 - 1e-12;
        let outside = f64::from_bits(inside.to_bits() - 1);
        assert_eq!(first_peak([inside, 1.0].into_iter()), (0, inside));
        assert_eq!(first_peak([outside, 1.0].into_iter()), (1, 1.0));
        assert_eq!(
            first_peak([0.25 * inside, 0.25].into_iter()),
            (0, 0.25 * inside)
        );
        assert_eq!(first_peak([0.25 * outside, 0.25].into_iter()), (1, 0.25));
        let scores = [1.0 - 1.5e-12, 1.0 - 0.75e-12, 1.0];
        assert_eq!(first_peak(scores.into_iter()), (1, scores[1]));
        assert_eq!(first_peak([0.2, 0.9, 0.5].into_iter()), (1, 0.9));
    }

    #[test]
    fn peak_keeps_zero_and_nan_behavior() {
        assert_eq!(first_peak([0.0, 0.0].into_iter()), (0, 0.0));
        let (position, score) = first_peak([1.0, f64::NAN, f64::NAN].into_iter());
        assert_eq!(position, 1);
        assert!(score.is_nan());
        assert_eq!(
            first_peak([1.0, f64::INFINITY].into_iter()),
            (1, f64::INFINITY)
        );
        assert_eq!(
            first_peak([f64::NEG_INFINITY, f64::NEG_INFINITY].into_iter()),
            (0, f64::NEG_INFINITY)
        );
    }
}
