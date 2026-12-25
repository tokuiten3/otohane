use crate::{
    interval::{DisjointSpans, SourceRange},
    time::Source,
    timeline::TimelineIr,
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
    let clock = evidence.coverage.clock();
    DisjointSpans::new(clock, borrowable)?
        .intersection(&evidence.coverage)?
        .intersection(&base_ir.cal10_handle_windows(clock)?)?
        .difference(&evidence.excluded)
}
