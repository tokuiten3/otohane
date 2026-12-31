use super::VoicePlanner;
use crate::pass::{
    dialogue_gaps::merge_source_spans,
    se_program::{self, SeInputs},
    se_spacing_activity::{channel_active_from_levels, derive_spacing_activity},
};
use crate::util::invalid;
use otohane_io::{
    envelope_levels::{read_verified_levels_with_registry, read_verified_levels_with_window},
    observation_cache::ObservationCache,
    observations::{pause_quiet_from_levels, pause_window_frames},
    work::PreparationContext,
};
use otohane_plan::{
    edit_v3::SegmentKindV3,
    interval::DisjointSpans,
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    time::Source,
};

use std::{io, path::Path, sync::Arc};

#[derive(Debug, Clone)]
pub(super) struct ObservedEditTiming {
    pub(super) pause_quiet: DisjointSpans<Source>,
    pub(super) channel_active: DisjointSpans<Source>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct PauseQuietKey {
    source_sha256: ContentHash,
    clock_id: u64,
    sample_rate: u32,
    window_frames: u32,
    extent_start: i64,
    extent_end: i64,
}

fn pause_quiet_key(snapshot: &InputSnapshot) -> io::Result<PauseQuietKey> {
    let source = snapshot.source_binding();
    let extent = snapshot.bundle().extent();
    Ok(PauseQuietKey {
        source_sha256: source.sha256(),
        clock_id: source.clock().id(),
        sample_rate: source.clock().rate().hz(),
        window_frames: pause_window_frames(source.clock().rate().hz())?,
        extent_start: extent.start().value(),
        extent_end: extent.end().value(),
    })
}

fn observe_edit_timing(
    snapshot: &InputSnapshot,
    path: &Path,
    context: Option<&PreparationContext>,
) -> io::Result<ObservedEditTiming> {
    let audio = snapshot
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("edit audio is absent"))?;
    let window = pause_window_frames(audio.clock().rate().hz())?;
    let levels = match context {
        Some(context) => {
            let cache = context.observation_cache().clone();
            read_verified_levels_with_registry(
                path,
                audio.sha256(),
                &cache,
                |_| Ok(window),
                context.verified_sources(),
            )?
        }
        None => {
            let cache = ObservationCache::discover();
            read_verified_levels_with_window(path, audio.sha256(), &cache, |_| Ok(window))?
        }
    };
    let extent = snapshot.bundle().extent();
    Ok(ObservedEditTiming {
        pause_quiet: pause_quiet_from_levels(audio, extent, &levels)?,
        channel_active: channel_active_from_levels(audio, extent, &levels)?,
    })
}

impl VoicePlanner<'_> {
    pub(super) fn needs_spacing(self) -> io::Result<bool> {
        se_program::needs_spacing_activity(
            self.track,
            self.track.snapshot.source_binding().clock().rate(),
        )
    }

    pub(super) fn observed_timing(self) -> io::Result<Arc<ObservedEditTiming>> {
        let snapshot = &self.track.snapshot;
        let key = pause_quiet_key(snapshot)?;
        if let Some(observed) = self.cache.pause_quiet.get_ready(&key) {
            return Ok(observed);
        }
        self.cache.pause_quiet.get_or_try_init(key, || {
            observe_edit_timing(snapshot, &self.track.edit_audio, self.context)
        })
    }

    pub(super) fn performance_spans(self) -> io::Result<DisjointSpans<Source>> {
        let ledger = self.ready.ledger();
        merge_source_spans(
            ledger.binding().clock(),
            ledger
                .resolved_segments()
                .filter_map(|(segment, range)| {
                    matches!(
                        segment.kind,
                        SegmentKindV3::Use { ref performance_lines, .. }
                            if !performance_lines.is_empty()
                    )
                    .then_some(range)
                })
                .collect(),
        )
    }

    pub(super) fn spacing_audible(self) -> io::Result<Option<DisjointSpans<Source>>> {
        if !self.needs_spacing()? {
            return Ok(None);
        }
        let Some(acoustics) = &self.archive.acoustics else {
            return Ok(None);
        };
        let observed = self.observed_timing()?;
        derive_spacing_activity(
            acoustics,
            &observed.pause_quiet,
            &observed.channel_active,
            &self.performance_spans()?,
        )
        .map(Some)
    }

    pub(super) fn se_inputs<'s>(
        &'s self,
        spacing_audible: Option<&'s DisjointSpans<Source>>,
    ) -> SeInputs<'s> {
        SeInputs {
            track: self.track,
            ready: self.ready,
            dialogue_positions: &self.archive.analysis.dialogue_positions,
            cue_candidates: self.archive.cue_candidates(),
            acoustics: self.archive.acoustics.as_ref(),
            spacing_audible,
        }
    }
}
