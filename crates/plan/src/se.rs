use crate::{
    bundle::MediaAsset,
    interval::{AssetRange, ProgramRange},
    time::{Asset, Clock, ProgramFrame, SampleRate},
    Error, Result,
};

const CONTINUOUS_FADE_MS: i64 = 68;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SePlacementId(String);
impl SePlacementId {
    pub fn new(value: impl Into<String>) -> Result<Self> {
        let value = value.into();
        if value.trim().is_empty() {
            return Err(Error::Invalid("empty SE placement id"));
        }
        Ok(Self(value))
    }
    pub fn for_layer(cue: &str, layer: usize) -> Self {
        Self(format!("se:{cue}:{layer}"))
    }
    pub fn cue_and_layer(id: &str) -> Option<(&str, usize)> {
        let (cue, layer) = id.strip_prefix("se:")?.rsplit_once(':')?;
        Some((cue, layer.parse().ok()?))
    }
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GainDb(f64);
impl GainDb {
    pub fn new(db: f64) -> Result<Self> {
        if !db.is_finite() || !10_f64.powf(db / 20.0).is_finite() || 10_f64.powf(db / 20.0) == 0.0 {
            return Err(Error::Invalid("nonfinite gain"));
        }
        Ok(Self(db))
    }
    pub fn unity() -> Self {
        Self(0.0)
    }
    pub fn db(self) -> f64 {
        self.0
    }
}
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Pan(f64);
impl Eq for Pan {}
impl Pan {
    pub fn new(value: f64) -> Result<Self> {
        if !value.is_finite() || !(-1.0..=1.0).contains(&value) {
            return Err(Error::Invalid("pan outside [-1,1]"));
        }
        Ok(Self(if value == 0.0 { 0.0 } else { value }))
    }
    pub fn center() -> Self {
        Self(0.0)
    }
    pub fn value(self) -> f64 {
        self.0
    }
}

pub fn resampled_length(samples: i64, input: SampleRate, output: SampleRate) -> Result<i64> {
    if samples <= 0 {
        return Err(Error::Invalid("empty resample range"));
    }
    let numerator = (samples as i128)
        .checked_mul(output.hz() as i128)
        .ok_or(Error::Overflow)?;
    let denominator = input.hz() as i128;
    let result = numerator
        .checked_add(denominator - 1)
        .ok_or(Error::Overflow)?
        / denominator;
    i64::try_from(result).map_err(|_| Error::Overflow)
}
pub fn resampled_offset(samples: i64, input: SampleRate, output: SampleRate) -> Result<i64> {
    if samples < 0 {
        return Err(Error::OutOfBounds);
    }
    let result = (samples as i128)
        .checked_mul(output.hz() as i128)
        .ok_or(Error::Overflow)?
        / input.hz() as i128;
    i64::try_from(result).map_err(|_| Error::Overflow)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeAsset {
    clock: Clock<Asset>,
    media: MediaAsset,
}
impl SeAsset {
    pub fn new(clock: Clock<Asset>, media: MediaAsset) -> Result<Self> {
        if clock.rate() != media.rate() {
            return Err(Error::ClockMismatch);
        }
        Ok(Self { clock, media })
    }
    pub fn clock(&self) -> Clock<Asset> {
        self.clock
    }
    pub fn media(&self) -> &MediaAsset {
        &self.media
    }
    pub fn extent(&self) -> AssetRange {
        AssetRange::from_values(self.clock, 0, self.media.frames()).expect("SE asset invariant")
    }
}
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Playback {
    Once,
    Repeat,
}

pub fn continuous_fade_frames(rate: SampleRate, limit: i64) -> i64 {
    let target = i64::from(rate.hz()) * CONTINUOUS_FADE_MS / 1000;
    rate.floor_to_exact_milliseconds(target.min(limit.max(0)))
}

#[derive(Debug, Clone, PartialEq)]
pub struct SePlacement {
    id: SePlacementId,
    asset: SeAsset,
    source: AssetRange,
    program: ProgramRange,
    playback: Playback,
    period_frames: i64,
    fade_in_frames: i64,
    fade_out_frames: i64,
    gain: GainDb,
    pan: Pan,
}
impl SePlacement {
    pub fn once(
        id: SePlacementId,
        asset: SeAsset,
        source: AssetRange,
        start: ProgramFrame,
        gain: GainDb,
        pan: Pan,
    ) -> Result<Self> {
        check_placement_gain(gain)?;
        if !asset.extent().contains(source)? {
            return Err(Error::OutOfBounds);
        }
        let len = resampled_length(source.len(), source.clock().rate(), start.clock().rate())?;
        let program = ProgramRange::new(start, start.checked_add(len)?)?;
        Ok(Self {
            id,
            asset,
            source,
            program,
            playback: Playback::Once,
            period_frames: len,
            fade_in_frames: 0,
            fade_out_frames: 0,
            gain,
            pan,
        })
    }
    pub fn repeat(
        id: SePlacementId,
        asset: SeAsset,
        source: AssetRange,
        program: ProgramRange,
        gain: GainDb,
        pan: Pan,
    ) -> Result<Self> {
        check_placement_gain(gain)?;
        if !asset.extent().contains(source)? {
            return Err(Error::OutOfBounds);
        }
        let period_frames =
            resampled_length(source.len(), source.clock().rate(), program.clock().rate())?;
        Ok(Self {
            id,
            asset,
            source,
            program,
            playback: Playback::Repeat,
            period_frames,
            fade_in_frames: 0,
            fade_out_frames: 0,
            gain,
            pan,
        })
    }
    pub fn id(&self) -> &SePlacementId {
        &self.id
    }
    pub fn asset(&self) -> &SeAsset {
        &self.asset
    }
    pub fn source(&self) -> AssetRange {
        self.source
    }
    pub fn program(&self) -> ProgramRange {
        self.program
    }
    pub fn playback(&self) -> Playback {
        self.playback
    }
    pub fn period_frames(&self) -> i64 {
        self.period_frames
    }
    pub fn with_linear_fades(mut self, fade_in: i64, fade_out: i64) -> Result<Self> {
        if fade_in < 0 || fade_out < 0 {
            return Err(Error::OutOfBounds);
        }
        if self.playback == Playback::Once && (fade_in != 0 || fade_out != 0) {
            return Err(Error::Invalid("only continuous SE has placement fades"));
        }
        let mut limit = self.program.len().min(self.period_frames);
        if fade_in > 0 && fade_out > 0 {
            limit /= 2;
        }
        let rate = self.program.clock().rate();
        self.fade_in_frames = rate.floor_to_exact_milliseconds(fade_in.min(limit));
        self.fade_out_frames = rate.floor_to_exact_milliseconds(fade_out.min(limit));
        Ok(self)
    }
    pub fn fade_in_frames(&self) -> i64 {
        self.fade_in_frames
    }
    pub fn fade_out_frames(&self) -> i64 {
        self.fade_out_frames
    }
    pub fn loop_offset_frames(&self) -> i64 {
        let length = self.program.len();
        let tail = length % self.period_frames;
        if length > self.period_frames && tail > 0 {
            (self.fade_out_frames - tail).max(0)
        } else {
            0
        }
    }
    pub fn segment_count(&self) -> i64 {
        let first = (self.period_frames - self.loop_offset_frames()).min(self.program.len());
        let remaining = self.program.len() - first;
        1 + remaining / self.period_frames + i64::from(remaining % self.period_frames != 0)
    }

    pub fn playback_segments(&self) -> impl Iterator<Item = SePlaybackSegment> + '_ {
        let end = self.program.end().value();
        let mut program_start = self.program.start().value();
        let mut source_offset = self.loop_offset_frames();
        (0..self.segment_count()).map(move |iteration| {
            let frames = (self.period_frames - source_offset).min(end - program_start);
            let segment = SePlaybackSegment {
                iteration,
                program_start,
                source_offset,
                frames,
            };
            program_start += frames;
            source_offset = 0;
            segment
        })
    }

    pub(crate) fn shifted_by(&self, offset: i64) -> Result<Self> {
        let mut shifted = self.clone();
        shifted.program = ProgramRange::new(
            self.program.start().checked_add(offset)?,
            self.program.end().checked_add(offset)?,
        )?;
        Ok(shifted)
    }
    pub fn gain(&self) -> GainDb {
        self.gain
    }
    pub fn pan(&self) -> Pan {
        self.pan
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SePlaybackSegment {
    pub iteration: i64,
    pub program_start: i64,
    pub source_offset: i64,
    pub frames: i64,
}

fn check_placement_gain(gain: GainDb) -> Result<()> {
    if crate::gain_plan::quantize(gain.db())? != gain.db() {
        return Err(Error::Invalid(
            "SE placement gain is outside the 0.1 dB grid",
        ));
    }
    Ok(())
}
