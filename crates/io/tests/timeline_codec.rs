#![cfg(test)]

#[path = "../../plan/tests/support/mod.rs"]
mod plan_fixture;
use plan_fixture::hash;
use std::sync::Arc;

use otohane_io::timeline::encode;
use otohane_plan::{
    bundle::{Channels, MediaAsset, MediaId, SourceMaterial},
    interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange},
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    snapshot::{InputSnapshot, InputSnapshotInput, VersionedContent},
    time::{Clock, SampleRate},
    timeline::{
        ClipRequest, FadeBranch, FadeChoice, FadeLaw, GapPurpose, ItemRequest, RequestedFade,
        SeamRequest, SilentGap, TimelineIr, TransitionRequest,
    },
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[test]
fn canonical_timeline_bytes_bind_voice_silence_crossfade_and_finite_se() {
    let rate = SampleRate::new(48_000).unwrap();
    let source = Clock::new(1, rate).unwrap();
    let program = Clock::new(2, rate).unwrap();
    let raw = plan_fixture::binding("synthetic", "Tr1", "edit", hash(2), source, 2048);
    let snapshot = InputSnapshot::new(InputSnapshotInput {
        identity: hash(1),
        config: hash(3),
        script: hash(4),
        se_catalog: Some(hash(6)),
        profile: VersionedContent::new("profile".into(), "1".into(), hash(5)).unwrap(),
        ..plan_fixture::bound_input(raw, Channels::Stereo, None)
    })
    .unwrap();
    let bundle = snapshot.bundle().clone();
    let source_range = |start, end| SourceRange::from_values(source, start, end).unwrap();
    let material = Arc::new(
        SourceMaterial::new_with_borrowable_deletions(
            bundle,
            DisjointSpans::empty(source),
            DisjointSpans::empty(source),
            DisjointSpans::new(source, vec![source_range(480, 528), source_range(864, 960)])
                .unwrap(),
        )
        .unwrap(),
    );
    let clip = |id, from, to| {
        ItemRequest::Voice(
            ClipRequest::new(
                id,
                material.clone(),
                source_range(from, to),
                GainDb::new(-3.0).unwrap(),
            )
            .unwrap(),
        )
    };
    let asset_clock = Clock::new(3, SampleRate::new(24_000).unwrap()).unwrap();
    let asset = SeAsset::new(
        asset_clock,
        MediaAsset::new(
            MediaId::new("effect.wav").unwrap(),
            asset_clock.rate(),
            96,
            Channels::Mono,
        )
        .unwrap(),
    )
    .unwrap();
    let build = |pan| {
        TimelineIr::new(
            program,
            vec![
                clip("first", 0, 480),
                clip("second", 960, 1440),
                ItemRequest::Silence(SilentGap::new(96, GapPurpose::Tail, "effect-tail").unwrap()),
            ],
            vec![SeamRequest::cal10(
                0,
                Some(TransitionRequest::Crossfade {
                    before: 96,
                    after: 48,
                    law: FadeLaw::EqualPower,
                }),
                FadeChoice::new(
                    FadeBranch::QuietHandles,
                    RequestedFade::Crossfade { frames: 144 },
                    None,
                    false,
                )
                .unwrap(),
            )],
            vec![SePlacement::repeat(
                SePlacementId::new("se-1").unwrap(),
                asset.clone(),
                AssetRange::from_values(asset_clock, 24, 48).unwrap(),
                ProgramRange::from_values(program, 970, 1056).unwrap(),
                GainDb::new(-6.0).unwrap(),
                Pan::new(pan).unwrap(),
            )
            .unwrap()],
        )
        .unwrap()
    };
    let ir = build(0.25);
    let output = encode(&snapshot, &ir).unwrap();
    assert_eq!(
        encode(&snapshot, &ir).unwrap().bytes.as_slice(),
        output.bytes.as_slice()
    );
    assert_eq!(
        output.sha256.to_hex(),
        format!("{:x}", Sha256::digest(output.bytes.as_slice()))
    );
    assert_ne!(
        encode(&snapshot, &build(0.0)).unwrap().sha256,
        output.sha256
    );
    let decoded = otohane_io::timeline::decode(&output.bytes).unwrap();
    let mut encoded = serde_json::to_vec(&decoded).unwrap();
    encoded.push(b'\n');
    assert_eq!(encoded, output.bytes);
    let timeline: Value = serde_json::from_slice(output.bytes.as_slice()).unwrap();
    assert_eq!(timeline["snapshot_sha256"], snapshot.identity().to_hex());
    assert_eq!(timeline["program_frames"], 1056);
    assert_eq!(timeline["audio"][0]["sha256"], hash(2).to_hex());
    assert_eq!(timeline["items"][1]["source"], json!([960, 1440]));
    assert_eq!(timeline["items"][2]["reference_id"], "effect-tail");
    assert_eq!(
        timeline["seams"][0]["transition"]["left_read"],
        json!([384, 528])
    );
    assert_eq!(
        timeline["seams"][0]["transition"]["right_read"],
        json!([864, 1008])
    );
    assert_eq!(
        timeline["seams"][0]["fade_choice"]["branch"],
        "quiet_handles"
    );
    assert_eq!(timeline["seams"][1]["transition"]["kind"], "none");
    assert_eq!(timeline["se"][0]["source"], json!([24, 48]));
    assert_eq!(timeline["se"][0]["program"], json!([970, 1056]));
    assert_eq!(timeline["se"][0]["period_frames"], 48);
    assert_eq!(timeline["se"][0]["playback"], "repeat");
}
