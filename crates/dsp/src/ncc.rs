use std::{ops::Range, sync::Arc};

use rustfft::{num_complex::Complex, Fft, FftPlanner};

use crate::numeric::pairwise_sum;

const PEAK_RELATIVE_TOLERANCE: f64 = 1e-12;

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

fn first_near_peak(scores: &[f64], peak: f64) -> Option<usize> {
    scores
        .iter()
        .position(|&score| peak - score <= peak.abs() * PEAK_RELATIVE_TOLERANCE)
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

struct Query {
    centered: Vec<f64>,
    products: Vec<f64>,
    norm: f64,
    residual: f64,
    threshold: f64,
    kernel_ready: bool,
}

impl Query {
    fn new(window: &[f64]) -> Self {
        let width = window.len() as f64;
        let mean = pairwise_sum(window) / width;
        let centered: Vec<_> = window.iter().map(|x| x - mean).collect();
        let products: Vec<_> = centered.iter().map(|x| x * x).collect();
        let norm = pairwise_sum(&products).sqrt();
        Self {
            residual: pairwise_sum(&centered).abs() / norm,
            threshold: width * 1e-10,
            centered,
            products,
            norm,
            kernel_ready: false,
        }
    }
    fn width(&self) -> usize {
        self.centered.len()
    }
    fn dot(&mut self, samples: &[f64]) -> f64 {
        for ((v, a), b) in self.products.iter_mut().zip(samples).zip(&self.centered) {
            *v = a * b;
        }
        pairwise_sum(&self.products)
    }
}

struct Hint {
    position: usize,
    score: f64,
    probes: [usize; 4],
}

impl Hint {
    fn new(
        source: &mut impl Signal,
        range: &Range<usize>,
        predicted: usize,
        query: &mut Query,
    ) -> Option<Self> {
        let width = query.width();
        let position = predicted
            .checked_sub(range.start)
            .filter(|&p| p <= range.len() - width && p <= 120000)?;
        let samples = source.read(range.start..range.start + position + width)?;
        let (skipped, segment) = samples.split_at(position);
        let mut sums = Sums::default();
        for &v in skipped {
            sums.add(v);
        }
        let begin = sums;
        for &v in segment {
            sums.add(v);
        }
        let variance = sums.variance(begin, width);
        if variance < query.threshold || width < 8 || !width.is_multiple_of(4) {
            return None;
        }
        let score = query.dot(segment) / (variance.sqrt() * query.norm);
        if !(score > 0.9999 && score < 1.0001) {
            return None;
        }
        let mut probes = [0; 4];
        let quarter = width / 4;
        for (i, (probe, part)) in probes
            .iter_mut()
            .zip(query.centered.chunks_exact(quarter))
            .enumerate()
        {
            let (loudest, _) = part
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.abs().total_cmp(&b.1.abs()))?;
            *probe = i * quarter + loudest;
        }
        Some(Self {
            position,
            score,
            probes,
        })
    }
}

#[derive(Default)]
pub struct Workspace {
    plans: Option<Plans>,
    sums: Vec<Sums>,
    scores: Vec<f64>,
}

impl Workspace {
    pub fn search(
        &mut self,
        source: &mut impl Signal,
        window: &[f64],
        range: Range<usize>,
        predicted: Option<usize>,
    ) -> Option<(usize, f64)> {
        if range.start > range.end || range.end > source.sample_count() {
            return None;
        }
        let len = range.len();
        let width = window.len();
        if width == 0 || len < width {
            return Some((0, 0.));
        }
        let mut query = Query::new(window);
        if !query.norm.is_finite() {
            return None;
        }
        if query.norm <= 0. {
            return Some((0, 0.));
        }
        let fft_len = if len <= BLOCK {
            real_fft_len(len.checked_add(width - 1)?)?
        } else {
            BLOCK.max(width.checked_mul(2)?.checked_next_power_of_two()?)
        };
        let stride = fft_len - width + 1;
        let hint = predicted.and_then(|p| Hint::new(source, &range, p, &mut query));
        let mut target = None;
        loop {
            let mut carry = Sums::default();
            let mut best = (0, f64::NEG_INFINITY);
            let mut maximum = f64::NEG_INFINITY;
            let mut ambiguous = false;
            for start in (0..=len - width).step_by(stride) {
                let block =
                    source.read(range.start + start..range.start + len.min(start + fft_len))?;
                self.sums.clear();
                self.sums.push(carry);
                for &v in block {
                    carry.add(v);
                    self.sums.push(carry);
                }
                if !carry.sum.is_finite() || !carry.squares.is_finite() {
                    return None;
                }
                carry = self.sums[block.len() - width + 1];
                let screened = hint
                    .as_ref()
                    .is_some_and(|hint| self.score_near_hint(&mut query, hint, block, start));
                if !screened {
                    self.score_by_fft(&mut query, block, fft_len)?;
                }
                if let Some(goal) = target {
                    if let Some(k) = first_near_peak(&self.scores, goal) {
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
                        let k = first_near_peak(&self.scores, high)?;
                        best = (start + k, self.scores[k]);
                    }
                    maximum = high;
                }
            }
            if !ambiguous {
                return Some(best);
            }
            target = Some(maximum);
        }
    }

    fn score_near_hint(
        &mut self,
        query: &mut Query,
        hint: &Hint,
        block: &[f64],
        start: usize,
    ) -> bool {
        let width = query.width();
        self.scores.clear();
        let mut candidates = 0;
        for (k, segment) in block.windows(width).enumerate() {
            let before = self.sums[k];
            let after = self.sums[k + width];
            let var = after.variance(before, width);
            if var < query.threshold {
                self.scores.push(0.);
                continue;
            }
            let scale = var.sqrt();
            let avg = (after.sum - before.sum) / width as f64;
            let budget = 2. * (1. - hint.score + 1e-10) * var
                + 2. * avg.abs() * scale * query.residual
                + 16. * f64::EPSILON * width as f64 * after.squares;
            let mut distance = 0.;
            for &j in &hint.probes {
                let d = segment[j] - avg - query.centered[j] * (scale / query.norm);
                distance += d * d;
                if distance > budget {
                    break;
                }
            }
            if distance > budget && hint.position != start + k {
                self.scores.push(0.);
                continue;
            }
            candidates += 1;
            if candidates > 64 {
                return false;
            }
            self.scores.push(query.dot(segment) / (scale * query.norm));
        }
        true
    }

    fn score_by_fft(&mut self, query: &mut Query, block: &[f64], fft_len: usize) -> Option<()> {
        let width = query.width();
        if self.plans.as_ref().is_none_or(|p| p.data.len() != fft_len) {
            self.plans = Some(Plans::new(fft_len));
        }
        let plans = self.plans.as_mut()?;
        if !query.kernel_ready {
            plans.prepare(&query.centered);
            query.kernel_ready = true;
        }
        self.scores.clear();
        for (k, bin) in plans.correlate(block, width).iter().enumerate() {
            let var = self.sums[k + width].variance(self.sums[k], width);
            self.scores.push(if var < query.threshold {
                0.
            } else {
                (bin.re / fft_len as f64) / (var.sqrt() * query.norm)
            });
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn find(window: &[f64], mut source: &[f64]) -> (usize, f64) {
        let range = 0..source.len();
        Workspace::default()
            .search(&mut source, window, range, None)
            .unwrap()
    }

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
            assert_eq!(find(&w, &s).0, expected_index, "{name}");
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
        let mut search = Workspace::default();
        for hint in [None, Some(last), Some(first + 1)] {
            let (i, score) = search
                .search(&mut source.as_slice(), &w, 3..source.len(), hint)
                .unwrap();
            assert_eq!(i + 3, first);
            assert!((score - 1.).abs() < 1e-12);
        }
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
        let mut search = Workspace::default();
        let range = 7..source.len() - 4;
        let fast = search
            .search(&mut source.as_slice(), &w, range.clone(), Some(predicted))
            .unwrap();
        let full = search
            .search(&mut source.as_slice(), &w, range, None)
            .unwrap();
        assert_eq!(fast.0 + 7, exact);
        assert_eq!(full.0, fast.0);
        assert!((fast.1 - full.1).abs() < 1e-12);
        for limit in [0.6_f64, 0.75, 0.9, 0.97] {
            for delta in [-1e-8, 1e-8] {
                let c = limit + delta;
                let orthogonal = (1. - c * c).sqrt();
                let x = [c, orthogonal, -c, -orthogonal];
                let (_, score) = find(&[1., 0., -1., 0.], &x);
                assert_eq!(score >= limit, delta > 0.);
            }
        }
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
                let (position, score) = find(&window, source);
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
        assert_eq!(first_near_peak(&[inside, 1.0], 1.0), Some(0));
        assert_eq!(first_near_peak(&[outside, 1.0], 1.0), Some(1));
        assert_eq!(first_near_peak(&[0.25 * inside, 0.25], 0.25), Some(0));
        assert_eq!(first_near_peak(&[0.25 * outside, 0.25], 0.25), Some(1));
        let scores = [1.0 - 1.5e-12, 1.0 - 0.75e-12, 1.0];
        assert_eq!(first_near_peak(&scores, 1.0), Some(1));
        assert_eq!(first_near_peak(&[0.2, 0.9, 0.5], 0.9), Some(1));
        assert_eq!(first_near_peak(&[0.0, 0.0], 0.0), Some(0));
    }

    #[test]
    fn nonfinite_samples_have_no_match() {
        let window = [1.0, 0.0, -1.0];
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut search = Workspace::default();
            for (query, source) in [
                (&window[..], &[0.0, 1.0, 0.0, -1.0, bad][..]),
                (&[1.0, bad], &window),
            ] {
                let found = search.search(&mut { source }, query, 0..source.len(), None);
                assert_eq!(found, None, "{bad}");
            }
        }
    }
}
