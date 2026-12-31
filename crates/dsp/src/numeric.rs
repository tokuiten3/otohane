//! NumPy-compatible contiguous float32/float64 pairwise reductions; see LICENSE-NUMPY.txt.

use std::ops::{Add, AddAssign, Neg};

pub fn pairwise_sum<T>(values: &[T]) -> T
where
    T: Copy + Default + Add<Output = T> + AddAssign + Neg<Output = T>,
{
    if values.len() < 8 {
        return values.iter().fold(-T::default(), |a, &b| a + b);
    }
    if values.len() <= 128 {
        let mut a = [T::default(); 8];
        a.copy_from_slice(&values[..8]);
        let mut i = 8;
        while i + 8 <= values.len() {
            for j in 0..8 {
                a[j] += values[i + j];
            }
            i += 8;
        }
        let mut v = ((a[0] + a[1]) + (a[2] + a[3])) + ((a[4] + a[5]) + (a[6] + a[7]));
        for &x in &values[i..] {
            v += x;
        }
        return v;
    }
    let n = (values.len() / 2) & !7;
    pairwise_sum(&values[..n]) + pairwise_sum(&values[n..])
}

#[cfg(test)]
mod tests {
    use super::pairwise_sum;

    #[test]
    fn sums_keep_the_numpy_reduction_order() {
        assert_eq!(pairwise_sum::<f32>(&[]).to_bits(), (-0.0_f32).to_bits());
        assert_eq!(pairwise_sum::<f64>(&[]).to_bits(), (-0.0_f64).to_bits());
        let values: Vec<f64> = (0..1000_u32)
            .map(|i| f64::from(i.wrapping_mul(2_654_435_761)) * 10_f64.powi((i % 9) as i32 - 13))
            .collect();
        let narrow: Vec<f32> = values.iter().map(|&value| value as f32).collect();
        for (count, wide_bits, narrow_bits) in [
            (7, 4_644_169_136_260_608_152, 1_134_246_346),
            (8, 4_655_242_655_300_997_055, 1_154_872_383),
            (128, 4_689_013_031_907_666_509, 1_217_774_610),
            (129, 4_689_013_031_987_614_924, 1_217_774_610),
            (1000, 4_703_037_961_723_823_184, 1_243_898_078),
        ] {
            assert_eq!(pairwise_sum(&values[..count]).to_bits(), wide_bits);
            assert_eq!(pairwise_sum(&narrow[..count]).to_bits(), narrow_bits);
        }
    }
}
