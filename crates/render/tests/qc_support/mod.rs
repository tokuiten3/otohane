use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
    timeline::{
        ClipRequest, FadeBranch, FadeChoice, FadeFallback, FadeLaw, GapPurpose, ItemRequest,
        RequestedFade, SeamRequest, SilentGap, TimelineIr, TransitionRequest,
    },
};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, sync::Arc};
const OUTPUT_RATE: u32 = 48_000;
pub fn hash(n: u8) -> ContentHash {
    ContentHash::from([n; 32])
}

pub fn snapshot(id: u8, frames: i64) -> InputSnapshot {
    let rate = SampleRate::new(OUTPUT_RATE).unwrap();
    let clock = Clock::<Source>::new(1, rate).unwrap();
    let media = MediaAsset::new(
        MediaId::new("edit").unwrap(),
        rate,
        frames,
        Channels::Stereo,
    )
    .unwrap();
    let binding = otohane_plan::decisions::BindingInput {
        work_id: "work".into(),
        track_id: "track".into(),
        source_id: "edit".into(),
        sha256: hash(1).to_hex(),
        clock,
        frame_count: frames,
    };
    InputSnapshot::new(InputSnapshotInput {
        identity: hash(id),
        source: otohane_plan::decisions::SourceBinding::parse(binding).unwrap(),
        bundle: ChannelBundle::new(clock, media.clone(), None, None).unwrap(),
        audio: vec![AudioIdentity::new(AudioRole::Edit, media, hash(1), clock).unwrap()],
        config: hash(4),
        script: hash(5),
        profile: VersionedContent::new("profile".into(), "1".into(), hash(6)).unwrap(),
        se_labels: None,
        se_catalog: None,
    })
    .unwrap()
}

pub fn material(snapshot: &InputSnapshot, deleted: DisjointSpans<Source>) -> Arc<SourceMaterial> {
    let empty = DisjointSpans::empty(snapshot.bundle().clock());
    Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            snapshot.bundle().clone(),
            deleted,
            empty.clone(),
            empty,
        )
        .unwrap(),
    )
}
pub fn voice(
    material: &Arc<SourceMaterial>,
    id: impl Into<String>,
    start: i64,
    end: i64,
) -> ItemRequest {
    let range = SourceRange::from_values(material.bundle().clock(), start, end).unwrap();
    ItemRequest::Voice(ClipRequest::new(id, material.clone(), range, GainDb::unity()).unwrap())
}
pub fn timeline(gap: i64, fade: Option<SeamRequest>) -> TimelineIr {
    gap_timeline(gap, 0, fade)
}

pub fn gap_timeline(gap: i64, inactive: i64, fade: Option<SeamRequest>) -> TimelineIr {
    let snap = snapshot(3, i64::from(OUTPUT_RATE) * 3);
    let material = material(&snap, DisjointSpans::empty(snap.bundle().clock()));
    let clip = |id, start, end| voice(&material, id, start, end);
    let rate = snap.bundle().clock().rate();
    let edge = OUTPUT_RATE as i64;
    let mut items = vec![
        ItemRequest::Silence(SilentGap::new(edge / 2, GapPurpose::SeSpacing, "lead").unwrap()),
        clip("left", 0, edge),
    ];
    if inactive > 0 {
        items.push(ItemRequest::Silence(
            SilentGap::new(inactive, GapPurpose::InactiveSpeaker, "other").unwrap(),
        ));
    }
    if gap != 0 {
        items.push(ItemRequest::Silence(
            SilentGap::new(gap, GapPurpose::DeclaredPause, "pause").unwrap(),
        ));
    }
    items.extend([
        clip("right", 2 * edge, 3 * edge),
        ItemRequest::Silence(SilentGap::new(edge / 2, GapPurpose::Tail, "tail").unwrap()),
    ]);
    TimelineIr::new(
        Clock::new(1, rate).unwrap(),
        items,
        fade.into_iter().collect(),
        vec![],
    )
    .unwrap()
}

pub fn ramp(frames: i64, fallback: FadeFallback) -> SeamRequest {
    SeamRequest::cal10(
        1,
        Some(TransitionRequest::Ramps {
            left_out: frames,
            right_in: 0,
            law: FadeLaw::Linear,
        }),
        FadeChoice::new(
            FadeBranch::RetainedRamps,
            RequestedFade::Ramps {
                left_out: 2_304,
                right_in: 0,
            },
            Some(fallback),
            true,
        )
        .unwrap(),
    )
}

pub fn write_pcm16(path: &Path, samples: &[i16], channels: u16) {
    let data_size = size_of_val(samples) as u32;
    let frame_size = channels * size_of::<i16>() as u16;
    let mut wav = Vec::new();
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_size).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16_u32.to_le_bytes());
    wav.extend_from_slice(&1_u16.to_le_bytes());
    wav.extend_from_slice(&channels.to_le_bytes());
    wav.extend_from_slice(&OUTPUT_RATE.to_le_bytes());
    wav.extend_from_slice(&(OUTPUT_RATE * u32::from(frame_size)).to_le_bytes());
    wav.extend_from_slice(&frame_size.to_le_bytes());
    wav.extend_from_slice(&16_u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_size.to_le_bytes());
    wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    fs::write(path, wav).unwrap();
}

pub fn measured_value<T>(result: &otohane_plan::measurement::MeasurementResult<T>) -> &T {
    match result.state() {
        otohane_plan::measurement::MeasurementState::Measured(value) => value,
        _ => panic!("expected measured {}", result.context().id().as_str()),
    }
}

use otohane_render::physical_qc::{RenderedMix, VoiceWav};

pub struct Scanned<T> {
    wav: T,
    _directory: tempfile::TempDir,
}

impl<T> std::ops::Deref for Scanned<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.wav
    }
}

fn scanned<T>(
    samples: &[f64],
    rate: i32,
    scan: impl FnOnce(&Path, ContentHash) -> std::io::Result<T>,
) -> Scanned<T> {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("bus.wav");
    let samples: Vec<_> = samples
        .iter()
        .map(|sample| ((sample * 8_388_608.0).round() as i32) << 8)
        .collect();
    otohane_audio::media::wave::write_pcm24(&path, &samples, rate, 2).unwrap();
    let bytes = fs::read(&path).unwrap();
    let digest = ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)));
    Scanned {
        wav: scan(&path, digest).unwrap(),
        _directory: directory,
    }
}

pub fn voice_wav(samples: &[f64]) -> Scanned<VoiceWav> {
    scanned(samples, 48_000, VoiceWav::scan)
}

pub fn mix_wav(samples: &[f64]) -> Scanned<RenderedMix> {
    scanned(samples, 48_000, RenderedMix::scan)
}

pub fn mix_wav_at(samples: &[f64], rate: i32) -> Scanned<RenderedMix> {
    scanned(samples, rate, RenderedMix::scan)
}
