use std::{
    cell::{OnceCell, RefCell},
    collections::BTreeMap,
    fs, io,
    path::Path,
    sync::Arc,
};

use otohane_dsp::loudness::{measure_blocks, BlockLoudness, LoudnessBlock};
use otohane_io::{audio::Pcm24File, timeline};
use otohane_plan::{
    decisions::{Id, Severity},
    measurement::{
        MeasurementContext, MeasurementContextInput, MeasurementResult, MeasurementState,
        RenderBinding, RenderScope,
    },
    observation::MethodIdentity,
    se::{Playback, SePlacement},
    snapshot::{ContentHash, InputSnapshot},
    timeline::TimelineIr,
};
use otohane_render::soundcraft::native::{
    render::{IsolatedSeRenderer, ProjectionRender, WavReadback},
    session::MediaRecord,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::{invalid, region_id};
use crate::build_timing::{self, TimingStage};
use crate::dialogue_qc::DialogueEvidence;
use crate::physical_qc::{finding, method_identity, OUTPUT_CHANNELS, OUTPUT_RATE};
mod levels;
mod source;
mod voice;
pub use levels::{LevelMetrics, LoudnessRatio, RatioBasis};

const WINDOW: i64 = OUTPUT_RATE as i64 * 4 / 10;
const HOP: i64 = OUTPUT_RATE as i64 / 10;
const WEIGHTS: [f64; OUTPUT_CHANNELS] = [1.0; OUTPUT_CHANNELS];
pub const SE_TRANSITION_IN_SILENCE: &str = "se_transition_in_silence";

#[derive(Debug, PartialEq, Serialize)]
pub struct SePlacementMetric {
    pub program_frames: [i64; 2],
    pub mixed_windows: usize,
    pub windows_excluded_by_overlap: usize,
    pub isolated: Option<IsolatedPcm>,
    #[serde(flatten)]
    pub levels: LevelMetrics,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IsolatedPcm {
    pub origin_frame: i64,
    pub region_ids: Vec<String>,
    pub wav_sha256: String,
}

struct Bus {
    samples: Arc<Pcm24File>,
    level: BlockLoudness,
    pcm_sha256: ContentHash,
    origin: i64,
}

impl Bus {
    fn read(path: &Path, output: &WavReadback, frames: i64, origin: i64) -> io::Result<Self> {
        let sha = ContentHash::parse_hex(&output.wav_sha256).map_err(invalid)?;
        let mut meter =
            otohane_dsp::loudness::LoudnessMeter::new(&WEIGHTS, OUTPUT_RATE).map_err(invalid)?;
        let wave = Pcm24File::scan(path, sha, |_, _, data| meter.consume(data).map_err(invalid))?;
        Self::from_pcm(
            Arc::new(wave),
            meter.finish().map_err(invalid)?,
            output,
            frames,
            origin,
        )
    }

    fn from_pcm(
        samples: Arc<Pcm24File>,
        level: BlockLoudness,
        output: &WavReadback,
        frames: i64,
        origin: i64,
    ) -> io::Result<Self> {
        let info = samples.info;
        if info.sample_rate != OUTPUT_RATE
            || info.channels as usize != OUTPUT_CHANNELS
            || i64::try_from(info.frames).ok() != Some(frames)
        {
            return Err(invalid(
                "SE loudness needs the exact program PCM24 stereo bus",
            ));
        }

        let pcm_sha256 = ContentHash::parse_hex(&output.pcm_sha256).map_err(invalid)?;
        Ok(Self {
            samples,
            level,
            pcm_sha256,
            origin,
        })
    }

    fn span(&self, window: &LoudnessBlock) -> [i64; 2] {
        [
            self.origin + window.start_frame as i64,
            self.origin + window.end_frame as i64,
        ]
    }

    fn range(&self, [start, end]: [i64; 2]) -> std::ops::Range<usize> {
        (start - self.origin) as usize..(end - self.origin) as usize
    }

    fn event(&self, [start, end]: [i64; 2]) -> io::Result<LoudnessBlock> {
        let frames = end - start;
        if !(1..=WINDOW).contains(&frames) {
            return Err(invalid("short SE event exceeds one loudness window"));
        }
        // Pad only before the event. Rescale the mean power to the exact span.
        let prefix = vec![0.0; (WINDOW - frames) as usize * OUTPUT_CHANNELS];
        let pcm = self.samples.read(self.range([start, end]))?;
        let measured =
            measure_blocks([prefix.as_slice(), &pcm], &WEIGHTS, OUTPUT_RATE).map_err(invalid)?;
        Ok(LoudnessBlock {
            start_frame: start as usize,
            end_frame: end as usize,
            weighted_energy: measured.blocks[0].weighted_energy * WINDOW as f64 / frames as f64,
        })
    }

    fn block_at(&self, [start, end]: [i64; 2]) -> Option<&LoudnessBlock> {
        let index = usize::try_from((start - self.origin) / HOP).ok()?;
        let block = self.level.blocks.get(index)?;
        (self.span(block) == [start, end]).then_some(block)
    }
}

const RECEIPT: &str = "se-qc.json";
const STEMS: &str = "se-stems";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgramPcm {
    snapshot_sha256: String,
    timeline_sha256: String,
    session_sha256: String,
    renderer_sha256: String,
    voice: WavReadback,
    se: WavReadback,
    #[serde(default)]
    isolate_partial_overlap: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    isolated_receipts: Option<BTreeMap<String, ContentHash>>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct IsolatedReceipt {
    placement_id: String,
    program_session_sha256: String,
    origin_frame: i64,
    end_frame: i64,
    region_ids: Vec<String>,
    renderer_binary_sha256: String,
    isolated_session_sha256: ContentHash,
    wav: WavReadback,
}

impl IsolatedReceipt {
    fn matches(
        &self,
        placement: &SePlacement,
        inputs: &ProgramPcm,
        origin: i64,
        stop: i64,
        regions: &[String],
    ) -> bool {
        self.placement_id == placement.id().as_str()
            && self.program_session_sha256 == inputs.session_sha256
            && self.renderer_binary_sha256 == inputs.renderer_sha256
            && self.origin_frame == origin
            && self.end_frame == stop
            && self.region_ids == regions
    }
}

#[derive(Deserialize)]
struct MediaManifest {
    snapshot_sha256: String,
    ir_sha256: String,
    session_sha256: String,
    media: Vec<MediaRecord>,
}

impl ProgramPcm {
    fn from_render(rendered: &ProjectionRender) -> io::Result<Self> {
        let wav = |name: &str| {
            rendered
                .wavs
                .get(name)
                .cloned()
                .ok_or_else(|| invalid(format!("missing {name} WAV readback")))
        };
        Ok(Self {
            snapshot_sha256: rendered.snapshot_sha256.clone(),
            timeline_sha256: rendered.ir_sha256.clone(),
            session_sha256: rendered.session_sha256.clone(),
            renderer_sha256: rendered.soundcraft.binary_sha256.clone(),
            voice: wav("voice")?,
            se: wav("se")?,
            isolate_partial_overlap: true,
            isolated_receipts: None,
        })
    }

    fn conditions(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            (
                "contract".into(),
                "CAL-22/CAL-23/CAL-24/CAL-25/CAL-26".into(),
            ),
            (
                "windows".into(),
                "400 ms / 100 ms; overlap at least half; K weighted; exact event fallback".into(),
            ),
            ("voice_pcm_sha256".into(), self.voice.pcm_sha256.clone()),
            (
                "pcm_identity".into(),
                "SoundCraft packed PCM24 readback".into(),
            ),
        ])
    }
}

pub fn archive_se_levels(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    rendered: &ProjectionRender,
    soundcraft: &Path,
    binary: &Path,
    dialogue: Option<&DialogueEvidence<'_>>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    archive_se_levels_with_voice(
        snapshot,
        ir,
        rendered,
        soundcraft,
        binary,
        dialogue,
        (None, None),
    )
}

pub(crate) fn archive_se_levels_with_voice(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    rendered: &ProjectionRender,
    soundcraft: &Path,
    binary: &Path,
    dialogue: Option<&DialogueEvidence<'_>>,
    (voice, limit): (
        Option<(&crate::physical_qc::IdentifiedPcm<'_>, ContentHash)>,
        Option<f64>,
    ),
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    if ir.se().is_empty() {
        return Ok(vec![]);
    }
    let mut inputs = ProgramPcm::from_render(rendered)?;
    let isolated = OnceCell::new();
    let receipts = RefCell::new(BTreeMap::new());
    let measured = measure(
        snapshot,
        ir,
        &inputs,
        soundcraft,
        &rendered.media,
        dialogue,
        voice,
        limit,
        |placement, span| {
            let renderer = isolated
                .get_or_init(|| {
                    IsolatedSeRenderer::open_for_projection(binary, soundcraft, rendered)
                })
                .as_ref()
                .map_err(invalid)?;
            let (bus, proof, hash) =
                isolate(renderer, placement, span, ir.length(), soundcraft, &inputs)?;
            receipts
                .borrow_mut()
                .insert(placement.id().as_str().to_owned(), hash);
            Ok((bus, proof))
        },
    )?;
    inputs.isolated_receipts = Some(receipts.into_inner());
    fs::write(
        soundcraft.join(RECEIPT),
        serde_json::to_vec_pretty(&inputs).map_err(invalid)?,
    )?;
    Ok(measured)
}

pub fn check_archived_se_levels(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    soundcraft: &Path,
    dialogue: Option<&DialogueEvidence<'_>>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    check_archived_se_levels_with_limit(snapshot, ir, soundcraft, dialogue, None)
}

pub fn check_archived_se_levels_with_limit(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    soundcraft: &Path,
    dialogue: Option<&DialogueEvidence<'_>>,
    limit: Option<f64>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    if ir.se().is_empty() {
        return Ok(vec![]);
    }
    let inputs: ProgramPcm =
        serde_json::from_slice(&fs::read(soundcraft.join(RECEIPT))?).map_err(invalid)?;
    let manifest: MediaManifest =
        serde_json::from_slice(&fs::read(soundcraft.join("render-manifest.json"))?)
            .map_err(invalid)?;
    if manifest.snapshot_sha256 != inputs.snapshot_sha256
        || manifest.ir_sha256 != inputs.timeline_sha256
        || manifest.session_sha256 != inputs.session_sha256
    {
        return Err(invalid("SE source manifest refers to a different program"));
    }
    let session_matches = OnceCell::new();
    measure(
        snapshot,
        ir,
        &inputs,
        soundcraft,
        &manifest.media,
        dialogue,
        None,
        limit,
        |placement, span| {
            let receipts = inputs.isolated_receipts.as_ref().ok_or_else(|| {
                invalid("legacy SE stem receipt does not identify its placement or session")
            })?;
            let expected = receipts
                .get(placement.id().as_str())
                .ok_or_else(|| invalid("no bound SE stem receipt for this placement"))?;
            let session = session_matches.get_or_init(|| {
                otohane_render::soundcraft::native::session::file_sha256(
                    &soundcraft.join("session/program.scraft"),
                )
            });
            if session.as_ref().ok() != Some(&inputs.session_sha256) {
                return Err(invalid(
                    "archived SE program session differs from the receipt",
                ));
            }
            let path = stem_base(soundcraft, placement);
            let bytes = fs::read(path.with_extension("json"))?;
            if receipt_hash(&bytes) != *expected {
                return Err(invalid(
                    "archived SE stem receipt hash differs from the program receipt",
                ));
            }
            let receipt: IsolatedReceipt = serde_json::from_slice(&bytes).map_err(invalid)?;
            let (origin, stop, regions) = isolated_scope(placement, span, ir.length())?;
            if !receipt.matches(placement, &inputs, origin, stop, &regions) {
                return Err(invalid(
                    "archived SE stem identifies a different placement or session",
                ));
            }
            let bus = Bus::read(
                &path.with_extension("wav"),
                &receipt.wav,
                stop - origin,
                origin,
            )?;
            Ok((
                bus,
                isolated_proof(origin, receipt.region_ids, &receipt.wav),
            ))
        },
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "SE measurements use separate program, source media and isolated-bus evidence"
)]
fn measure(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    inputs: &ProgramPcm,
    soundcraft: &Path,
    media: &[MediaRecord],
    dialogue: Option<&DialogueEvidence<'_>>,
    verified_voice: Option<(&crate::physical_qc::IdentifiedPcm<'_>, ContentHash)>,
    limit: Option<f64>,
    isolate: impl Fn(&SePlacement, [i64; 2]) -> io::Result<(Bus, IsolatedPcm)>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    let timeline = timeline::encode(snapshot, ir)?.sha256;
    if inputs.snapshot_sha256 != snapshot.identity().to_hex()
        || inputs.timeline_sha256 != timeline.to_hex()
        || ir.clock().rate().hz() != OUTPUT_RATE
    {
        return Err(invalid("SE measurements refer to a different program"));
    }
    let meter = method_identity("se-placement-level").map_err(invalid)?;
    let binding = RenderBinding::new(snapshot, ir, timeline).map_err(invalid)?;
    let make_context = |pcm, conditions, placement: &SePlacement| {
        context(&binding, pcm, &meter, conditions, placement)
    };
    let read = |name: &str, wave: &WavReadback| {
        Bus::read(
            &soundcraft.join(format!("{name}.wav")),
            wave,
            ir.length(),
            0,
        )
        .map_err(|error| format!("{name} PCM could not be verified ({:?})", error.kind()))
    };
    let voice_bus = if let Some((wave, hash)) = verified_voice {
        if ContentHash::parse_hex(&inputs.voice.wav_sha256).map_err(invalid)? != hash {
            return Err(invalid("verified voice PCM belongs to another render"));
        }
        Bus::from_pcm(
            wave.file()
                .ok_or_else(|| invalid("missing voice file"))?
                .clone(),
            wave.loudness
                .clone()
                .ok_or_else(|| invalid("missing voice loudness"))?,
            &inputs.voice,
            ir.length(),
            0,
        )
        .map_err(|error| error.to_string())
    } else {
        read("voice", &inputs.voice)
    };
    let voice = voice_bus.and_then(|bus| {
        voice::VoiceActivity::new(snapshot, ir, bus, dialogue).map_err(|error| error.to_string())
    });
    let (se, voice) = match voice.and_then(|voice| read("se", &inputs.se).map(|se| (se, voice))) {
        Ok(buses) => buses,
        Err(reason) => {
            let expected_se = ContentHash::parse_hex(&inputs.se.pcm_sha256).map_err(invalid)?;
            return ir
                .se()
                .iter()
                .map(|placement| {
                    let mut conditions = inputs.conditions();
                    conditions.insert("pcm_state".into(), "expected from recorded render".into());
                    let context = make_context(expected_se, conditions, placement)?;
                    unmeasured(context, reason.clone())
                })
                .collect();
        }
    };
    let placements = ir.se();
    let (mut starts, mut ends): (Vec<_>, Vec<_>) = placements
        .iter()
        .map(|p| {
            let [start, end] = range(p);
            (start, end)
        })
        .unzip();
    starts.sort_unstable();
    ends.sort_unstable();
    // A measurement window can extend beyond the placement at either end.
    let clear = |[start, end]: [i64; 2], own: [i64; 2]| {
        let overlaps = starts.partition_point(|&s| s < end) - ends.partition_point(|&e| e <= start);
        overlaps == usize::from(own[0] < end && start < own[1])
    };
    let sources = source::measure_sources(placements, ir.length(), media, soundcraft);
    let transitions = voice.silent_transitions(placements);
    placements
        .iter()
        .zip(sources)
        .zip(transitions)
        .map(|((placement, source), transitions)| {
            let placement_id = placement.id().as_str();
            let span = range(placement);
            let source::PlacementSource {
                medium,
                windows,
                levels: source_levels,
            } = source;
            let event = windows.event;
            let mixed_windows = windows.iter().filter(|&window| clear(window, span)).count();
            let excluded = windows.iter().count() - mixed_windows;
            let isolated = (excluded > 0 && (inputs.isolate_partial_overlap || mixed_windows == 0))
                .then(|| isolate(placement, span));
            let mut conditions = inputs.conditions();
            conditions.insert("mixed_windows".into(), mixed_windows.to_string());
            conditions.insert("windows_excluded_by_overlap".into(), excluded.to_string());
            if let Some(source) = medium {
                conditions.insert("source_wav_sha256".into(), source.content_sha256.clone());
            }
            conditions.insert(
                "voice_activity".into(),
                if dialogue.is_some() {
                    "retained speech and relative floor"
                } else {
                    "retained voice and relative acoustic gate"
                }
                .into(),
            );
            if let Some(Ok((bus, audit))) = &isolated {
                conditions.insert("isolated_wav_sha256".into(), audit.wav_sha256.clone());
                conditions.insert("isolated_origin_frame".into(), bus.origin.to_string());
            }
            let pcm = isolated
                .as_ref()
                .and_then(|result| result.as_ref().ok())
                .map_or(se.pcm_sha256, |(bus, _)| bus.pcm_sha256);
            let context = make_context(pcm, conditions, placement)?;
            let (bus, proof) = match isolated {
                Some(Ok((ref bus, ref audit))) => (bus, Some(audit.clone())),
                Some(Err(error)) => {
                    return unmeasured(
                        context,
                        format!("配置別 SE PCM の測定に失敗しました ({error})"),
                    );
                }
                None => (&se, None),
            };
            let zero = (proof.is_some() || clear(span, span))
                .then(|| bus.samples.silent(bus.range(span)))
                .transpose()?;
            let source = match source_levels {
                Ok(source) => source,
                Err(error) => {
                    return unmeasured(context, format!("SE 原素材の測定に失敗しました ({error})"));
                }
            };
            let at = |bus: &Bus, window| {
                if event {
                    bus.event(window)
                } else {
                    bus.block_at(window)
                        .copied()
                        .ok_or_else(|| invalid("SE or voice measurement window is missing"))
                }
            };
            let observations = source
                .windows
                .into_iter()
                .map(
                    |source::SourceWindow {
                         span: window,
                         energy,
                     }| {
                        let rendered = (proof.is_some() || clear(window, span))
                            .then(|| at(bus, window).map(|block| block.weighted_energy))
                            .transpose()?;
                        Ok(levels::Window {
                            span: window,
                            source: energy,
                            rendered,
                            speech: voice.at(window, event)?,
                        })
                    },
                )
                .collect::<io::Result<Vec<_>>>();
            let observations = match observations {
                Ok(observations) => observations,
                Err(error) => return unmeasured(context, error.to_string()),
            };
            let mut policy = levels::assess(
                &observations,
                span,
                voice.reference_lufs,
                zero,
                placement.playback() == Playback::Repeat,
                event,
            );
            policy.add_local_voice(
                voice.local_lufs(span),
                &observations,
                limit.unwrap_or(levels::MAX_LOCAL_VOICE_DIFF_LU),
            );
            if let Some(reason) = source.mostly_silent {
                policy.findings.push(("se_slice_mostly_silent", reason));
            }
            if !transitions.is_empty() {
                policy.findings.push((
                    SE_TRANSITION_IN_SILENCE,
                    format!(
                        "最寄りの声から 0.8 秒を超える継続 SE の境界（{}）",
                        transitions.join("、")
                    ),
                ));
            }
            let findings = policy
                .findings
                .into_iter()
                .map(|(kind, reason)| {
                    finding(
                        &context,
                        &format!("{placement_id}.{kind}"),
                        Severity::Review,
                        reason,
                    )
                    .map_err(invalid)
                })
                .collect::<io::Result<_>>()?;
            let state = MeasurementState::Measured(SePlacementMetric {
                program_frames: span,
                mixed_windows,
                windows_excluded_by_overlap: excluded,
                isolated: proof,
                levels: policy.metric,
            });
            MeasurementResult::new(context, state, findings).map_err(invalid)
        })
        .collect()
}

fn context(
    binding: &RenderBinding<'_>,
    pcm: ContentHash,
    meter: &MethodIdentity,
    conditions: BTreeMap<String, String>,
    placement: &SePlacement,
) -> io::Result<MeasurementContext> {
    let id =
        Id::parse(placement.id().as_str().into()).map_err(|error| invalid(format!("{error:?}")))?;
    let instance = format!("se.placement.level.{}", id.as_str());
    let target = binding
        .target(pcm, RenderScope::SePlacement(id))
        .map_err(invalid)?;
    MeasurementContext::new(MeasurementContextInput {
        id: instance,
        check_id: "se.placement.level".into(),
        target,
        method: meter.clone(),
        required: true,
        conditions,
    })
    .map_err(invalid)
}

fn unmeasured(
    context: MeasurementContext,
    reason: String,
) -> io::Result<MeasurementResult<SePlacementMetric>> {
    MeasurementResult::new(context, MeasurementState::Unmeasured { reason }, vec![])
        .map_err(invalid)
}

fn isolated_scope(
    placement: &SePlacement,
    [start, end]: [i64; 2],
    frames: i64,
) -> io::Result<(i64, i64, Vec<String>)> {
    let origin = start.saturating_sub(WINDOW).max(0) / HOP * HOP;
    let stop = (end.saturating_add(WINDOW + HOP - 1) / HOP * HOP).min(frames);
    let count = placement.segment_count();
    if usize::try_from(count).map_err(invalid)? > super::MAX_SESSION_REGIONS {
        return Err(invalid("SE expansion exceeds the session region limit"));
    }
    let regions = (0..count)
        .map(|iteration| region_id(placement.id().as_str(), iteration))
        .collect();
    Ok((origin, stop, regions))
}

fn stem_base(root: &Path, placement: &SePlacement) -> std::path::PathBuf {
    let id = Sha256::digest(placement.id().as_str().as_bytes());
    root.join(STEMS).join(format!("{id:x}"))
}

fn isolated_proof(origin: i64, regions: Vec<String>, wave: &WavReadback) -> IsolatedPcm {
    IsolatedPcm {
        origin_frame: origin,
        region_ids: regions,
        wav_sha256: wave.wav_sha256.clone(),
    }
}

fn receipt_hash(bytes: &[u8]) -> ContentHash {
    ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)))
}

fn isolate(
    renderer: &IsolatedSeRenderer,
    placement: &SePlacement,
    span: [i64; 2],
    frames: i64,
    soundcraft: &Path,
    inputs: &ProgramPcm,
) -> io::Result<(Bus, IsolatedPcm, ContentHash)> {
    let (origin, stop, regions) = isolated_scope(placement, span, frames)?;
    let scratch = tempfile::Builder::new()
        .prefix(".otohane-se-qc-")
        .tempdir_in(
            soundcraft
                .parent()
                .ok_or_else(|| invalid("missing SoundCraft parent"))?,
        )?;
    let isolated = renderer
        .render(&regions, origin, stop, &scratch.path().join("se.wav"))
        .map_err(invalid)?;

    let dest = stem_base(soundcraft, placement);
    fs::create_dir_all(soundcraft.join(STEMS))?;
    let receipt = IsolatedReceipt {
        placement_id: placement.id().as_str().to_owned(),
        program_session_sha256: inputs.session_sha256.clone(),
        origin_frame: isolated.origin_frame,
        end_frame: stop,
        region_ids: isolated.region_ids,
        renderer_binary_sha256: isolated.renderer_binary_sha256,
        isolated_session_sha256: ContentHash::parse_hex(&isolated.isolated_session_sha256)
            .map_err(invalid)?,
        wav: isolated.wav,
    };
    if !receipt.matches(placement, inputs, origin, stop, &regions) {
        return Err(invalid(
            "SE renderer returned a different placement or session",
        ));
    }
    let bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
    fs::rename(&isolated.path, dest.with_extension("wav"))?;
    let bus = build_timing::measure(TimingStage::IsolatedSeLoudness, || {
        Bus::read(
            &dest.with_extension("wav"),
            &receipt.wav,
            stop - origin,
            origin,
        )
    })?;
    fs::write(dest.with_extension("json"), &bytes)?;
    let proof = isolated_proof(origin, receipt.region_ids, &receipt.wav);
    Ok((bus, proof, receipt_hash(&bytes)))
}

fn range(placement: &SePlacement) -> [i64; 2] {
    [
        placement.program().start().value(),
        placement.program().end().value(),
    ]
}

#[derive(Clone, Copy)]
struct MeasurementWindows {
    first: [i64; 2],
    hops: i64,
    event: bool,
}

impl MeasurementWindows {
    fn new([start, end]: [i64; 2], frames: i64) -> Self {
        let first = (start - WINDOW / 2 + HOP - 1).max(0) / HOP * HOP;
        let last = (end - WINDOW / 2).min(frames - WINDOW);
        if end - start < WINDOW / 2 || first > last {
            Self {
                first: [start, end],
                hops: 0,
                event: true,
            }
        } else {
            Self {
                first: [first, first + WINDOW],
                hops: (last - first) / HOP,
                event: false,
            }
        }
    }

    fn iter(self) -> impl Iterator<Item = [i64; 2]> {
        let [start, end] = self.first;
        (0..=self.hops).map(move |hop| [start + hop * HOP, end + hop * HOP])
    }
}
