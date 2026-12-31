use super::{
    pauses::{collect_pause_targets, wait_drops},
    stopped, PassCache,
};
use crate::pass::{
    acoustics::LoadedAcoustics,
    analysis::{load_analysis, LoadedAnalysis},
    dialogue_gaps::{frame_list, merge_source_spans},
    se_program::{self, PlannedSe},
    VoicePassError,
};
use crate::util::invalid;
use otohane_io::work::{PreparationContext, PreparedTrack, Work};
use otohane_plan::{
    clean_handles::derive_clean_handles_from_ranges,
    edit_v3::{plan_voice_v3, ReadyEditLedgerV3, VoicePlanInput},
    gain_plan::GainPlan,
    interval::DisjointSpans,
    pause_bounds::PausePlan,
    se::GainDb,
    snapshot::ContentHash,
    time::{Clock, Program, SourceFrame},
    timeline::{Cal10Evidence, TimelineIr},
};
use otohane_render::voice_build::VoiceBuildError;
use std::{collections::BTreeSet, io, path::Path};

#[derive(Clone, Copy)]
pub(in crate::pass) struct VoicePlanner<'a> {
    pub track: &'a PreparedTrack,
    pub work: &'a Work,
    pub archive: &'a LoadedAnalysis,
    pub ready: &'a ReadyEditLedgerV3,
    pub program_clock: Clock<Program>,
    pub cache: &'a PassCache,
    pub context: Option<&'a PreparationContext>,
}

pub(super) struct PlannedVoice {
    pub pauses: PausePlan,
    pub overlap: BTreeSet<String>,
    se_splits_done: bool,
}

pub(crate) struct LanePlan {
    pub ir: TimelineIr,
    pub quiet: Vec<[i64; 2]>,
    pub edges: Option<otohane_io::timeline_v3::EdgeEvidence>,
}

pub(crate) fn lane_plan(
    track: &PreparedTrack,
    work: &Work,
    root: &Path,
    id: ContentHash,
    ready: &ReadyEditLedgerV3,
    program_clock: Clock<Program>,
    cache: &PassCache,
) -> Result<LanePlan, VoicePassError> {
    let archive = load_analysis(root, &track.snapshot, id)?;
    let planner = VoicePlanner {
        track,
        work,
        archive: &archive,
        ready,
        program_clock,
        cache,
        context: None,
    };
    let voice = planner.plan_track(GainDb::unity())?;
    let quiet = match &archive.acoustics {
        Some(acoustics) => planner.lane_quiet(acoustics)?,
        None => vec![],
    };
    let ir = planner.with_fades(voice.pauses.ir, &voice.overlap)?;
    Ok(LanePlan {
        ir,
        quiet,
        edges: archive
            .acoustics
            .map(|a| [a.measured, a.quiet, a.protected]),
    })
}

impl VoicePlanner<'_> {
    pub(in crate::pass) fn program(
        self,
        voice_gain: GainDb,
        gain: Option<&GainPlan>,
    ) -> Result<PlannedSe, VoiceBuildError> {
        let not_run = VoiceBuildError::NotRun;
        let voice = self.plan_track(voice_gain).map_err(stopped)?;
        let spacing_audible = self.spacing_audible().map_err(not_run)?;
        let evidence = self.se_evidence(spacing_audible.as_ref());
        let positions = &self.archive.analysis.dialogue_positions;
        let mut ir = voice.pauses.ir;
        if !voice.se_splits_done {
            let splits =
                se_program::interior_se_splits(self.track, self.ready, &ir, positions, evidence)
                    .map_err(not_run)?;
            if !splits.is_empty() {
                ir = self.voice_ir(voice_gain, splits).map_err(stopped)?;
            }
        }
        let mut program = se_program::plan(self.track, self.ready, ir, gain, positions, evidence)
            .map_err(not_run)?;
        program.ir = self
            .with_fades(program.ir, &voice.overlap)
            .map_err(|error| {
                if self.ready.ledger().seam_crossfades().is_empty() {
                    stopped(error)
                } else {
                    not_run(error)
                }
            })?;
        Ok(program)
    }

    pub(in crate::pass) fn check_se(self) -> io::Result<()> {
        let spacing_audible = self.spacing_audible()?;
        let evidence = self.se_evidence(spacing_audible.as_ref());
        let positions = &self.archive.analysis.dialogue_positions;
        let plan = |split_points| {
            let input = VoicePlanInput {
                split_points,
                ..self.confirmed_input(GainDb::unity())
            };
            plan_voice_v3(&self.track.snapshot, self.ready, input).map_err(invalid)
        };
        let mut ir = plan(vec![])?;
        let splits =
            se_program::interior_se_splits(self.track, self.ready, &ir, positions, evidence)?;
        if !splits.is_empty() {
            ir = plan(splits)?;
        }
        se_program::validate_for_check(self.track, self.ready, &ir, positions, evidence)
    }

    pub(super) fn plan_track(self, gain: GainDb) -> io::Result<PlannedVoice> {
        let Self {
            track,
            archive,
            ready,
            ..
        } = self;
        let positions = &archive.analysis.dialogue_positions;
        let targets = track.script.pause_targets()?;
        let Some(acoustics) = archive
            .acoustics
            .as_ref()
            .filter(|_| self.work.pause_bounds().is_some() || !targets.is_empty())
        else {
            if !targets.is_empty() {
                return Err(invalid(
                    "script pause or transition requires measured voice timing",
                ));
            }
            return Ok(PlannedVoice {
                pauses: PausePlan {
                    ir: self.voice_ir(gain, vec![])?,
                    kept: vec![],
                },
                overlap: BTreeSet::new(),
                se_splits_done: false,
            });
        };
        let spacing_audible = self.spacing_audible()?;
        let observed = self.observed_timing()?;
        let (split_points, source_targets, overlap_starts) =
            collect_pause_targets(&targets, ready, positions)?;
        let ir = self.voice_ir(gain, split_points)?;
        let speech = merge_source_spans(
            observed.pause_quiet.clock(),
            archive
                .analysis
                .source_asr
                .as_deref()
                .unwrap_or_default()
                .iter()
                .map(|seg| seg.range)
                .chain(positions.values().flatten().copied())
                .collect(),
        )?;
        let pause_quiet = observed
            .pause_quiet
            .intersection(&acoustics.measured)
            .and_then(|measured| measured.difference(&speech))
            .map_err(invalid)?;
        let overlap = ir
            .items()
            .iter()
            .filter_map(|item| item.voice())
            .filter(|clip| overlap_starts.contains(&clip.source().start().value()))
            .map(|clip| clip.id().to_owned())
            .collect();
        let mut pauses =
            self.plan_pauses(&ir, &source_targets, &pause_quiet, &acoustics.protected)?;
        if ready.ledger().binding().voice().speaker.is_none() {
            let splits = se_program::se_split_points(
                track,
                ready,
                &pauses.ir,
                positions,
                self.se_evidence(spacing_audible.as_ref()),
            )?;
            pauses.split_voice_at(&splits).map_err(invalid)?;
        }
        Ok(PlannedVoice {
            pauses,
            overlap,
            se_splits_done: true,
        })
    }

    fn confirmed_input(self, gain: GainDb) -> VoicePlanInput {
        VoicePlanInput {
            program_clock: self.program_clock,
            clean: match &self.archive.acoustics {
                Some(acoustics) => acoustics.confirmed_clean.clone(),
                None => DisjointSpans::empty(self.track.snapshot.bundle().clock()),
            },
            split_points: vec![],
            gain,
            seam_requests: vec![],
        }
    }

    fn voice_ir(self, gain: GainDb, split_points: Vec<SourceFrame>) -> io::Result<TimelineIr> {
        let plan = |input| plan_voice_v3(&self.track.snapshot, self.ready, input).map_err(invalid);
        let mut input = VoicePlanInput {
            split_points,
            ..self.confirmed_input(gain)
        };
        let Some(evidence) = self
            .archive
            .acoustics
            .as_ref()
            .and_then(|acoustics| acoustics.clean_evidence.as_ref())
        else {
            return plan(input);
        };
        let base = plan(input.clone())?;
        let clean = derive_clean_handles_from_ranges(
            evidence,
            wait_drops(self.ready).collect(),
            &base,
            &self.work.resolved_settings.editing.fade,
        )
        .map_err(invalid)?;
        if clean.spans().is_empty() {
            return Ok(base);
        }
        input.clean = input.clean.union(&clean).map_err(invalid)?;
        plan(input)
    }

    pub(super) fn with_fades(
        self,
        ir: TimelineIr,
        overlap: &BTreeSet<String>,
    ) -> io::Result<TimelineIr> {
        let overrides = self.ready.ledger().crossfade_overrides();
        match &self.archive.acoustics {
            Some(acoustics) => ir.with_cal10_fades(
                Cal10Evidence {
                    measured: &acoustics.measured,
                    quiet: &acoustics.quiet,
                    protected: &acoustics.protected,
                },
                overrides,
                overlap,
                &self.work.resolved_settings.editing.fade,
            ),
            None => ir.with_seam_crossfades(overrides),
        }
        .map_err(invalid)
    }

    fn lane_quiet(self, acoustics: &LoadedAcoustics) -> io::Result<Vec<[i64; 2]>> {
        self.needs_spacing()?;
        let observed = self.observed_timing()?;
        let performances = self.performance_spans()?;
        let safe = acoustics
            .quiet
            .intersection(&acoustics.measured)
            .and_then(|s| s.difference(&acoustics.protected))
            .and_then(|s| s.intersection(&observed.pause_quiet))
            .and_then(|s| s.difference(&observed.channel_active))
            .and_then(|s| s.difference(&performances))
            .map_err(invalid)?;
        Ok(frame_list(&safe))
    }
}
