use super::{Cue, Layer, ResolvedDuration};
use crate::{
    gain_plan::GainPlan,
    interval::ProgramRange,
    se::{continuous_fade_frames, resampled_length, resampled_offset, GainDb, SePlacement},
    time::{ProgramFrame, SampleRate},
    Error, Result,
};

pub(super) struct ResolvedLayer<'a> {
    input: &'a Layer,
    head_offset: i64,
    period: i64,
    gain: GainDb,
    fades: [i64; 2],
}

impl<'a> ResolvedLayer<'a> {
    pub(super) fn new(
        input: &'a Layer,
        cue: &Cue,
        duration: ResolvedDuration,
        rate: SampleRate,
        gain_plan: Option<&GainPlan>,
    ) -> Result<Self> {
        if !(0..input.source.len()).contains(&input.semantic_offset)
            || input.layer_offset < 0
            || !input.asset.extent().contains(input.source)?
        {
            return Err(Error::OutOfBounds);
        }
        let source_rate = input.source.clock().rate();
        let head_offset = resampled_offset(input.semantic_offset, source_rate, rate)?;
        let period = resampled_length(input.source.len(), source_rate, rate)?;
        let gain = gain_plan.map_or(Ok(GainDb::unity()), |gain| {
            gain.se_gain(cue.word_gain.db(), input.gain.db())
        })?;
        let fades = match duration {
            ResolvedDuration::Once => [0, 0],
            ResolvedDuration::Until { .. } => cue
                .continuous_fades
                .map(|frames| frames.unwrap_or_else(|| continuous_fade_frames(rate, i64::MAX))),
        };
        if fades.iter().any(|&frames| frames < 0) {
            return Err(Error::OutOfBounds);
        }
        Ok(Self {
            input,
            head_offset,
            period,
            gain,
            fades,
        })
    }

    pub(super) fn range(&self, anchor: ProgramFrame, stop: Option<i64>) -> Result<ProgramRange> {
        let start = anchor
            .checked_add(self.input.layer_offset)?
            .checked_add(-self.head_offset)?;
        let end = match stop {
            Some(stop) => anchor.clock().at(stop)?,
            None => start.checked_add(self.period)?,
        };
        ProgramRange::new(start, end)
    }

    pub(super) fn place(&self, anchor: ProgramFrame, stop: Option<i64>) -> Result<SePlacement> {
        let range = self.range(anchor, stop)?;
        let id = self.input.id.clone();
        let asset = self.input.asset.clone();
        let source = self.input.source;
        let pan = self.input.pan;
        if stop.is_none() {
            SePlacement::once(id, asset, source, range.start(), self.gain, pan)
        } else {
            let [fade_in, fade_out] = self.fades;
            SePlacement::repeat(id, asset, source, range, self.gain, pan)?
                .with_linear_fades(fade_in, fade_out)
        }
    }
}
