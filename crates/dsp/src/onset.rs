#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceOnset {
    pub floor_db: f64,
    pub sound_before_cut_frames: Option<usize>,
}

pub fn source_onset<E>(
    rate: u32,
    frame_count: usize,
    cut: usize,
    read: impl FnOnce(usize, usize) -> Result<Vec<f64>, E>,
) -> Result<Option<SourceOnset>, E> {
    if rate <= 200 || cut >= frame_count {
        return Ok(None);
    }
    let rate = rate as usize;
    let hop = rate / 100;
    let lo = cut.saturating_sub(6 * rate);
    let hi = cut.saturating_add(2 * rate).min(frame_count);
    let first = lo.saturating_sub(rate);
    let last = hi.saturating_add(rate).min(frame_count);
    let mut samples = read(first, last)?;
    if samples.len() != last - first || samples.iter().any(|sample| !sample.is_finite()) {
        return Ok(None);
    }
    filter(&mut samples, rate);
    let mut squares = Vec::with_capacity(samples.len() + 1);
    squares.push(0.0);
    let mut sum = 0.;
    for sample in samples {
        sum += sample * sample;
        squares.push(sum);
    }
    let levels: Vec<_> = (0..(hi - lo) / hop)
        .map(|index| {
            let center = lo + index * hop + hop / 2;
            let start = (center - first).saturating_sub(hop);
            let end = (center - first).saturating_add(hop).min(last - first);
            let mean = (squares[end] - squares[start]) / (2 * hop) as f64;
            (center, 10.0 * (mean + 1e-20).log10())
        })
        .collect();
    if levels.last().is_none_or(|&(center, _)| center < cut)
        || levels.iter().any(|(_, db)| !db.is_finite())
    {
        return Ok(None);
    }
    let mut nonzero: Vec<_> = levels
        .iter()
        .filter_map(|&(_, db)| (db > -200.0).then_some(db))
        .collect();
    if nonzero.is_empty() {
        return Ok(None);
    }
    nonzero.sort_unstable_by(f64::total_cmp);
    let position = (nonzero.len() - 1) as f64 * 0.1;
    let index = position.floor() as usize;
    let fraction = position.fract();
    let floor_db = nonzero[index] + fraction * (nonzero[position.ceil() as usize] - nonzero[index]);
    let sound_before_cut_frames = continuation(&levels, floor_db, cut, rate, hop);
    Ok(Some(SourceOnset {
        floor_db,
        sound_before_cut_frames,
    }))
}

fn filter(samples: &mut [f64], rate: usize) {
    let k = (std::f64::consts::PI * 100.0 / rate as f64).tan();
    let norm = 1.0 + std::f64::consts::SQRT_2 * k + k * k;
    let b0 = 1.0 / norm;
    let a1 = 2.0 * (k * k - 1.0) / norm;
    let a2 = (1.0 - std::f64::consts::SQRT_2 * k + k * k) / norm;
    let pass = |samples: &mut dyn Iterator<Item = &mut f64>| {
        let (mut x1, mut x2, mut y1, mut y2) = (0.0, 0.0, 0.0, 0.0);
        for value in samples {
            let y = b0 * (*value - 2.0 * x1 + x2) - a1 * y1 - a2 * y2;
            (x2, x1, y2, y1) = (x1, *value, y1, y);
            *value = y;
        }
    };
    pass(&mut samples.iter_mut());
    pass(&mut samples.iter_mut().rev());
}

fn continuation(
    levels: &[(usize, f64)],
    floor: f64,
    cut: usize,
    rate: usize,
    hop: usize,
) -> Option<usize> {
    let reach = rate / 20;
    let active = |(_, db): &&(usize, f64)| *db > floor + 15.0;
    if !levels
        .iter()
        .filter(active)
        .any(|&(center, _)| center >= cut && center - cut <= reach)
    {
        return None;
    }
    let mut earlier = levels
        .iter()
        .rev()
        .filter(active)
        .map(|&(center, _)| center)
        .skip_while(|&center| center > cut);
    let mut first = earlier.next()?;
    if cut - first > reach {
        return None;
    }
    for center in earlier {
        if (first - center).saturating_sub(hop) > rate / 2 {
            break;
        }
        first = center;
    }
    let before = cut - (first - hop / 2);
    (before > rate / 50).then_some(before)
}

#[cfg(test)]
mod tests {
    use super::continuation;

    #[test]
    fn requires_activity_after_the_cut_and_excludes_an_onset_at_exactly_twenty_ms() {
        let floor = -40.0;
        let cut = 1_000;
        let rates = (1_000, 10);
        let measure = |levels: &[_]| continuation(levels, floor, cut, rates.0, rates.1);
        assert_eq!(measure(&[(975, -20.0), (995, -20.0), (1005, -25.0)]), None);
        assert_eq!(measure(&[(985, -20.0), (995, -20.0), (1005, -20.0)]), None);
        assert_eq!(
            measure(&[(975, -20.0), (995, -20.0), (1005, -20.0)]),
            Some(30)
        );
    }
}
