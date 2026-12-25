use super::{Asset, Seconds};
use crate::invalid;
use std::io;

pub(super) fn positive(v: Option<String>, zero: bool) -> io::Result<Option<Seconds>> {
    v.map(|s| {
        let seconds = Seconds::parse(s)?;
        if !zero && seconds.value.is_zero() {
            return Err(invalid("invalid SE duration"));
        }
        Ok(seconds)
    })
    .transpose()
}

pub(super) fn normalized_seconds(s: &str) -> io::Result<(u128, u128)> {
    let (mut n, mut d) = decimal(s)?;
    while d > 1 && n % 10 == 0 {
        n /= 10;
        d /= 10;
    }
    Ok((n, d))
}

pub(super) fn decimal(s: &str) -> io::Result<(u128, u128)> {
    let s = s.trim();
    if s.starts_with('-') || s.is_empty() {
        return Err(invalid("invalid decimal seconds"));
    }
    let s = s.strip_prefix('+').unwrap_or(s);
    let (mantissa, exponent) = match s.split_once(['e', 'E']) {
        Some((a, b)) => (a, b.parse::<i32>().map_err(invalid)?),
        None => (s, 0),
    };
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    if (whole.is_empty() && fraction.is_empty())
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return Err(invalid("invalid decimal seconds"));
    }
    let digits = format!("{whole}{fraction}");
    let numerator = digits.parse::<u128>().map_err(invalid)?;
    let power = i32::try_from(fraction.len())
        .map_err(invalid)?
        .checked_sub(exponent)
        .ok_or_else(|| invalid("seconds overflow"))?;
    let (n, d) = if power >= 0 {
        (
            numerator,
            10u128
                .checked_pow(power as u32)
                .ok_or_else(|| invalid("seconds overflow"))?,
        )
    } else {
        (
            numerator
                .checked_mul(
                    10u128
                        .checked_pow(power.unsigned_abs())
                        .ok_or_else(|| invalid("seconds overflow"))?,
                )
                .ok_or_else(|| invalid("seconds overflow"))?,
            1,
        )
    };
    Ok((n, d))
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DecimalSeconds {
    numerator: u128,
    denominator: u128,
}

impl DecimalSeconds {
    pub(super) fn parse(input: &str) -> io::Result<Self> {
        let (numerator, denominator) = decimal(input)?;
        Ok(Self {
            numerator,
            denominator,
        })
    }

    pub(super) fn is_zero(self) -> bool {
        self.numerator == 0
    }

    pub(super) fn rounded_frame(self, rate: u32, source_end: Option<u64>) -> io::Result<u64> {
        if rate == 0 {
            return Err(invalid("zero sample rate"));
        }
        let n = self
            .numerator
            .checked_mul(u128::from(rate))
            .ok_or_else(|| invalid("seconds overflow"))?;
        let d = self.denominator;
        let q = n / d;
        let r = n % d;
        let round =
            r > d - r || (r == d - r && (q % 2 == 1 || Some(q) == source_end.map(u128::from)));
        u64::try_from(
            q.checked_add(u128::from(round))
                .ok_or_else(|| invalid("seconds overflow"))?,
        )
        .map_err(invalid)
    }
}

pub fn seconds_to_frame(s: &str, rate: u32) -> io::Result<u64> {
    DecimalSeconds::parse(s)?.rounded_frame(rate, None)
}
pub(super) fn interval(start: &str, end: &str, asset: &Asset) -> io::Result<(u64, u64)> {
    let (a, b) = (
        seconds_to_frame(start, asset.rate)?,
        DecimalSeconds::parse(end)?.rounded_frame(asset.rate, Some(asset.frames))?,
    );
    if a >= b || b > asset.frames {
        return Err(invalid("SE range too short or out of bounds"));
    }
    Ok((a, b))
}
