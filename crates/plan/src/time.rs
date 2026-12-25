use crate::{Error, Result};
use std::{
    marker::PhantomData,
    num::{NonZeroU32, NonZeroU64},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
pub struct SampleRate(NonZeroU32);
impl SampleRate {
    pub fn new(hz: u32) -> Result<Self> {
        NonZeroU32::new(hz)
            .map(Self)
            .ok_or(Error::Invalid("zero sample rate"))
    }
    pub fn hz(self) -> u32 {
        self.0.get()
    }

    pub(crate) fn floor_to_exact_milliseconds(self, frames: i64) -> i64 {
        let rate = i64::from(self.hz());
        let (mut a, mut b) = (rate, 1000);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let unit = rate / a;
        frames / unit * unit
    }
}

mod sealed {
    pub trait Sealed {}
}
pub trait Coordinate: sealed::Sealed + Copy + std::fmt::Debug + Eq + Ord {}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Program {}
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Asset {}
impl sealed::Sealed for Source {}
impl sealed::Sealed for Program {}
impl sealed::Sealed for Asset {}
impl Coordinate for Source {}
impl Coordinate for Program {}
impl Coordinate for Asset {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize)]
#[serde(bound = "")]
pub struct Clock<C: Coordinate> {
    id: NonZeroU64,
    #[serde(rename = "sample_rate")]
    rate: SampleRate,
    #[serde(skip)]
    coordinate: PhantomData<C>,
}
impl<C: Coordinate> Clock<C> {
    pub fn new(id: u64, rate: SampleRate) -> Result<Self> {
        Ok(Self {
            id: NonZeroU64::new(id).ok_or(Error::Invalid("zero clock id"))?,
            rate,
            coordinate: PhantomData,
        })
    }
    pub fn id(self) -> u64 {
        self.id.get()
    }
    pub fn rate(self) -> SampleRate {
        self.rate
    }
    pub fn at(self, value: i64) -> Result<SampleIndex<C>> {
        SampleIndex::new(self, value)
    }
}

#[cfg_attr(
    doctest,
    doc = r#"```compile_fail,E0308
use otohane_plan::time::{Clock, Program, SourceFrame};
fn source_at_zero(clock: Clock<Program>) -> otohane_plan::Result<SourceFrame> {
    clock.at(0)
}
```"#
)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct SampleIndex<C: Coordinate> {
    clock: Clock<C>,
    value: i64,
}
impl<C: Coordinate> serde::Serialize for SampleIndex<C> {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_i64(self.value)
    }
}
impl<C: Coordinate> SampleIndex<C> {
    pub fn new(clock: Clock<C>, value: i64) -> Result<Self> {
        if value < 0 {
            return Err(Error::OutOfBounds);
        }
        Ok(Self { clock, value })
    }
    pub fn value(self) -> i64 {
        self.value
    }
    pub fn clock(self) -> Clock<C> {
        self.clock
    }
    pub fn checked_add(self, samples: i64) -> Result<Self> {
        Self::new(
            self.clock,
            self.value.checked_add(samples).ok_or(Error::Overflow)?,
        )
    }
    pub fn distance_from(self, other: Self) -> Result<i64> {
        if self.clock != other.clock {
            return Err(Error::ClockMismatch);
        }
        self.value.checked_sub(other.value).ok_or(Error::Overflow)
    }
}
pub type SourceFrame = SampleIndex<Source>;
pub type ProgramFrame = SampleIndex<Program>;
