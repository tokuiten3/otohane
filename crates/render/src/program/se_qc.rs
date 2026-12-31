use std::{collections::BTreeMap, io, path::Path, sync::Arc};

use crate::soundcraft::{render::WavReadback, session::MediaRecord};
use otohane_dsp::loudness::{measure_blocks, BlockLoudness, LoudnessBlock};
use otohane_io::audio::Pcm24File;
use otohane_plan::{
    decisions::{Id, Severity},
    measurement::{
        MeasurementContext, MeasurementContextInput, MeasurementResult, MeasurementState,
        RenderBinding, RenderScope,
    },
    observation::MethodIdentity,
    se::SePlacement,
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};

use super::{invalid, region_ids};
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
pub const SE_LEVEL_CHECK: &str = "se.placement.level";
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

mod archive;
pub use archive::{archive_se_levels, check_archived_se_levels};

#[derive(Clone, Copy)]
pub struct SeLevelInputs<'a> {
    pub binding: &'a RenderBinding<'a>,
    pub soundcraft: &'a Path,
    pub dialogue: Option<&'a DialogueEvidence<'a>>,
    pub local_voice_diff_lu: f64,
}

fn measure(
    qc: SeLevelInputs<'_>,
    inputs: &ProgramPcm,
    media: &[MediaRecord],
    verified_voice: Option<&crate::physical_qc::VoiceWav>,
    isolate: impl Fn(&SePlacement, [i64; 2]) -> io::Result<(Bus, IsolatedPcm)>,
) -> io::Result<Vec<MeasurementResult<SePlacementMetric>>> {
    let SeLevelInputs {
        binding,
        soundcraft,
        dialogue,
        local_voice_diff_lu: limit,
    } = qc;
    let ir = binding.ir();
    let snapshot = binding.snapshot();
    let timeline = binding.ir_hash();
    if inputs.snapshot_sha256 != snapshot.identity().to_hex()
        || inputs.timeline_sha256 != timeline.to_hex()
        || ir.clock().rate().hz() != OUTPUT_RATE
    {
        return Err(invalid("SE measurements refer to a different program"));
    }
    let meter = method_identity("se-placement-level").map_err(invalid)?;
    let make_context = |pcm, conditions, placement: &SePlacement| {
        context(binding, pcm, &meter, conditions, placement)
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
    let voice_bus = if let Some(wave) = verified_voice {
        if ContentHash::parse_hex(&inputs.voice.wav_sha256).map_err(invalid)? != wave.wav_sha256 {
            return Err(invalid("verified voice PCM belongs to another render"));
        }
        Bus::from_pcm(
            wave.pcm.file().clone(),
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
    let sources = source::measure_sources(placements, ir.length(), media, soundcraft);
    let transitions = voice.silent_transitions(placements);

    let measurement = Measurement {
        binding,
        inputs,
        meter,
        se,
        voice,
        starts,
        ends,
        has_dialogue: dialogue.is_some(),
        limit,
    };
    placements
        .iter()
        .zip(sources)
        .zip(transitions)
        .map(|((placement, source), transitions)| {
            measurement.measure_placement(placement, source, transitions, &isolate)
        })
        .collect()
}

struct Measurement<'a> {
    binding: &'a RenderBinding<'a>,
    inputs: &'a ProgramPcm,
    meter: MethodIdentity,
    se: Bus,
    voice: voice::VoiceActivity,
    starts: Vec<i64>,
    ends: Vec<i64>,
    has_dialogue: bool,
    limit: f64,
}
impl Measurement<'_> {
    fn clear(&self, [start, end]: [i64; 2], own: [i64; 2]) -> bool {
        let overlaps =
            self.starts.partition_point(|&s| s < end) - self.ends.partition_point(|&e| e <= start);
        overlaps == usize::from(own[0] < end && start < own[1])
    }
    fn measure_placement(
        &self,
        placement: &SePlacement,
        source: source::PlacementSource<'_>,
        transitions: Vec<String>,
        isolate: &impl Fn(&SePlacement, [i64; 2]) -> io::Result<(Bus, IsolatedPcm)>,
    ) -> io::Result<MeasurementResult<SePlacementMetric>> {
        let inputs = self.inputs;
        let voice = &self.voice;
        let limit = self.limit;
        let placement_id = placement.id().as_str();
        let span = range(placement);
        let source::PlacementSource {
            medium,
            windows,
            levels: source_levels,
        } = source;
        let event = windows.is_event();
        let mixed_windows = windows
            .iter()
            .filter(|&window| self.clear(window, span))
            .count();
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
            if self.has_dialogue {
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
            .map_or(self.se.pcm_sha256, |(bus, _)| bus.pcm_sha256);
        let context = context(self.binding, pcm, &self.meter, conditions, placement)?;
        let (bus, proof) = match isolated {
            Some(Ok((ref bus, ref audit))) => (bus, Some(audit.clone())),
            Some(Err(error)) => {
                return unmeasured(
                    context,
                    format!("配置別 SE PCM の測定に失敗しました ({error})"),
                );
            }
            None => (&self.se, None),
        };
        let zero = (proof.is_some() || self.clear(span, span))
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
                    let rendered = (proof.is_some() || self.clear(window, span))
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
            levels::VoiceLevels {
                reference: voice.reference_lufs,
                local: voice.local_lufs(span),
                limit_lu: limit,
            },
            zero,
            placement.playback(),
            event,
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
    }
}
fn context(
    binding: &RenderBinding<'_>,
    pcm: ContentHash,
    meter: &MethodIdentity,
    conditions: BTreeMap<String, String>,
    placement: &SePlacement,
) -> io::Result<MeasurementContext> {
    let id = Id::parse(placement.id().as_str().into()).map_err(invalid)?;
    let instance = format!("{SE_LEVEL_CHECK}.{}", id.as_str());
    let target = binding
        .target(pcm, RenderScope::SePlacement(id))
        .map_err(invalid)?;
    MeasurementContext::new(MeasurementContextInput {
        id: instance,
        check_id: SE_LEVEL_CHECK.into(),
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

fn range(placement: &SePlacement) -> [i64; 2] {
    [
        placement.program().start().value(),
        placement.program().end().value(),
    ]
}

#[derive(Clone, Copy)]
enum MeasurementWindows {
    Event([i64; 2]),
    Rolling { first: i64, hops: i64 },
}
impl MeasurementWindows {
    fn new([start, end]: [i64; 2], frames: i64) -> Self {
        let first = (start - WINDOW / 2 + HOP - 1).max(0) / HOP * HOP;
        let last = (end - WINDOW / 2).min(frames - WINDOW);
        if end - start < WINDOW / 2 || first > last {
            Self::Event([start, end])
        } else {
            Self::Rolling {
                first,
                hops: (last - first) / HOP,
            }
        }
    }
    fn is_event(self) -> bool {
        matches!(self, Self::Event(_))
    }
    fn start(self) -> i64 {
        match self {
            Self::Event([start, _]) => start,
            Self::Rolling { first, .. } => first,
        }
    }
    fn end(self) -> i64 {
        match self {
            Self::Event([_, end]) => end,
            Self::Rolling { first, hops } => first + WINDOW + hops * HOP,
        }
    }
    fn iter(self) -> impl Iterator<Item = [i64; 2]> {
        let (start, end, hops) = match self {
            Self::Event([start, end]) => (start, end, 0),
            Self::Rolling { first, hops } => (first, first + WINDOW, hops),
        };
        (0..=hops).map(move |hop| [start + hop * HOP, end + hop * HOP])
    }
}
