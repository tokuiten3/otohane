use super::{PassCache, TrackTimingActivity};
use crate::pass::{
    analysis::LoadedAnalysis,
    dialogue_gaps::merge_source_spans,
    se_program::{self, SeTimingEvidence},
    se_spacing_activity::{channel_active_from_levels, derive_spacing_activity},
};
use crate::util::invalid;
use otohane_io::{
    envelope_levels::{read_verified_levels_with_registry, read_verified_levels_with_window},
    observation_cache::ObservationCache,
    observations::{pause_quiet_from_levels, pause_window_frames},
    work::{PreparationContext, PreparedTrack, Work},
};
use otohane_plan::{
    edit_v3::{ReadyEditLedgerV3, SegmentKindV3},
    interval::DisjointSpans,
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    time::Source,
};

use std::{io, path::Path};

#[derive(Debug, Clone)]
pub(in crate::pass) struct ObservedEditTiming {
    pub(super) pause_quiet: DisjointSpans<Source>,
    pub(super) channel_active: DisjointSpans<Source>,
}

impl TrackTimingActivity {
    pub(in crate::pass) fn evidence<'a>(
        &'a self,
        archive: &'a LoadedAnalysis,
    ) -> SeTimingEvidence<'a> {
        SeTimingEvidence {
            cue_candidates: archive
                .coverage
                .as_ref()
                .map(|c| &c.document.cue_candidates),
            acoustics: archive.acoustics.as_ref(),
            spacing_audible: self.spacing.as_ref().map(|spacing| &spacing.audible),
        }
    }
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
        source_sha256: ContentHash::parse_hex(source.sha256()).map_err(invalid)?,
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

pub(in crate::pass) fn prepare_track_timing(
    track: &PreparedTrack,
    _work: &Work,
    archive: &LoadedAnalysis,
    ready: &ReadyEditLedgerV3,
    cache: &PassCache,
    context: Option<&PreparationContext>,
    pause_bounds: bool,
) -> io::Result<TrackTimingActivity> {
    let spacing_needed =
        se_program::needs_spacing_activity(track, track.snapshot.source_binding().clock().rate())?;
    let Some(acoustics) = archive
        .acoustics
        .as_ref()
        .filter(|_| pause_bounds || spacing_needed)
    else {
        return Ok(TrackTimingActivity {
            raw_pause_quiet: None,
            spacing: None,
        });
    };
    let snapshot = &track.snapshot;
    let pause_key = pause_quiet_key(snapshot)?;
    let observed = if let Some(observed) = cache.pause_quiet.get_ready(&pause_key) {
        observed
    } else {
        cache.pause_quiet.get_or_try_init(pause_key, || {
            observe_edit_timing(snapshot, &track.edit_audio, context)
        })?
    };
    let performance = merge_source_spans(
        observed.pause_quiet.clock(),
        ready
            .ledger()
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
    )?;
    let spacing = spacing_needed
        .then(|| {
            derive_spacing_activity(
                acoustics,
                &observed.pause_quiet,
                &observed.channel_active,
                &performance,
            )
        })
        .transpose()?;
    Ok(TrackTimingActivity {
        raw_pause_quiet: Some(observed),
        spacing,
    })
}
