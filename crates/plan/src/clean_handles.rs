use crate::{
    interval::{DisjointSpans, SourceRange},
    time::Source,
    timeline::{Cal10FadeConfig, TimelineIr},
    Error, Result,
};

pub struct CleanHandleEvidence {
    coverage: DisjointSpans<Source>,
    excluded: DisjointSpans<Source>,
}

impl CleanHandleEvidence {
    pub fn new(
        extent: SourceRange,
        coverage: DisjointSpans<Source>,
        excluded: DisjointSpans<Source>,
    ) -> Result<Self> {
        for ranges in [&coverage, &excluded] {
            if ranges.clock() != extent.clock() {
                return Err(Error::ClockMismatch);
            }
            for &span in ranges.spans() {
                if !extent.contains(span)? {
                    return Err(Error::OutOfBounds);
                }
            }
        }
        Ok(Self { coverage, excluded })
    }
}

pub fn derive_clean_handles_from_ranges(
    evidence: &CleanHandleEvidence,
    borrowable: Vec<SourceRange>,
    base_ir: &TimelineIr,
) -> Result<DisjointSpans<Source>> {
    derive_clean_handles_from_ranges_with_fade(
        evidence,
        borrowable,
        base_ir,
        &Cal10FadeConfig::default(),
    )
}

pub fn derive_clean_handles_from_ranges_with_fade(
    evidence: &CleanHandleEvidence,
    borrowable: Vec<SourceRange>,
    base_ir: &TimelineIr,
    fade_config: &Cal10FadeConfig,
) -> Result<DisjointSpans<Source>> {
    let clock = evidence.coverage.clock();
    DisjointSpans::new(clock, borrowable)?
        .intersection(&evidence.coverage)?
        .intersection(&base_ir.cal10_handle_windows_with_config(clock, fade_config)?)?
        .difference(&evidence.excluded)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
        se::GainDb,
        time::{Clock, SampleRate},
        timeline::{ClipRequest, ItemRequest},
    };
    use std::sync::Arc;

    #[test]
    fn clean_handles_follow_configured_fade_lengths() {
        let rate = SampleRate::new(48_000).expect("rate");
        let source = Clock::new(1, rate).expect("source clock");
        let program = Clock::new(2, rate).expect("program clock");
        let raw = MediaAsset::new(
            MediaId::new("edit").expect("id"),
            rate,
            60_000,
            Channels::Mono,
        )
        .expect("asset");
        let bundle = ChannelBundle::new(source, raw, None, None).expect("bundle");
        let span = |a, b| SourceRange::from_values(source, a, b).expect("span");
        let extent = span(0, 60_000);
        let gap = DisjointSpans::new(source, vec![span(20_000, 35_000)]).expect("gap");
        let known = DisjointSpans::new(source, vec![extent]).expect("known");
        let empty = DisjointSpans::empty(source);
        let material = Arc::new(
            SourceMaterial::new_with_borrowable_deletions(
                bundle,
                gap.clone(),
                gap.clone(),
                gap.clone(),
            )
            .expect("material"),
        );
        let left = ItemRequest::Voice(
            ClipRequest::new(
                "left",
                material.clone(),
                span(10_000, 20_000),
                GainDb::unity(),
            )
            .expect("left"),
        );
        let right = ItemRequest::Voice(
            ClipRequest::new("right", material, span(35_000, 45_000), GainDb::unity())
                .expect("right"),
        );
        let ir = TimelineIr::new(program, vec![left, right], vec![], vec![]).expect("ir");
        let evidence = CleanHandleEvidence::new(extent, known, empty).expect("evidence");

        let default_handles =
            derive_clean_handles_from_ranges(&evidence, vec![span(20_000, 35_000)], &ir)
                .expect("default handles");
        let asmr_fade = Cal10FadeConfig {
            nondialogue_crossfade_ms: 200.0,
            ..Cal10FadeConfig::default()
        };
        let asmr_handles = derive_clean_handles_from_ranges_with_fade(
            &evidence,
            vec![span(20_000, 35_000)],
            &ir,
            &asmr_fade,
        )
        .expect("asmr handles");

        assert_ne!(default_handles, asmr_handles);
        assert_eq!(
            asmr_handles,
            ir.cal10_handle_windows_with_config(source, &asmr_fade)
                .expect("asmr windows")
        );
    }
}
