#![allow(
    dead_code,
    reason = "Integration tests use different subsets of these helpers"
)]
pub mod edit;
pub mod method;

use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId},
    decisions::{BindingInput, SourceBinding},
    interval::{DisjointSpans, SourceRange},
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
};

pub fn hash(value: u8) -> ContentHash {
    ContentHash::from([value; 32])
}
pub fn source() -> Clock<Source> {
    Clock::new(1, SampleRate::new(48_000).unwrap()).unwrap()
}
pub fn spans(clock: Clock<Source>, ranges: &[(i64, i64)]) -> DisjointSpans<Source> {
    DisjointSpans::new(
        clock,
        ranges
            .iter()
            .map(|&(start, end)| SourceRange::from_values(clock, start, end).unwrap())
            .collect(),
    )
    .unwrap()
}
pub fn media(
    name: impl Into<String>,
    rate: SampleRate,
    frames: i64,
    channels: Channels,
) -> MediaAsset {
    MediaAsset::new(MediaId::new(name).unwrap(), rate, frames, channels).unwrap()
}
pub fn snapshot_input(marker: bool) -> InputSnapshotInput {
    source_input(source(), 1000, marker)
}
pub fn snapshot(marker: bool) -> InputSnapshot {
    InputSnapshot::new(snapshot_input(marker)).unwrap()
}
pub fn source_input(clock: Clock<Source>, frames: i64, marker: bool) -> InputSnapshotInput {
    let raw = binding("work", "Tr1", "edit", hash(1), clock, frames);
    bound_input(raw, Channels::Stereo, marker.then(|| hash(2)))
}

pub fn binding(
    work: &str,
    track: &str,
    asset: &str,
    sha: ContentHash,
    clock: Clock<Source>,
    frames: i64,
) -> BindingInput {
    BindingInput {
        work_id: work.into(),
        track_id: track.into(),
        source_id: asset.into(),
        sha256: sha.to_hex(),
        clock,
        frame_count: frames,
    }
}

pub fn bound_input(
    raw: BindingInput,
    channels: Channels,
    marker: Option<ContentHash>,
) -> InputSnapshotInput {
    let (clock, frames) = (raw.clock, raw.frame_count);
    let edit = media(&raw.source_id, clock.rate(), frames, channels);
    let identity = |role, asset, sha| AudioIdentity::new(role, asset, sha, clock).unwrap();
    let mut audio = vec![identity(
        AudioRole::Edit,
        edit.clone(),
        ContentHash::parse_hex(&raw.sha256).unwrap(),
    )];
    if let Some(sha) = marker {
        audio.push(identity(
            AudioRole::Marker,
            media("marker", clock.rate(), frames, Channels::Mono),
            sha,
        ));
    }
    InputSnapshotInput {
        identity: hash(3),
        source: SourceBinding::parse(raw).unwrap(),
        bundle: ChannelBundle::new(clock, edit, None, None).unwrap(),
        audio,
        config: hash(4),
        script: hash(5),
        profile: VersionedContent::new("profile".into(), "v1".into(), hash(6)).unwrap(),
        se_labels: None,
        se_catalog: None,
    }
}

pub fn material(bundle: ChannelBundle) -> std::sync::Arc<otohane_plan::bundle::SourceMaterial> {
    let empty = DisjointSpans::empty(bundle.clock());
    otohane_plan::bundle::SourceMaterial::new_with_borrowable_deletions(
        bundle,
        empty.clone(),
        empty.clone(),
        empty,
    )
    .unwrap()
    .into()
}

pub fn voice_timeline(
    bundle: ChannelBundle,
    program: Clock<otohane_plan::time::Program>,
    clips: &[(&str, i64, i64)],
) -> otohane_plan::timeline::TimelineIr {
    use otohane_plan::{
        se::GainDb,
        timeline::{ClipRequest, ItemRequest, TimelineIr},
    };
    let clock = bundle.clock();
    let material = material(bundle);
    let items = clips
        .iter()
        .map(|&(id, start, end)| {
            let range = SourceRange::from_values(clock, start, end).unwrap();
            ItemRequest::Voice(
                ClipRequest::new(id, material.clone(), range, GainDb::unity()).unwrap(),
            )
        })
        .collect();
    TimelineIr::new(program, items, vec![], vec![]).unwrap()
}
