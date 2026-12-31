use super::fixtures::{binary, prepare, timeline};
use super::test_wave::{hash, wave};
use otohane_plan::bundle::SourceMaterial;
use otohane_plan::interval::{DisjointSpans, SourceRange};
use otohane_plan::snapshot::AudioRole;
use otohane_plan::timeline::{FadeLaw, SeamRequest, TransitionRequest};
use std::fs;

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn soundcraft_renders_the_same_ir_with_the_edit_lane_only() {
    let root = tempfile::tempdir().unwrap();
    let work = root.path();
    fs::write(work.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: work\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav, delivery: center.wav}\nrecording: {mute: []}\n").unwrap();
    fs::write(work.join("script.txt"), "synthetic").unwrap();
    fs::write(work.join("profile.json"), "{}").unwrap();
    wave(&work.join("edit.wav"), 48000, 2, 2048);
    wave(&work.join("center.wav"), 48000, 1, 2048);
    let track = prepare(work, &[]);
    let bundle = track.snapshot.bundle();
    let clock = bundle.clock();
    let span = |a, b| SourceRange::from_values(clock, a, b).unwrap();
    let material = SourceMaterial::new_with_borrowable_deletions(
        bundle.clone(),
        DisjointSpans::empty(clock),
        DisjointSpans::empty(clock),
        DisjointSpans::new(clock, vec![span(480, 528), span(864, 960)]).unwrap(),
    )
    .unwrap();
    let ir = timeline(
        material,
        -3.0,
        &[("first", 0, 480), ("second", 960, 1440)],
        vec![SeamRequest::new(
            0,
            TransitionRequest::Crossfade {
                before: 96,
                after: 48,
                law: FadeLaw::EqualPower,
            },
        )],
    );
    let built =
        otohane_render::program::render_program(&track, &ir, work, &binary(), &work.join("built"))
            .unwrap();
    let rendered = built.soundcraft;
    let output = work.join("built/soundcraft");
    assert_eq!(rendered.snapshot_sha256, track.snapshot.identity().to_hex());
    assert_eq!(
        rendered.ir_sha256,
        otohane_io::timeline::encode(&track.snapshot, &ir)
            .unwrap()
            .sha256
            .to_hex()
    );
    assert_eq!(rendered.media.len(), 1);
    assert_eq!(
        rendered.media[0].content_sha256,
        track
            .snapshot
            .audio(AudioRole::Edit)
            .unwrap()
            .sha256()
            .to_hex()
    );
    let mix = &rendered.wavs["mix"];
    assert_eq!(
        (
            mix.sample_rate,
            mix.channels,
            mix.bit_depth,
            mix.frame_count
        ),
        (48_000, 2, 24, ir.length())
    );
    assert_eq!(mix.pcm_sha256, rendered.wavs["voice"].pcm_sha256);
    assert_eq!(
        rendered.wavs["se"].pcm_sha256,
        hash(&vec![0; ir.length() as usize * 6]).to_hex()
    );
    assert!(rendered
        .placements
        .iter()
        .any(|placement| placement.original_start == 528
            && placement.start == 384
            && placement.offset == 864
            && placement.fade_in == 144));
    assert!(output.join("render-manifest.json").is_file());
    println!(
        "SoundCraft: {} PCM24 frames, edit alone despite an unmuted delivery lane, matching mix/voice hashes, 144-frame overlap and silent SE",
        mix.frame_count
    );
}
