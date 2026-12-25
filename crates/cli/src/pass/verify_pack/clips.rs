use crate::commands::util::InvalidResultExt;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
};

use otohane_io::{
    audio::{with_verified_audio, AudioReader},
    script::{CueMode, LineKind, Script},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::{invalid, Manifest, ProbeBuild, Timeline, MIX_RATE};
use crate::commands::wav::{read_exact_frames, seek_range};
use crate::pass::SePlayback;
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};

const CONTEXT: i64 = 72_000;
const SECTION_MAX: i64 = 90 * MIX_RATE as i64;
const SECTION_MIN: i64 = 60 * MIX_RATE as i64;
const SECTION_OVERLAP: i64 = 15 * MIX_RATE as i64;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Seam,
    Se,
    Section,
    Dropped,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Clip {
    pub clip_id: String,
    kind: Kind,
    pub wav: String,
    pub wav_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    program_start_frames: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    program_end_frames: Option<i64>,
    source_context: Vec<Value>,
    event: Option<Event>,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_range: Option<[i64; 2]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recommended_gain_db: Option<f64>,
}

impl Clip {
    pub(super) fn dropped(
        clip_id: String,
        wav: String,
        wav_sha256: String,
        source_range: [i64; 2],
        recommended_gain_db: f64,
    ) -> Self {
        Self {
            clip_id,
            kind: Kind::Dropped,
            wav,
            wav_sha256,
            program_start_frames: None,
            program_end_frames: None,
            source_context: Vec::new(),
            event: None,
            source_range: Some(source_range),
            recommended_gain_db: Some(recommended_gain_db),
        }
    }

    fn program_range(&self) -> Option<[i64; 2]> {
        Some([self.program_start_frames?, self.program_end_frames?])
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Section {
    clip_id: String,
    wav: String,
    program_start_frames: i64,
    program_end_frames: i64,
    clip_ids: Vec<String>,
}

#[derive(Clone, Copy, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    OneShot,
    Start,
    Switch,
    Stop,
}

impl Phase {
    fn suffix(self) -> &'static str {
        match self {
            Self::OneShot => "oneshot",
            Self::Start => "start",
            Self::Switch => "switch",
            Self::Stop => "stop",
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Event {
    program_frame: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    program_end_frame: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<Phase>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    placement_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_stop_frame: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cue_id: Option<String>,
}

pub(super) fn seam_clip_id(index: usize) -> String {
    format!("seam-{:03}", index + 1)
}

#[derive(Deserialize)]
struct Placements {
    placements: Vec<Placement>,
    stops: Vec<Stop>,
}

#[derive(Deserialize)]
struct Placement {
    id: String,
    program: [i64; 2],
    playback: SePlayback,
    #[serde(default)]
    fade_in_frames: i64,
    #[serde(default)]
    fade_out_frames: i64,
}

use crate::pass::se_program::SeStopReceipt as Stop;

impl Stop {
    fn anchor_frame(&self) -> i64 {
        self.program_stop_anchor_frame
            .unwrap_or(self.program_stop_frame)
    }
}

impl Placement {
    fn cue(&self) -> Option<&str> {
        let (cue, layer) = self.id.strip_prefix("se:")?.rsplit_once(':')?;
        layer.parse::<usize>().ok().map(|_| cue)
    }
}

fn se_events(placements: &Placements, script: &Script) -> io::Result<Vec<Event>> {
    let by_id: BTreeMap<_, _> = placements
        .placements
        .iter()
        .map(|placement| (placement.id.as_str(), placement))
        .collect();
    let by_stop_cue: BTreeMap<_, _> = placements
        .stops
        .iter()
        .map(|stop| (stop.cue_id.as_str(), stop))
        .collect();
    if by_id.len() != placements.placements.len() || by_stop_cue.len() != placements.stops.len() {
        return Err(invalid("SE 配置または停止の ID が重複しています"));
    }
    let mut stopped = BTreeSet::new();
    let mut events = Vec::new();
    for stop in &placements.stops {
        if stop.placements.is_empty() || stop.source_frame < 0 {
            return Err(invalid("SE 停止に対応する配置・原音位置がありません"));
        }
        for id in &stop.placements {
            let linked = by_id.get(id.as_str()).is_some_and(|placement| {
                placement.playback == SePlayback::Repeat
                    && placement.program[1] == stop.program_stop_frame
                    && placement.program[0] < stop.anchor_frame()
                    && stop.anchor_frame() <= stop.program_stop_frame
                    && placement.cue() == Some(stop.linked_start.as_str())
            });
            if !linked || !stopped.insert(id.as_str()) {
                return Err(invalid(format!(
                    "SE 停止が timeline の配置と一致しません {id}"
                )));
            }
        }
        events.push(Event {
            program_frame: stop.program_stop_frame,
            program_end_frame: None,
            phase: Some(Phase::Stop),
            placement_ids: stop.placements.clone(),
            previous_stop_frame: None,
            cue_id: Some(stop.cue_id.clone()),
        });
    }
    let switches: BTreeMap<_, _> = script
        .lines
        .windows(2)
        .filter_map(|pair| match (&pair[0].kind, &pair[1].kind) {
            (
                LineKind::Se {
                    mode: CueMode::Stop,
                    ..
                },
                LineKind::Se {
                    mode: CueMode::Start,
                    ..
                },
            ) => Some((pair[1].id.as_str(), pair[0].id.as_str())),
            _ => None,
        })
        .collect();
    for placement in &placements.placements {
        let switch = placement.cue().and_then(|cue| switches.get(cue));
        let (phase, previous_stop_frame) = match (switch, &placement.playback) {
            (Some(stop), SePlayback::Repeat) => {
                let stop = by_stop_cue
                    .get(stop)
                    .filter(|stop| {
                        let overlap = stop.program_stop_frame.saturating_sub(placement.program[0]);
                        overlap <= 0
                            || (placement.fade_in_frames == overlap
                                && stop
                                    .placements
                                    .iter()
                                    .all(|id| by_id[id.as_str()].fade_out_frames == overlap))
                    })
                    .ok_or_else(|| invalid("SE 切替が timeline の停止・開始位置と一致しません"))?;
                (Phase::Switch, Some(stop.anchor_frame()))
            }
            (None, SePlayback::Repeat) => (Phase::Start, None),
            (_, SePlayback::Once) => (Phase::OneShot, None),
        };
        let event = |frame, phase, previous_stop_frame| Event {
            program_frame: frame,
            program_end_frame: matches!(phase, Phase::OneShot).then_some(placement.program[1]),
            phase: Some(phase),
            placement_ids: vec![placement.id.clone()],
            previous_stop_frame,
            cue_id: placement.cue().map(str::to_owned),
        };
        events.push(event(placement.program[0], phase, previous_stop_frame));
        if placement.playback == SePlayback::Repeat && !stopped.contains(placement.id.as_str()) {
            events.push(event(placement.program[1], Phase::Stop, None));
        }
    }
    events.sort_by_key(|event| event.program_frame);
    Ok(events)
}

pub(super) fn plan(
    timeline: &Timeline,
    placement_doc: &Value,
    script: &Script,
) -> io::Result<(Vec<Clip>, Vec<Section>)> {
    let (_, frames) = timeline.program_geometry();
    let source_context = timeline.source_context()?;
    let mut clips = Vec::new();
    let mut sections = Vec::new();
    let context = |start: i64, end: i64| {
        [
            (start - CONTEXT).max(0),
            end.saturating_add(CONTEXT).min(frames),
        ]
    };
    let clip = |kind, clip_id: String, dir, range: [i64; 2], event| Clip {
        wav: format!("{dir}/{clip_id}.wav"),
        clip_id,
        kind,
        wav_sha256: String::new(),
        program_start_frames: Some(range[0]),
        program_end_frames: Some(range[1]),
        source_context: source_context.project(range),
        event,
        source_range: None,
        recommended_gain_db: None,
    };
    for (index, frame) in timeline.seam_frames().enumerate() {
        let event = Event {
            program_frame: frame,
            program_end_frame: None,
            phase: None,
            placement_ids: Vec::new(),
            previous_stop_frame: None,
            cue_id: None,
        };
        clips.push(clip(
            Kind::Seam,
            seam_clip_id(index),
            "seams",
            context(frame, frame),
            Some(event),
        ));
    }
    let placements: Placements = serde_json::from_value(placement_doc.clone()).or_invalid()?;
    for (index, event) in se_events(&placements, script)?.into_iter().enumerate() {
        let phase = event.phase.expect("SE event phase");
        clips.push(clip(
            Kind::Se,
            format!("se-{:03}-{}", index + 1, phase.suffix()),
            "se",
            context(
                event.program_frame,
                event.program_end_frame.unwrap_or(event.program_frame),
            ),
            Some(event),
        ));
    }

    let mut start = 0_i64;
    let local_clips = clips.len();
    loop {
        let end = start.saturating_add(SECTION_MAX).min(frames);
        let clip_id = format!("section-{:03}", sections.len() + 1);
        let section = clip(
            Kind::Section,
            clip_id.clone(),
            "sections",
            [start, end],
            None,
        );
        sections.push(Section {
            clip_id,
            wav: section.wav.clone(),
            program_start_frames: start,
            program_end_frames: end,
            clip_ids: clips[..local_clips]
                .iter()
                .filter(|clip| {
                    clip.program_range()
                        .is_some_and(|[from, to]| from < end && start < to)
                })
                .map(|clip| clip.clip_id.clone())
                .collect(),
        });
        clips.push(section);
        if end == frames {
            break;
        }
        start = (end - SECTION_OVERLAP).min(frames - SECTION_MIN);
    }
    Ok((clips, sections))
}

pub(super) fn speaker_sections(
    t: &otohane_io::timeline_v3::Timeline,
) -> io::Result<(Vec<Clip>, Vec<Section>)> {
    let mut clips = Vec::new();
    let mut sections = Vec::new();
    let mut start = 0;
    while start < t.program_frames {
        let end = (start + SECTION_MAX).min(t.program_frames);
        let id = format!("section-{:03}", sections.len() + 1);
        let wav = format!("sections/{id}.wav");
        sections.push(Section {
            clip_id: id.clone(),
            wav: wav.clone(),
            program_start_frames: start,
            program_end_frames: end,
            clip_ids: vec![],
        });
        clips.push(Clip {
            clip_id: id,
            kind: Kind::Section,
            wav,
            wav_sha256: String::new(),
            program_start_frames: Some(start),
            program_end_frames: Some(end),
            source_context: t.project([start, end], None)?,
            event: None,
            source_range: None,
            recommended_gain_db: None,
        });
        if end == t.program_frames {
            break;
        }
        start = (end - SECTION_OVERLAP).min(t.program_frames - SECTION_MIN);
    }
    Ok((clips, sections))
}

pub(super) fn read_mix(
    mix: &Path,
    build: &ProbeBuild,
    manifest: &mut Manifest,
    mut output: impl FnMut(&mut AudioReader, &Clip) -> io::Result<String>,
) -> io::Result<()> {
    with_verified_audio(mix, build.mix_sha256, |reader| {
        const PCM24: i32 = 0x0003;
        let info = reader.info();
        if info.sample_rate != MIX_RATE
            || info.channels != 2
            || info.format & 0xffff != PCM24
            || i64::try_from(info.frames).or_invalid()? != manifest.program_frames
        {
            return Err(invalid(
                "mix.wav が timeline の 48 kHz stereo PCM24 と一致しません",
            ));
        }
        for clip in &mut manifest.required_clips {
            clip.wav_sha256 = output(reader, clip)?;
        }
        Ok(())
    })
}

pub(super) fn cut(
    reader: &mut AudioReader,
    clip: &Clip,
    path: Option<&Path>,
) -> io::Result<String> {
    cut_range(
        reader,
        clip.program_range().expect("planned mix clip"),
        path,
    )
}

pub(super) fn cut_range(
    reader: &mut AudioReader,
    [start, end]: [i64; 2],
    path: Option<&Path>,
) -> io::Result<String> {
    let info = reader.info();
    let channels = info.channels as usize;
    let mut remaining = seek_range(reader, [start, end])? as u64;
    let mut file = path
        .map(|path| File::create_new(path).map(BufWriter::new))
        .transpose()?;
    let mut hash = Sha256::new();
    let mut output = |bytes: &[u8]| -> io::Result<()> {
        hash.update(bytes);
        if let Some(file) = &mut file {
            file.write_all(bytes)?;
        }
        Ok(())
    };
    output(&pcm24_wave_header(
        remaining,
        info.sample_rate,
        info.channels as u16,
    )?)?;
    let padding = riff_padding(remaining * channels as u64 * 3);
    let mut samples = vec![0.0; 4096 * channels];
    let mut bytes = Vec::with_capacity(samples.len() * 3);
    while remaining > 0 {
        let frames = remaining.min(4096) as usize;
        let block = &mut samples[..frames * channels];
        read_exact_frames(reader, block)?;
        bytes.clear();
        append_pcm24(block, &mut bytes);
        output(&bytes)?;
        remaining -= frames as u64;
    }
    output(padding)?;
    if let Some(file) = &mut file {
        file.flush()?;
    }
    Ok(format!("{:x}", hash.finalize()))
}
