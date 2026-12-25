use crate::{
    time::{Asset, Clock, Coordinate, Program, SampleIndex, Source},
    Error, Result,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval<C: Coordinate> {
    start: SampleIndex<C>,
    end: SampleIndex<C>,
}
impl<C: Coordinate> serde::Serialize for Interval<C> {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        [self.start.value(), self.end.value()].serialize(s)
    }
}
impl<C: Coordinate> Interval<C> {
    pub fn new(start: SampleIndex<C>, end: SampleIndex<C>) -> Result<Self> {
        if start.clock() != end.clock() {
            return Err(Error::ClockMismatch);
        }
        if start.value() >= end.value() {
            return Err(Error::Invalid("empty or reversed interval"));
        }
        Ok(Self { start, end })
    }
    pub fn from_values(clock: Clock<C>, start: i64, end: i64) -> Result<Self> {
        Self::new(clock.at(start)?, clock.at(end)?)
    }
    pub fn start(self) -> SampleIndex<C> {
        self.start
    }
    pub fn end(self) -> SampleIndex<C> {
        self.end
    }
    pub fn clock(self) -> Clock<C> {
        self.start.clock()
    }
    pub fn len(self) -> i64 {
        self.end.value() - self.start.value()
    }
    pub fn is_empty(self) -> bool {
        false
    }
    pub fn contains(self, other: Self) -> Result<bool> {
        self.same_clock(other)?;
        Ok(self.start.value() <= other.start.value() && other.end.value() <= self.end.value())
    }
    pub fn contains_point(self, point: SampleIndex<C>) -> Result<bool> {
        if self.clock() != point.clock() {
            return Err(Error::ClockMismatch);
        }
        Ok(self.start.value() <= point.value() && point.value() < self.end.value())
    }
    pub fn intersects(self, other: Self) -> Result<bool> {
        self.same_clock(other)?;
        Ok(self.start.value() < other.end.value() && other.start.value() < self.end.value())
    }
    pub fn intersection(self, other: Self) -> Result<Option<Self>> {
        self.same_clock(other)?;
        let start = self.start.value().max(other.start.value());
        let end = self.end.value().min(other.end.value());
        if start >= end {
            Ok(None)
        } else {
            Ok(Some(Self::from_values(self.clock(), start, end)?))
        }
    }
    fn same_clock(self, other: Self) -> Result<()> {
        if self.clock() == other.clock() {
            Ok(())
        } else {
            Err(Error::ClockMismatch)
        }
    }
}
pub type SourceRange = Interval<Source>;
pub type ProgramRange = Interval<Program>;
pub type AssetRange = Interval<Asset>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisjointSpans<C: Coordinate> {
    clock: Clock<C>,
    spans: Vec<Interval<C>>,
}
impl<C: Coordinate> DisjointSpans<C> {
    pub fn new(clock: Clock<C>, mut spans: Vec<Interval<C>>) -> Result<Self> {
        if spans.iter().any(|r| r.clock() != clock) {
            return Err(Error::ClockMismatch);
        }
        spans.sort_by_key(|r| r.start().value());
        let mut out: Vec<Interval<C>> = Vec::new();
        for span in spans {
            if let Some(last) = out.last_mut() {
                if span.start().value() < last.end().value() {
                    return Err(Error::Overlap);
                }
                if span.start() == last.end() {
                    *last = Interval::new(last.start(), span.end())?;
                    continue;
                }
            }
            out.push(span);
        }
        Ok(Self { clock, spans: out })
    }
    pub fn empty(clock: Clock<C>) -> Self {
        Self {
            clock,
            spans: vec![],
        }
    }
    pub fn clock(&self) -> Clock<C> {
        self.clock
    }
    pub fn spans(&self) -> &[Interval<C>] {
        &self.spans
    }
    fn first_ending_after(&self, start: SampleIndex<C>) -> Option<&Interval<C>> {
        let index = self
            .spans
            .partition_point(|r| r.end().value() <= start.value());
        self.spans.get(index)
    }
    pub fn contains(&self, span: Interval<C>) -> Result<bool> {
        if span.clock() != self.clock {
            return Err(Error::ClockMismatch);
        }
        Ok(self.first_ending_after(span.start()).is_some_and(|r| {
            r.start().value() <= span.start().value() && span.end().value() <= r.end().value()
        }))
    }
    pub fn intersects(&self, span: Interval<C>) -> Result<bool> {
        if span.clock() != self.clock {
            return Err(Error::ClockMismatch);
        }
        Ok(self
            .first_ending_after(span.start())
            .is_some_and(|r| r.start().value() < span.end().value()))
    }
    pub fn union(&self, other: &Self) -> Result<Self> {
        if self.clock != other.clock {
            return Err(Error::ClockMismatch);
        }
        Self::covering(
            self.clock,
            self.spans.iter().chain(&other.spans).copied().collect(),
        )
    }
    pub fn covering(clock: Clock<C>, mut all: Vec<Interval<C>>) -> Result<Self> {
        if all.iter().any(|r| r.clock() != clock) {
            return Err(Error::ClockMismatch);
        }
        all.sort_by_key(|r| r.start().value());
        let mut out: Vec<Interval<C>> = vec![];
        for span in all {
            if let Some(last) = out.last_mut() {
                if span.start().value() <= last.end().value() {
                    *last = Interval::from_values(
                        clock,
                        last.start().value(),
                        last.end().value().max(span.end().value()),
                    )?;
                    continue;
                }
            }
            out.push(span);
        }
        Self::new(clock, out)
    }
    pub fn intersection(&self, other: &Self) -> Result<Self> {
        if self.clock != other.clock {
            return Err(Error::ClockMismatch);
        }
        let (mut a, mut b) = (0, 0);
        let mut out = vec![];
        while a < self.spans.len() && b < other.spans.len() {
            let left = self.spans[a];
            let right = other.spans[b];
            if let Some(span) = left.intersection(right)? {
                out.push(span);
            }
            let (le, re) = (left.end().value(), right.end().value());
            if le <= re {
                a += 1;
            }
            if re <= le {
                b += 1;
            }
        }
        Self::new(self.clock, out)
    }
    pub fn difference(&self, other: &Self) -> Result<Self> {
        if self.clock != other.clock {
            return Err(Error::ClockMismatch);
        }
        let mut out = vec![];
        let mut j = self.spans.first().map_or(0, |left| {
            other
                .spans
                .partition_point(|r| r.end().value() <= left.start().value())
        });
        for left in &self.spans {
            let mut cursor = left.start().value();
            while j < other.spans.len() && other.spans[j].end().value() <= cursor {
                j += 1;
            }
            let mut k = j;
            while k < other.spans.len() && other.spans[k].start().value() < left.end().value() {
                let right = other.spans[k];
                if cursor < right.start().value() {
                    out.push(Interval::from_values(
                        self.clock,
                        cursor,
                        right.start().value(),
                    )?);
                }
                cursor = cursor.max(right.end().value());
                if cursor >= left.end().value() {
                    break;
                }
                k += 1;
            }
            if cursor < left.end().value() {
                out.push(Interval::from_values(
                    self.clock,
                    cursor,
                    left.end().value(),
                )?);
            }
            j = k;
        }
        Self::new(self.clock, out)
    }
}
