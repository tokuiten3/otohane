use std::{
    collections::{btree_map::Entry, BTreeMap, BTreeSet},
    fs, io,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::Arc,
};

use otohane_foundation::single_flight::SingleFlight;

use otohane_io::{
    build_artifacts::BuildId,
    script::Script,
    snapshot::hash_path,
    work::{expand_track_path, PreparationContext, PreparedTrack, Track, Work},
};
use otohane_plan::{
    edit_v3::VoicePlanInput,
    interval::DisjointSpans,
    se::GainDb,
    snapshot::{AudioRole, ContentHash},
};
use otohane_render::cutcheck::script::RecordedScriptMatch;

use super::util::InvalidResultExt;
use crate::{
    pass::{
        self, edit, PassCache, VoicePassError, VoicePassOptions, VoicePassOutcome, WorkGainTrack,
    },
    workflow::{OutcomeReason, Status},
};

mod exchange;
mod executor;
mod inputs;
mod preparation;
mod publication;
mod track;
mod voices;
mod voices_gain;

use inputs::{
    build_input_failure, default_plan, gain_tracks, is_track_pattern, latest_analysis,
    unresolved_companions,
};
use publication::{PendingBuild, PublicationStaging};

use super::{
    arguments::{Arguments, Command, HELP},
    audition_se, invalid,
    recording::{program_clock, PreparationPolicy, Settings},
    report::{Report, TrackResult},
    se_divergence,
    state::{
        self, maybe_read, read_json, store_path, write_json, AnalysisReference, Attempt,
        EditReference, Published,
    },
};

const DEFAULT_JOBS: usize = 2;

type ObservationSources = BTreeMap<PathBuf, ContentHash>;

fn observation_sources(
    tracks: &[&Track],
) -> io::Result<(ObservationSources, Vec<BTreeSet<ContentHash>>)> {
    let mut paths = BTreeMap::new();
    let sources = tracks
        .iter()
        .map(|track| {
            track
                .lanes()
                .into_iter()
                .map(|lane| match paths.entry(lane.audio.edit) {
                    Entry::Occupied(entry) => Ok(*entry.get()),
                    Entry::Vacant(entry) => {
                        let sha256 = hash_path(entry.key())?;
                        Ok(*entry.insert(sha256))
                    }
                })
                .collect()
        })
        .collect::<io::Result<_>>()?;
    Ok((paths, sources))
}

fn effective_jobs(requested: Option<NonZeroUsize>, selected: usize) -> NonZeroUsize {
    let jobs = requested.map(NonZeroUsize::get).unwrap_or_else(|| {
        std::thread::available_parallelism()
            .map(NonZeroUsize::get)
            .unwrap_or(1)
            .min(DEFAULT_JOBS)
    });
    NonZeroUsize::new(jobs.min(selected)).unwrap_or(NonZeroUsize::MIN)
}

static EDIT_CHECK_COMPUTATIONS: AtomicU64 = AtomicU64::new(0);
static EDIT_CHECK_CACHE_HITS: AtomicU64 = AtomicU64::new(0);

fn reset_runner_metrics() {
    EDIT_CHECK_COMPUTATIONS.store(0, Ordering::Relaxed);
    EDIT_CHECK_CACHE_HITS.store(0, Ordering::Relaxed);
    otohane_io::snapshot::reset_preparation_io_stats();
    otohane_io::envelope_levels::reset_stats();
    otohane_io::observation_cache::reset_sync_stats();
}

#[cfg(debug_assertions)]
fn write_runner_metrics() -> io::Result<()> {
    let Some(path) = std::env::var_os("OTOHANE_TEST_CACHE_METRICS").filter(|p| !p.is_empty())
    else {
        return Ok(());
    };
    let preparation = otohane_io::snapshot::preparation_io_stats();
    let envelope = otohane_io::envelope_levels::stats();
    let sync = otohane_io::observation_cache::sync_stats();
    let metrics = serde_json::json!({
        "edit_check_computations": EDIT_CHECK_COMPUTATIONS.load(Ordering::Relaxed),
        "edit_check_cache_hits": EDIT_CHECK_CACHE_HITS.load(Ordering::Relaxed),
        "preparation_hash_calls": preparation.hash_calls,
        "preparation_hash_bytes": preparation.hash_bytes,
        "preparation_decoded_frames": preparation.decoded_frames,
        "envelope_measurements": envelope.measurements,
        "envelope_cache_hits": envelope.cache_hits,
        "sync_measurements": sync.measurements,
        "sync_cache_hits": sync.cache_hits,
    });
    let bytes = serde_json::to_vec(&metrics).map_err(invalid)?;
    otohane_persistence::atomic_write_bytes(
        Path::new(&path),
        &bytes,
        otohane_persistence::FilePublicationOptions::default(),
    )
    .map(drop)
    .map_err(io::Error::from)
}

#[cfg(not(debug_assertions))]
fn write_runner_metrics() -> io::Result<()> {
    Ok(())
}

pub(super) enum TrackCommand {
    Analyze,
    Build,
    Check,
    Status,
    Excerpt,
    Transcript,
}

pub(super) fn run(
    args: Arguments,
    command: TrackCommand,
    config: &std::sync::Arc<otohane_foundation::config::ProjectConfig>,
) -> Result<Report, VoicePassError> {
    reset_runner_metrics();
    let work_root = fs::canonicalize(&args.work)?;
    let mut work = if args.intake {
        Work::load_for_intake(&work_root, &args.tracks)?
    } else {
        match &args.audio {
            Some(audio) => Work::load_final_excerpt(&work_root, &args.tracks[0], audio)?,
            None => match Work::load(&work_root) {
                Ok(work) => work,
                Err(error) if args.command == Command::Build && args.intake_analysis.is_some() => {
                    let intake_work = Work::load_for_intake(&work_root, &args.tracks)
                        .map_err(|_| invalid(error.to_string()))?;
                    return Ok(build_input_failure(
                        &args,
                        &intake_work,
                        &VoicePassError::from(error),
                    ));
                }
                Err(error) => return Err(error.into()),
            },
        }
    };
    if args.profile.is_none() && work.project.hash != config.hash {
        return Err(invalid("project settings changed while loading work").into());
    }
    work.project = config.clone();
    if let Some(profile) = &config.profile {
        work.profile = otohane_io::work::Profile::Explicit(profile.clone());
    }
    let settings = match Settings::open().and_then(|settings| {
        if args.command == Command::Build {
            settings.require_soundcraft()?;
        }
        Ok(settings)
    }) {
        Ok(settings) => settings,
        Err(error) if args.command == Command::Build => {
            return Ok(build_input_failure(
                &args,
                &work,
                &VoicePassError::from(error),
            ));
        }
        Err(error) => return Err(error.into()),
    };
    let selected = work
        .tracks
        .iter()
        .filter(|track| args.tracks.is_empty() || args.tracks.contains(&track.name))
        .collect::<Vec<_>>();
    if selected.is_empty() || (!args.tracks.is_empty() && selected.len() != args.tracks.len()) {
        return Err(invalid("指定したトラックが作品にありません").into());
    }
    if args.command == Command::Check
        && !args.check_build_reports.is_empty()
        && args.check_build_reports.len() != selected.len()
    {
        return Err(invalid(
            "--build-report には対象トラックごとの公開済みbuildを一つずつ指定してください",
        )
        .into());
    }
    if let Some(path) = &args.asr_transcript {
        if args.audio.is_some() {
            if !path.symlink_metadata()?.is_file() {
                return Err(invalid("--asr-transcript requires a single regular file").into());
            }
        } else {
            let mut paths = BTreeSet::new();
            for lane in selected.iter().flat_map(|track| track.lanes()) {
                let file = inputs::track_file(Some(path), &lane, "transcript.json", true)?
                    .expect("provided transcript path");
                if !paths.insert(file) {
                    return Err(
                        invalid("--asr-transcript requires a distinct file per lane").into(),
                    );
                }
            }
        }
    }
    if selected.len() > 1
        && [&args.edit, &args.map, &args.drop_heard]
            .into_iter()
            .filter_map(|path| path.as_deref())
            .any(|path| !is_track_pattern(path))
    {
        return Err(invalid(
            "複数トラックの --edit / --map / --drop-heard にはフォルダかトラック別のパターンを指定してください",
        )
        .into());
    }
    let audition_cache = (args.command == Command::Check
        && args.check_build_reports.is_empty()
        && work.se_labels.is_some())
    .then(|| audition_se::Cache::load(args.audition_cache.as_deref()))
    .transpose()?;
    let _lock = (args.command == Command::Build
        || (args.command == Command::Check && !args.check_build_reports.is_empty()))
    .then(|| {
        state::lock_work_run_in(
            &state::normalize_output_path(&work.output)?,
            work.state_dir_name(),
        )
    })
    .transpose()?;
    let staging = (args.command == Command::Build && !args.draft)
        .then(|| PublicationStaging::create_in(&work.output, work.state_dir_name()))
        .transpose()?;
    let _timing = otohane_render::build_timing::install();
    let jobs = if args.command == Command::Build
        && !args.draft
        && selected.len() > 1
        && work.resolved_settings.editing.voice.target_lufs.is_some()
        && !work.gain_reference_path().exists()
    {
        NonZeroUsize::MIN
    } else {
        effective_jobs(args.jobs, selected.len())
    };
    let cloud_sources = (args.command == Command::Analyze
        && jobs.get() > 1
        && settings
            .acquisition
            .as_ref()
            .is_some_and(|route| route.cloud_asr_selected()))
    .then(|| observation_sources(&selected))
    .transpose()?;
    let observation_order = match &cloud_sources {
        Some((_, sources)) => otohane_foundation::execution::ObservationOrder::by_sources(sources),
        None => otohane_foundation::execution::ObservationOrder::new(),
    };
    let analysis_base = if args.command == Command::Analyze {
        args.out
            .clone()
            .ok_or_else(|| invalid("--out is required"))?
    } else {
        args.analysis
            .clone()
            .unwrap_or_else(|| work.output.join(work.state_dir_name()).join("analysis"))
    };
    let mut runner = Runner {
        command,
        analysis_base,
        args: &args,
        work_root: &work_root,
        work: &work,
        settings: &settings,
        audition_cache: audition_cache.as_ref(),
        prepared: SingleFlight::default(),
        preparation: PreparationContext::new(None),
        pass_cache: PassCache::default(),
        checked_edits: SingleFlight::default(),
        checked_voice_tracks: SingleFlight::default(),
        voice_work: SingleFlight::default(),
        requested_builds: BTreeMap::new(),
        staging,
        observation_sources: cloud_sources.as_ref().map(|(paths, _)| paths),
    };
    runner.requested_builds = runner.validate_build_report_routes(&selected)?;
    if args.command == Command::Build && !args.draft {
        for track in &selected {
            write_json(
                &runner.attempt_path(track),
                &Attempt {
                    status: Status::Incomplete,
                    reasons: vec![OutcomeReason::BuildUnfinished],
                    error: None,
                },
            )?;
        }
    }
    let attempts = if args.command == Command::Status {
        selected
            .iter()
            .map(|track| maybe_read(&runner.attempt_path(track)))
            .collect::<io::Result<Vec<_>>>()?
    } else {
        vec![None; selected.len()]
    };
    let compare_se = selected.len() > 1 && matches!(args.command, Command::Status | Command::Check);
    let mut se_levels = Vec::new();
    let mut tracks = Vec::new();
    let execution = executor::execute_ordered(
        &selected,
        jobs,
        |index, track| {
            let _observation =
                otohane_foundation::execution::track_observation_guard(&observation_order, index);
            let attempt = attempts[index].as_ref();
            let mut computed = runner
                .track(track, attempt)
                .unwrap_or_else(|error| ComputedTrack {
                    result: TrackResult::failed(
                        track,
                        args.command,
                        &error,
                        error.to_string(),
                        attempt.cloned(),
                    ),
                    pending_analysis: vec![],
                    pending_build: None,
                });
            if args.command == Command::Check {
                computed.result.reasons.extend(
                    work.unused_marker_tracks(&work_root, track)
                        .into_iter()
                        .map(|(speaker,path)| OutcomeReason::EditFinding {
                            track: track.name.clone(),
                            blocking: false,
                            finding: serde_json::json!({"kind": "unused_marker_track", "speaker":speaker, "path": path.to_string_lossy()}),
                        }),
                );
            }
            if args.command == Command::Build && computed.result.artifacts.is_empty() {
                computed.result.acceptance_inspection =
                    runner.fallback_inspection(track, &computed.result.reasons);
            }
            computed
        },
        |index, computed| {
            let track = selected[index];
            let mut result = runner.commit_track(track, computed)?;
            if args.draft {
                let mut not_enforced = vec![
                    "listening_completion",
                    "post_gain_drop_clearance",
                    "publication_verification",
                ];
                if !track.voices.is_empty() {
                    not_enforced.extend(["speaker_quality_checks", "single_retained_take"]);
                }
                result.draft = Some(serde_json::json!({
                    "promotable":false, "cache":"disabled", "not_enforced":not_enforced
                }));
            }
            if compare_se {
                se_levels.extend(runner.published_se_levels(track, &result)?);
            }
            tracks.push(result);
            Ok::<_, VoicePassError>(())
        },
    );
    match execution {
        Ok(()) => {}
        Err(executor::ExecutionError::Commit(error)) => return Err(error),
        Err(executor::ExecutionError::Panic(payload)) => std::panic::resume_unwind(payload),
    }
    drop(runner);
    let mut report = Report::from_tracks(args.command.stage(), tracks);
    let cross_track_diff_lu = if work.is_v1() {
        Some(work.resolved_settings.qc.cross_track_diff_lu)
    } else {
        config.settings.cross_track_diff_lu
    };
    report.se_cross_track_findings =
        se_divergence::find_with_limit(&se_levels, cross_track_diff_lu);
    if args.command == Command::Check && args.check_build_reports.is_empty() {
        report.inputs = Some(super::report::Inputs {
            edit: selected
                .iter()
                .map(|track| super::report::InputAudio::read(&track.name, &track.audio.edit, None))
                .collect::<io::Result<_>>()?,
            references: work
                .references
                .iter()
                .map(super::report::InputAudio::reference)
                .collect::<io::Result<_>>()?,
        });
    }
    write_runner_metrics()?;
    Ok(report)
}

impl ComputedTrack {
    fn from_result(result: TrackResult) -> Self {
        Self {
            result,
            pending_analysis: vec![],
            pending_build: None,
        }
    }
}

#[derive(Clone)]
struct PreparedEntry {
    track: Arc<PreparedTrack>,
    policy: PreparationPolicy,
}

struct Companion {
    track: Arc<PreparedTrack>,
    id: ContentHash,
    plan: VoicePlanInput,
    edit: Arc<edit::CheckedEdit>,
}

struct ComputedTrack {
    result: TrackResult,
    pending_analysis: Vec<PendingAnalysis>,
    pending_build: Option<PendingBuild>,
}

struct PendingAnalysis {
    root: PathBuf,
    project: String,
    id: ContentHash,
    intake: bool,
}

struct Runner<'a> {
    command: TrackCommand,
    analysis_base: PathBuf,
    args: &'a Arguments,
    work_root: &'a Path,
    work: &'a Work,
    settings: &'a Settings,
    audition_cache: Option<&'a audition_se::Cache>,
    prepared: SingleFlight<String, PreparedEntry>,
    preparation: PreparationContext,
    pass_cache: PassCache,
    checked_edits: SingleFlight<EditCheckKey, edit::CheckedEdit>,
    requested_builds: BTreeMap<String, BuildId>,
    checked_voice_tracks: SingleFlight<String, voices::CheckedVoiceTrack>,
    voice_work: SingleFlight<(), voices::VoiceWork>,
    staging: Option<PublicationStaging>,
    observation_sources: Option<&'a ObservationSources>,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct EditCheckKey {
    track: String,
    snapshot: ContentHash,
    analysis: ContentHash,
    archive: ContentHash,
    ledger: ContentHash,
    drop_heard: Option<ContentHash>,
    catalog: ContentHash,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_send_sync<T: Send + Sync>() {}

    #[test]
    fn parallel_work_shared_values_are_thread_safe() {
        assert_send_sync::<PreparedTrack>();
        assert_send_sync::<edit::CheckedEdit>();
        assert_send_sync::<PreparationContext>();
        assert_send_sync::<PassCache>();
        assert_send_sync::<otohane_io::observation_cache::ObservationCache>();
        assert_send_sync::<otohane_render::build_cache::BuildCache>();
        assert_send_sync::<Runner<'static>>();
    }
}
