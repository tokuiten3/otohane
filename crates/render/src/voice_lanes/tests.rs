use std::{collections::BTreeSet, fs, path::Path, sync::Arc};

use super::*;
use otohane_foundation::config::FadeParams;
use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
    decisions::{BindingInput, SourceBinding},
    interval::{DisjointSpans, SourceRange},
    se::GainDb,
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
    timeline::{
        Cal10Evidence, ClipRequest, FadeLaw, GapPurpose, ItemRequest, SeamRequest, SilentGap,
        TimelineIr, TransitionRequest,
    },
};

#[path = "test_wave.rs"]
mod test_wave;
use test_wave::*;

struct Fixture {
    dir: tempfile::TempDir,
    snapshot: InputSnapshot,
    clock: Clock<Source>,
    material: Arc<SourceMaterial>,
}

impl Fixture {
    fn new(rate: u32, extra_config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config = format!(
            "schema: otohane.work.v1\nwork_id: work\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {{edit: 素材😀.wav, delivery: center.wav}}\n{extra_config}"
        );
        fs::write(root.join("otohane.yaml"), config.as_bytes()).unwrap();
        fs::write(root.join("script.txt"), b"synthetic").unwrap();
        let edit_sha = wave(&root.join("素材😀.wav"), rate, 2, 2048);
        let center_sha = wave(&root.join("center.wav"), rate, 1, 2048);
        let rate = SampleRate::new(rate).unwrap();
        let clock = Clock::new(1, rate).unwrap();
        let edit = MediaAsset::new(
            MediaId::new("日本語").unwrap(),
            rate,
            2048,
            Channels::Stereo,
        )
        .unwrap();
        let center =
            MediaAsset::new(MediaId::new("center").unwrap(), rate, 2048, Channels::Mono).unwrap();
        let bundle = ChannelBundle::new(clock, edit.clone(), Some(center.clone()), None).unwrap();
        let audio = [
            (AudioRole::Edit, edit, edit_sha),
            (AudioRole::Delivery, center, center_sha),
        ]
        .into_iter()
        .map(|(role, media, sha256)| AudioIdentity::new(role, media, sha256, clock).unwrap())
        .collect();
        let source = SourceBinding::parse(BindingInput {
            work_id: "work".into(),
            track_id: "Tr1".into(),
            source_id: "日本語".into(),
            sha256: edit_sha.to_hex(),
            clock,
            frame_count: 2048,
        })
        .unwrap();
        let snapshot = InputSnapshot::new(InputSnapshotInput {
            identity: ContentHash::of(config.as_bytes()),
            source,
            bundle: bundle.clone(),
            audio,
            config: otohane_io::work::Work::load(dir.path())
                .unwrap()
                .analysis_config_for_track("Tr1")
                .unwrap(),
            script: ContentHash::of(b"synthetic"),
            profile: VersionedContent::new(
                "profile".into(),
                "v1".into(),
                ContentHash::of(b"profile"),
            )
            .unwrap(),
            se_labels: None,
            se_catalog: None,
        })
        .unwrap();
        let span = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let material = Arc::new(
            SourceMaterial::new_with_borrowable_deletions(
                bundle,
                DisjointSpans::empty(clock),
                DisjointSpans::empty(clock),
                DisjointSpans::new(clock, vec![span(480, 528), span(864, 960)]).unwrap(),
            )
            .unwrap(),
        );
        Self {
            dir,
            snapshot,
            clock,
            material,
        }
    }

    fn clip(&self, id: &str, start: i64, end: i64) -> ItemRequest {
        ItemRequest::Voice(
            ClipRequest::new(
                id,
                self.material.clone(),
                SourceRange::from_values(self.clock, start, end).unwrap(),
                GainDb::new(-3.0).unwrap(),
            )
            .unwrap(),
        )
    }

    fn build(&self, items: Vec<ItemRequest>, seams: Vec<SeamRequest>) -> TimelineIr {
        TimelineIr::new(
            Clock::new(2, self.clock.rate()).unwrap(),
            items,
            seams,
            vec![],
        )
        .unwrap()
    }

    fn overlap(&self) -> TimelineIr {
        self.build(
            vec![
                self.clip("first", 0, 480),
                self.clip("second", 960, 1440),
                tail(),
            ],
            vec![SeamRequest::new(
                0,
                TransitionRequest::Crossfade {
                    before: 96,
                    after: 48,
                    law: FadeLaw::EqualPower,
                },
            )],
        )
    }

    fn project(&self, ir: &TimelineIr) -> std::io::Result<SessionProjection> {
        let lanes = voice_lanes_for_work(&self.snapshot, &Work::load(self.dir.path())?)?;
        voice_projection(&self.snapshot, ir, &lanes)
    }
}

fn tail() -> ItemRequest {
    ItemRequest::Silence(SilentGap::new(96, GapPurpose::Tail, "script-tail").unwrap())
}

#[test]
fn crossfade_is_carried_by_the_outgoing_region_of_every_lane() {
    let fixture = Fixture::new(48_000, "");
    let ir = fixture.overlap();
    let project = fixture.project(&ir).unwrap();
    let regions = |track: &str| {
        project
            .regions
            .iter()
            .filter(|region| region.track_id == track)
            .map(|r| {
                (
                    r.program_start_frame,
                    r.source_start_frame,
                    r.frame_count,
                    r.fade_out_frames,
                    r.fade_out_type,
                )
            })
            .collect::<Vec<_>>()
    };
    let edit = regions("voice-edit_source");
    assert_eq!(
        edit,
        [
            (0, 0, 528, 144, FADE_OUT_TYPE_EQUAL_POWER),
            (528, 1008, 432, 0, 0)
        ]
    );
    assert_eq!(edit, regions("voice-delivery_source"));
    assert!(project.regions.iter().all(|region| region.gain_db == -3.0));
    assert_eq!((project.media.len(), project.tracks.len()), (2, 2));
    assert_eq!(project.program_frame_count, 1056);
    crate::projection::validation::validate_projection(&project).unwrap();
}

#[test]
fn center_mute_comes_from_snapshot_bound_work_config() {
    for (config, muted) in [("", true), ("recording: {mute: []}\n", false)] {
        let fixture = Fixture::new(48_000, config);
        let project = fixture.project(&fixture.overlap()).unwrap();
        assert_eq!(project.tracks[1].muted, muted);
    }
}

#[test]
fn cal10_ramp_keeps_its_exact_length_at_44100_hz() {
    let fixture = Fixture::new(44_100, "");
    let ir = fixture.build(vec![fixture.clip("voice", 0, 960), tail()], vec![]);
    let known =
        DisjointSpans::new(fixture.clock, vec![fixture.material.bundle().extent()]).unwrap();
    let ir = ir
        .with_cal10_fades(
            Cal10Evidence {
                measured: &known,
                quiet: &known,
                protected: &DisjointSpans::empty(fixture.clock),
            },
            &[],
            &BTreeSet::new(),
            &FadeParams::default(),
        )
        .unwrap();
    assert_eq!(
        fixture.project(&ir).unwrap().regions[0].fade_out_frames,
        882
    );
}

#[test]
fn soundcraft_rejects_overlapping_se_envelopes_before_opening_media() {
    use crate::projection::session::{SeMediaReference, SeRegionProjection, SeTrackProjection};
    use crate::soundcraft::render::{render_soundcraft_projection, ProjectionBinding};

    let fixture = Fixture::new(48_000, "");
    let ir = fixture.build(vec![fixture.clip("voice", 0, 960)], vec![]);
    let mut project = fixture.project(&ir).unwrap();
    project.se_media.push(SeMediaReference {
        media_id: "se".into(),
        placement_id: "tap".into(),
        path: "unused.wav".into(),
        content_sha256: String::new(),
        frame_count: 10,
        sample_rate: 48_000,
        channels: 1,
    });
    project.se_tracks.push(SeTrackProjection {
        track_id: "effects".into(),
        display_name: "SE".into(),
        muted: false,
        gain_db: 0.0,
        pan: 0.0,
    });
    project.se_regions.push(SeRegionProjection {
        region_id: "tap".into(),
        placement_id: "tap".into(),
        track_id: "effects".into(),
        media_id: "se".into(),
        program_start_frame: 0,
        source_start_frame: 0,
        frame_count: 10,
        gain_db: 0.0,
        pan: 0.0,
        fade_in_frames: 8,
        fade_out_frames: 8,
        instruction_gain_db: 0.0,
        muted: false,
    });
    let digest = ContentHash::from([0; 32]);
    let error = render_soundcraft_projection(
        &project,
        fixture.snapshot.bundle().edit().id().as_str(),
        ProjectionBinding {
            snapshot_sha256: digest,
            ir_sha256: digest,
        },
        Path::new("unused-binary"),
        &fixture.dir.path().join("soundcraft"),
        None,
    )
    .unwrap_err();
    assert!(
        error.to_string().contains("fade outside clip length"),
        "{error}"
    );
}
