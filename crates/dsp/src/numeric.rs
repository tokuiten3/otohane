//! NumPy-compatible contiguous float32/float64 pairwise reductions; see LICENSE-NUMPY.txt.

pub fn sum32(values: &[f32]) -> f32 {
    if values.len() < 8 {
        return values.iter().fold(-0.0, |a, &b| a + b);
    }
    if values.len() <= 128 {
        let mut a = [0.0; 8];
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
    sum32(&values[..n]) + sum32(&values[n..])
}

pub fn sum64(values: &[f64]) -> f64 {
    if values.len() < 8 {
        return values.iter().fold(-0.0, |a, &b| a + b);
    }
    if values.len() <= 128 {
        let mut a = [0.0; 8];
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
    sum64(&values[..n]) + sum64(&values[n..])
}
