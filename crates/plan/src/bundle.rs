use crate::{
    interval::{DisjointSpans, SourceRange},
    time::{Clock, SampleRate, Source},
    Error, Result,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MediaId(String);
impl MediaId {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(Error::Invalid("empty media id"));
        }
        Ok(Self(value))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Channels {
    Mono,
    Stereo,
}
impl Channels {
    pub const fn from_count(count: u32) -> Option<Self> {
        match count {
            1 => Some(Self::Mono),
            2 => Some(Self::Stereo),
            _ => None,
        }
    }
    pub const fn count(self) -> u32 {
        match self {
            Self::Mono => 1,
            Self::Stereo => 2,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MediaAsset {
    id: MediaId,
    rate: SampleRate,
    frames: i64,
    channels: Channels,
}
impl MediaAsset {
    pub fn new(id: MediaId, rate: SampleRate, frames: i64, channels: Channels) -> Result<Self> {
        if frames <= 0 {
            return Err(Error::Invalid("empty media"));
        }
        Ok(Self {
            id,
            rate,
            frames,
            channels,
        })
    }
    pub fn id(&self) -> &MediaId {
        &self.id
    }
    pub fn rate(&self) -> SampleRate {
        self.rate
    }
    pub fn frames(&self) -> i64 {
        self.frames
    }
    pub fn channels(&self) -> Channels {
        self.channels
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LagWindow {
    range: SourceRange,
    left: Option<i64>,
    right: Option<i64>,
}
impl LagWindow {
    pub fn new(range: SourceRange, left: Option<i64>, right: Option<i64>) -> Self {
        Self { range, left, right }
    }
    pub fn range(self) -> SourceRange {
        self.range
    }
    pub fn lags(self) -> (Option<i64>, Option<i64>) {
        (self.left, self.right)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SynchronizedProcessed {
    original: MediaAsset,
    processed: MediaAsset,
    windows: Vec<LagWindow>,
}
impl SynchronizedProcessed {
    pub fn new(
        clock: Clock<Source>,
        original: MediaAsset,
        processed: MediaAsset,
        windows: impl IntoIterator<Item = LagWindow>,
    ) -> Result<Self> {
        let windows: Vec<_> = windows.into_iter().collect();
        if windows.len() < 3
            || original.channels != processed.channels
            || original.rate != clock.rate()
            || processed.rate != original.rate
            || processed.frames != original.frames
        {
            return Err(Error::Synchronization);
        }
        let extent = SourceRange::from_values(clock, 0, original.frames)?;
        let third = original.frames / 3;
        let boundaries = [0, third, original.frames - third, original.frames];
        let expected_right = if original.channels == Channels::Stereo {
            Some(0)
        } else {
            None
        };
        for window in &windows {
            if !extent.contains(window.range)?
                || window.left != Some(0)
                || window.right != expected_right
            {
                return Err(Error::Synchronization);
            }
        }
        if boundaries.windows(2).any(|region| {
            !windows.iter().any(|window| {
                region[0] <= window.range.start().value() && window.range.end().value() <= region[1]
            })
        }) || windows
            .windows(2)
            .any(|pair| pair[0].range.end().value() > pair[1].range.start().value())
        {
            return Err(Error::Synchronization);
        }
        Ok(Self {
            original,
            processed,
            windows,
        })
    }
    pub fn media(&self) -> &MediaAsset {
        &self.processed
    }
    pub fn windows(&self) -> &[LagWindow] {
        &self.windows
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChannelBundle {
    clock: Clock<Source>,
    edit: MediaAsset,
    delivery: Option<MediaAsset>,
    processed: Option<SynchronizedProcessed>,
}
impl ChannelBundle {
    pub fn new(
        clock: Clock<Source>,
        edit: MediaAsset,
        delivery: Option<MediaAsset>,
        processed: Option<SynchronizedProcessed>,
    ) -> Result<Self> {
        if edit.rate != clock.rate() {
            return Err(Error::Synchronization);
        }
        if let Some(center) = &delivery {
            if center.channels != Channels::Mono
                || center.rate != edit.rate
                || center.frames != edit.frames
            {
                return Err(Error::Synchronization);
            }
        }
        if let Some(ref processed) = processed {
            if processed.original != edit || processed.windows[0].range.clock() != clock {
                return Err(Error::Synchronization);
            }
        }
        Ok(Self {
            clock,
            edit,
            delivery,
            processed,
        })
    }
    pub fn clock(&self) -> Clock<Source> {
        self.clock
    }
    pub fn frames(&self) -> i64 {
        self.edit.frames
    }
    pub fn extent(&self) -> SourceRange {
        SourceRange::from_values(self.clock, 0, self.frames()).expect("bundle invariant")
    }
    pub fn edit(&self) -> &MediaAsset {
        &self.edit
    }
    pub fn delivery(&self) -> Option<&MediaAsset> {
        self.delivery.as_ref()
    }
    pub fn render_voice(&self) -> &MediaAsset {
        self.processed.as_ref().map_or(&self.edit, |p| &p.processed)
    }
    pub fn processed(&self) -> Option<&SynchronizedProcessed> {
        self.processed.as_ref()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceMaterial {
    bundle: ChannelBundle,
    deleted: DisjointSpans<Source>,
    clean: DisjointSpans<Source>,
    blocked_handles: DisjointSpans<Source>,
}
impl SourceMaterial {
    pub fn new_with_borrowable_deletions(
        bundle: ChannelBundle,
        deleted: DisjointSpans<Source>,
        borrowable: DisjointSpans<Source>,
        clean: DisjointSpans<Source>,
    ) -> Result<Self> {
        if [deleted.clock(), borrowable.clock(), clean.clock()]
            .iter()
            .any(|&clock| clock != bundle.clock)
        {
            return Err(Error::ClockMismatch);
        }
        for span in deleted
            .spans()
            .iter()
            .chain(clean.spans())
            .chain(borrowable.spans())
        {
            if !bundle.extent().contains(*span)? {
                return Err(Error::OutOfBounds);
            }
        }
        for span in borrowable.spans() {
            if !deleted.contains(*span)? {
                return Err(Error::Invalid("borrowable ranges must be deleted"));
            }
        }
        let blocked_handles = deleted.difference(&borrowable)?;
        for span in clean.spans() {
            if blocked_handles.intersects(*span)? {
                return Err(Error::DirtyHandle);
            }
        }
        Ok(Self {
            bundle,
            deleted,
            clean,
            blocked_handles,
        })
    }
    pub fn bundle(&self) -> &ChannelBundle {
        &self.bundle
    }
    pub fn deleted(&self) -> &DisjointSpans<Source> {
        &self.deleted
    }
    pub fn clean(&self) -> &DisjointSpans<Source> {
        &self.clean
    }
    pub fn retained(&self, span: SourceRange) -> Result<()> {
        if !self.bundle.extent().contains(span)? {
            return Err(Error::OutOfBounds);
        }
        if self.deleted.intersects(span)? {
            return Err(Error::Invalid("retained material intersects delete"));
        }
        Ok(())
    }
    pub fn handle(&self, span: SourceRange) -> Result<()> {
        self.handle_with_explicit_clean(span, false)
    }
    pub(crate) fn handle_with_explicit_clean(
        &self,
        span: SourceRange,
        explicit: bool,
    ) -> Result<()> {
        if !self.bundle.extent().contains(span)? {
            return Err(Error::OutOfBounds);
        }
        if !explicit && (self.blocked_handles.intersects(span)? || !self.clean.contains(span)?) {
            return Err(Error::DirtyHandle);
        }
        Ok(())
    }
}
