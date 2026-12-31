use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
};

use crate::soundcraft::native::render::ProjectionRender;
use otohane_io::{
    audio::with_verified_audio,
    filesystem::publish_directory,
    timeline,
    work::{PreparedTrack, Work},
};
use otohane_plan::{
    edit_v3::EditLedgerV3,
    measurement::MeasurementResult,
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    timeline::{FadeChoice, TimelineIr},
};

use crate::{
    build_cache::{BuildCache, CacheKind, RenderCacheContext},
    build_timing::{self, TimingStage},
    cutcheck,
    dialogue_qc::{self, DialogueEvidence, DialogueGapMetric},
    gap_qc,
    join_qc::{self, JoinAttenuation},
    onset_qc::{self, OnsetDiagnostic},
    physical_qc::{self, IdentifiedPcm, PhysicalResult, RenderedMix, VoiceWav},
    program::{self, SePlacementMetric, SeRenderReport},
    seam_qc::{self, SeamStep},
    voice_identity, voice_lanes,
};

pub use crate::gap_qc::VoiceGapMetric;

#[derive(Debug, Clone, Default)]
pub struct VoiceBuildRuntime {
    pub cache: RenderCacheContext,
}

#[derive(Default)]
pub struct VoiceQcInputs<'a> {
    pub dialogue: Option<&'a DialogueEvidence<'a>>,
    pub ledger: Option<&'a EditLedgerV3>,
}

#[derive(Debug)]
pub struct VoiceBuildEvidence {
    pub timeline_sha256: ContentHash,
    pub soundcraft: ProjectionRender,
    pub qc: VoiceMeasurements,
    pub se_report: Option<SeRenderReport>,
}

#[derive(Debug)]
pub struct VoiceMeasurements {
    pub physical: Vec<PhysicalResult>,
    pub seams: Vec<MeasurementResult<SeamStep>>,
    pub fade_choices: Vec<MeasurementResult<FadeChoice>>,
    pub seam_gaps: Vec<MeasurementResult<VoiceGapMetric>>,
    pub attenuation: Vec<MeasurementResult<JoinAttenuation>>,
    pub onsets: Vec<MeasurementResult<OnsetDiagnostic>>,
    pub cutcheck: MeasurementResult<crate::AlignmentMetrics>,
    pub cutcheck_script: MeasurementResult<cutcheck::script::ScriptMatch>,
    pub dialogue_gaps: Vec<MeasurementResult<DialogueGapMetric>>,
    pub se_levels: Vec<MeasurementResult<SePlacementMetric>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildStage {
    Gain,
    SoundCraft,
    ProgramProjection,
    Quality,
    Publication,
}

#[derive(Debug)]
pub enum VoiceBuildError {
    NotRun(io::Error),
    Stopped {
        stage: BuildStage,
        source: io::Error,
    },
}

impl VoiceBuildError {
    pub fn into_source(self) -> io::Error {
        match self {
            Self::NotRun(error) | Self::Stopped { source: error, .. } => error,
        }
    }
}

impl std::fmt::Display for VoiceBuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRun(error) => error.fmt(f),
            Self::Stopped { stage, source } => write!(f, "{stage:?}: {source}"),
        }
    }
}

impl std::error::Error for VoiceBuildError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::NotRun(error) | Self::Stopped { source: error, .. } => Some(error),
        }
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Publication accepts separate project, renderer and optional QC evidence"
)]
pub fn render_with_work_and_qc_with_runtime(
    track: &PreparedTrack,
    ir: &TimelineIr,
    work: &Work,
    soundcraft_binary: &Path,
    output: &Path,
    script: Option<cutcheck::script::ScriptMatchInputs<'_>>,
    inputs: VoiceQcInputs<'_>,
    runtime: Option<&VoiceBuildRuntime>,
) -> Result<VoiceBuildEvidence, VoiceBuildError> {
    let snapshot = &track.snapshot;
    let timeline = timeline::encode(snapshot, ir).map_err(VoiceBuildError::NotRun)?;
    let lanes =
        voice_lanes::voice_lanes_for_work(snapshot, work).map_err(VoiceBuildError::NotRun)?;
    let sources = measurement_sources(snapshot, &lanes).map_err(VoiceBuildError::NotRun)?;
    let binary = fs::metadata(soundcraft_binary).map_err(VoiceBuildError::NotRun)?;
    if !binary.is_file() || !otohane_foundation::platform::executable(soundcraft_binary) {
        return Err(VoiceBuildError::NotRun(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "SoundCraft binary must be an executable file",
        )));
    }
    let timeline_sha256 = timeline.sha256;
    let voice_settings_sha256 = runtime
        .and_then(|runtime| runtime.cache.voice_input_sha256.clone())
        .unwrap_or_else(|| snapshot.identity().to_hex());
    let voice_timeline_sha256 = build_timing::measure(TimingStage::VoiceTimelineHash, || {
        voice_identity::voice_timeline_identity(snapshot, ir, &lanes, &voice_settings_sha256)
    })
    .map_err(VoiceBuildError::NotRun)?;
    let cache_context = RenderCacheContext {
        voice_input_sha256: Some(voice_timeline_sha256.to_hex()),
    };
    let measurement_runtime = VoiceBuildRuntime {
        cache: cache_context.clone(),
    };
    let mut stage_started = None;
    publish_render(output, |stage| {
        fs::write(stage.join("timeline.json"), timeline.bytes.as_slice())?;
        let render_root = stage.join("soundcraft");
        let built = build_timing::measure(TimingStage::SoundcraftSession, || {
            program::render_session(
                track,
                ir,
                &lanes,
                soundcraft_binary,
                &render_root,
                timeline_sha256,
                Some(&cache_context),
                |stage| stage_started = Some(stage),
            )
        })?;
        let soundcraft = built.soundcraft;
        let se_report = (!ir.se().is_empty()).then_some(built.se_report);
        stage_started = Some(BuildStage::Quality);
        let wav = |bus: &str| -> io::Result<(PathBuf, ContentHash)> {
            let item = soundcraft
                .wavs
                .get(bus)
                .ok_or_else(|| io::Error::other(format!("missing SoundCraft {bus} bus")))?;
            let expected = ContentHash::parse_hex(&item.wav_sha256).map_err(invalid)?;
            Ok((render_root.join(format!("{bus}.wav")), expected))
        };
        let (mix_path, mix_sha256) = wav("mix")?;
        let (voice_path, voice_sha256) = wav("voice")?;
        let (mix, voice) = read_output_pcm((&mix_path, mix_sha256), (&voice_path, voice_sha256))?;
        let local_voice_diff_lu = Some(work.resolved_settings.qc.local_voice_diff_lu);
        let qc = thread::scope(|scope| {
            let se_levels = scope.spawn(|| {
                build_timing::measure(TimingStage::SeLevelQc, || {
                    program::archive_se_levels(
                        snapshot,
                        ir,
                        &soundcraft,
                        &render_root,
                        soundcraft_binary,
                        inputs.dialogue,
                        (Some(&voice), local_voice_diff_lu),
                    )
                })
            });
            let mut qc = measure_outputs(
                snapshot,
                ir,
                timeline_sha256,
                mix,
                &voice,
                sources,
                script,
                &inputs,
                Some(&measurement_runtime),
            )?;
            qc.se_levels = se_levels.join().expect("SE level QC panicked")?;
            Ok::<_, io::Error>(qc)
        })?;
        stage_started = Some(BuildStage::Publication);
        Ok(VoiceBuildEvidence {
            timeline_sha256,
            soundcraft,
            qc,
            se_report,
        })
    })
    .map_err(|source| match stage_started {
        Some(stage) => VoiceBuildError::Stopped { stage, source },
        None => VoiceBuildError::NotRun(source),
    })
}

fn publish_render<T>(output: &Path, write: impl FnOnce(&Path) -> io::Result<T>) -> io::Result<T> {
    let mut rendered = None;
    publish_directory(output, |stage| {
        rendered = Some(write(stage)?);
        Ok(())
    })?;
    rendered.ok_or_else(|| crate::invalid("missing published render"))
}

#[expect(
    clippy::too_many_arguments,
    reason = "Published measurement accepts separate snapshot, timeline, artifacts and QC evidence"
)]
pub fn measure_published(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_sha256: ContentHash,
    work: &Work,
    mix: (&Path, ContentHash),
    voice: (&Path, ContentHash),
    script: Option<cutcheck::script::ScriptMatchInputs<'_>>,
    inputs: VoiceQcInputs<'_>,
) -> io::Result<VoiceMeasurements> {
    let lanes = voice_lanes::voice_lanes_for_work(snapshot, work)?;
    let sources = measurement_sources(snapshot, &lanes)?;
    let (mix_pcm, voice_pcm) = read_output_pcm(mix, voice)?;
    measure_outputs(
        snapshot, ir, ir_sha256, mix_pcm, &voice_pcm, sources, script, &inputs, None,
    )
}

struct MeasurementSources<'a> {
    edit: &'a voice_lanes::VoiceLane<'a>,
    voice: &'a voice_lanes::VoiceLane<'a>,
}

fn measurement_sources<'a>(
    snapshot: &InputSnapshot,
    lanes: &'a [voice_lanes::VoiceLane<'a>],
) -> io::Result<MeasurementSources<'a>> {
    let edit = lanes
        .iter()
        .find(|lane| lane.audio.role() == AudioRole::Edit)
        .ok_or_else(|| io::Error::other("edit audio is missing"))?;
    let source = lanes
        .iter()
        .find(|lane| lane.audio.media().id() == snapshot.bundle().render_voice().id())
        .ok_or_else(|| io::Error::other("render voice source is missing"))?;
    Ok(MeasurementSources {
        edit,
        voice: source,
    })
}

fn read_output_pcm(
    mix: (&Path, ContentHash),
    voice: (&Path, ContentHash),
) -> io::Result<(RenderedMix, VoiceWav)> {
    thread::scope(|scope| {
        let voice_read = scope.spawn(|| {
            let _timer = build_timing::start(TimingStage::ReadVerifiedPcm24Voice);
            VoiceWav::scan(voice.0, voice.1)
        });
        let mix = {
            let _timer = build_timing::start(TimingStage::ReadVerifiedPcm24Mix);
            RenderedMix::scan(mix.0, mix.1)?
        };
        Ok((
            mix,
            voice_read
                .join()
                .expect("voice WAV verification panicked")?,
        ))
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "Measurements share the same verified outputs and independently selected evidence"
)]
fn measure_outputs(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_sha256: ContentHash,
    mix: RenderedMix,
    voice_wav: &VoiceWav,
    sources: MeasurementSources<'_>,
    script: Option<cutcheck::script::ScriptMatchInputs<'_>>,
    inputs: &VoiceQcInputs<'_>,
    runtime: Option<&VoiceBuildRuntime>,
) -> io::Result<VoiceMeasurements> {
    let dialogue = inputs.dialogue;
    let voice = &voice_wav.pcm;

    thread::scope(|scope| {
        let physical = scope.spawn(move || {
            build_timing::measure(TimingStage::PhysicalQc, || {
                physical_qc::check_physical(snapshot, ir, ir_sha256, &mix, voice)
            })
            .map_err(invalid)
        });
        let seams = scope.spawn(|| {
            let seams = build_timing::measure(TimingStage::SeamQc, || {
                seam_qc::check_voice_seams_with_identity(
                    snapshot,
                    ir,
                    ir_sha256,
                    voice,
                    runtime.and_then(|runtime| runtime.cache.voice_input_sha256.as_deref()),
                )
            })
            .map_err(invalid)?;
            let fade_choices = build_timing::measure(TimingStage::SeamQc, || {
                seam_qc::check_fade_choices(snapshot, ir, ir_sha256, voice)
            })
            .map_err(invalid)?;
            Ok::<_, io::Error>((seams, fade_choices))
        });
        let gaps = scope.spawn(|| {
            let dialogue_gaps = match dialogue {
                Some(evidence) => build_timing::measure(TimingStage::DialogueQc, || {
                    dialogue_qc::check_dialogue_gaps(snapshot, ir, ir_sha256, voice, evidence)
                })?,
                None => vec![dialogue_qc::unmeasured_dialogue_gap(
                    snapshot, ir, ir_sha256, voice,
                )?],
            };
            let seam_gaps = build_timing::measure(TimingStage::GapQc, || {
                gap_qc::check_voice_gaps(snapshot, ir, ir_sha256, voice, inputs.ledger, dialogue)
            })
            .map_err(invalid)?;
            Ok::<_, io::Error>((dialogue_gaps, seam_gaps))
        });
        let cuts = {
            let script_audio = cutcheck::script::ScriptMatchAudio {
                voice: &voice_wav.path,
                voice_wav_sha256: voice_wav.wav_sha256,
                voice_rate: voice.sample_rate(),
                voice_frames: voice.len(),
            };
            measure_cuts(
                snapshot,
                ir,
                ir_sha256,
                sources,
                voice,
                script,
                script_audio,
                runtime,
            )
        };

        let physical = physical.join().expect("physical QC panicked")?;
        let (seams, fade_choices) = seams.join().expect("seam QC panicked")?;
        let (attenuation, onsets, cutcheck, cutcheck_script) = cuts?;
        let (dialogue_gaps, seam_gaps) = gaps.join().expect("gap QC panicked")?;
        let fade_choices =
            crate::fade_review::resolve(fade_choices, &seam_gaps).map_err(invalid)?;
        Ok(VoiceMeasurements {
            physical,
            seams,
            fade_choices,
            seam_gaps,
            attenuation,
            onsets,
            cutcheck,
            cutcheck_script,
            dialogue_gaps,
            se_levels: vec![],
        })
    })
}

type CutMeasurements = (
    Vec<MeasurementResult<JoinAttenuation>>,
    Vec<MeasurementResult<OnsetDiagnostic>>,
    MeasurementResult<crate::AlignmentMetrics>,
    MeasurementResult<cutcheck::script::ScriptMatch>,
);

#[expect(
    clippy::too_many_arguments,
    reason = "Cut measurements reuse separate timeline, source and optional recognition evidence"
)]
fn measure_cuts(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    ir_sha256: ContentHash,
    sources: MeasurementSources<'_>,
    voice: &IdentifiedPcm,
    script: Option<cutcheck::script::ScriptMatchInputs<'_>>,
    script_audio: cutcheck::script::ScriptMatchAudio<'_>,
    runtime: Option<&VoiceBuildRuntime>,
) -> io::Result<CutMeasurements> {
    let (audio, source_path) = (sources.voice.audio, sources.voice.path.as_path());
    let join_plan =
        join_qc::plan_join_attenuation(snapshot, ir, ir_sha256, voice, audio).map_err(invalid)?;
    let onset_plan =
        onset_qc::plan_source_onsets(snapshot, ir, ir_sha256, voice, sources.edit.audio)
            .map_err(invalid)?;
    let cut_plan =
        cutcheck::plan_cut_defects(snapshot, ir, ir_sha256, voice, audio).map_err(invalid)?;
    let voice_pcm_sha256 = voice.sha256().to_hex();
    let cut_cache_key = crate::build_cache::sha256_json(&serde_json::json!({
        "schema":"otohane.voice-cutcheck-measurements.v1",
        "voice_pcm_sha256":voice_pcm_sha256,
        "source_media_sha256":audio.sha256().to_hex(),
        "source_media_id":audio.media().id().as_str(),
        "voice_identity_sha256":runtime
            .and_then(|runtime| runtime.cache.voice_input_sha256.clone())
            .unwrap_or_else(|| ir_sha256.to_hex()),
        "product_code":otohane_foundation::product_code::current(),
    }))?;
    let cut_cache = BuildCache::from_env();
    let cached_cut = cut_cache.as_ref().and_then(|cache| {
        cache
            .load::<crate::AlignmentMetrics>(
                CacheKind::VoiceQc,
                &cut_cache_key,
                "otohane.voice-cutcheck-measurements.v1",
            )
            .ok()
            .map(|hit| hit.value)
    });
    let shared_source = std::ptr::eq(sources.edit, sources.voice);
    let (join_states, shared_onsets, cut_measured) = if join_plan.needs_source()
        || (shared_source && onset_plan.needs_source())
        || cut_plan.needs_source()
    {
        match with_verified_audio(source_path, audio.sha256(), |reader| {
            let join_states =
                build_timing::measure(TimingStage::JoinQc, || join_plan.measure(reader));
            let onsets = shared_source.then(|| {
                build_timing::measure(TimingStage::OnsetQc, || onset_plan.measure(reader))
            });
            reader.seek_frame(0)?;
            let cut_measured = if let Some(metrics) = cached_cut.as_ref() {
                cut_plan
                    .verify_source_geometry(reader)
                    .map(|()| metrics.clone())
            } else {
                build_timing::measure(TimingStage::CutcheckAlignment, || cut_plan.measure(reader))
            };
            Ok((join_states, onsets, cut_measured))
        }) {
            Ok(values) => values,
            Err(error) => (
                join_plan.unavailable(&error),
                shared_source.then(|| onset_plan.unavailable(&error)),
                cut_plan.unavailable(&error),
            ),
        }
    } else {
        (join_plan.no_source(), None, cut_plan.no_source())
    };
    let onset_states = if let Some(onsets) = shared_onsets {
        onsets
    } else if onset_plan.needs_source() {
        with_verified_audio(&sources.edit.path, sources.edit.audio.sha256(), |reader| {
            Ok(build_timing::measure(TimingStage::OnsetQc, || {
                onset_plan.measure(reader)
            }))
        })
        .unwrap_or_else(|error| onset_plan.unavailable(&error))
    } else {
        onset_plan.no_source()
    };
    if let (Some(cache), None, Ok(metrics)) = (&cut_cache, &cached_cut, &cut_measured) {
        let _ = cache.store(
            CacheKind::VoiceQc,
            &cut_cache_key,
            "otohane.voice-cutcheck-measurements.v1",
            &voice_pcm_sha256,
            metrics,
            &[],
        );
    }
    let attenuation = join_plan.bind(join_states).map_err(invalid)?;
    let onsets = onset_plan.bind(onset_states).map_err(invalid)?;
    let cutcheck = build_timing::measure(TimingStage::CutcheckBind, || cut_plan.bind(cut_measured))
        .map_err(invalid)?;
    let cutcheck_script = build_timing::measure(TimingStage::ScriptMatch, || {
        cutcheck::script::check_script_match(
            snapshot,
            ir.length() as f64 / f64::from(ir.clock().rate().hz()),
            &cutcheck,
            script,
            script_audio,
        )
    })
    .map_err(invalid)?;
    Ok((attenuation, onsets, cutcheck, cutcheck_script))
}

fn invalid(error: otohane_plan::Error) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error)
}
