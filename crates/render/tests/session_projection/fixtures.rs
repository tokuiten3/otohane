use std::{fs, path::Path, sync::Arc};

use otohane_io::{
    se::CatalogEntry,
    timeline,
    work::{PreparedTrack, Work},
};
use otohane_plan::{
    bundle::{ChannelBundle, Channels, MediaAsset, MediaId, SourceMaterial},
    interval::{AssetRange, DisjointSpans, ProgramRange, SourceRange},
    se::{GainDb, Pan, SeAsset, SePlacement, SePlacementId},
    time::{Clock, ProgramFrame, SampleRate},
    timeline::{ClipRequest, ItemRequest, SeamRequest, TimelineIr},
};

use otohane_render::{
    program::{render_session, ProgramRender},
    voice_lanes::voice_lanes_for_work,
};

use super::test_wave::wave_samples;

pub(super) fn binary() -> std::path::PathBuf {
    std::env::var_os("SOUNDCRAFT_TEST_BINARY")
        .expect("set SOUNDCRAFT_TEST_BINARY")
        .into()
}
pub(super) fn render(
    track: &PreparedTrack,
    ir: &TimelineIr,
    work: &Path,
    binary: &Path,
    output: &Path,
) -> std::io::Result<ProgramRender> {
    let work = Work::load(work)?;
    let lanes = voice_lanes_for_work(&track.snapshot, &work)?;
    let ir_sha256 = timeline::encode(&track.snapshot, ir)?.sha256;
    fs::create_dir(output)?;
    render_session(
        track,
        ir,
        &lanes,
        binary,
        &output.join("soundcraft"),
        ir_sha256,
        None,
        |_| {},
    )
}

pub(super) fn prepare(work: &Path, catalog: &[CatalogEntry]) -> PreparedTrack {
    prepare_with_sync(work, catalog, None)
}

pub(super) fn prepare_with_sync(
    work: &Path,
    catalog: &[CatalogEntry],
    sync_profile: Option<otohane_dsp::synchronization::SyncProfile>,
) -> PreparedTrack {
    use otohane_io::{snapshot::ProfileInput, work::PrepareOptions};
    let loaded = Work::load(work).unwrap();
    let profile = ProfileInput::from_work(&loaded).unwrap();
    loaded
        .prepare_track_with_context(
            "Tr1",
            PrepareOptions {
                clock_id: 1,
                profile,
                catalog_path: (!catalog.is_empty()).then(|| work.join("catalog.json")),
                catalog,
                sync_profile,
            },
            &otohane_io::work::PreparationContext::new(None),
        )
        .unwrap()
}
pub(super) fn configure(work: &Path, id: &str, audio: &str, labels: &[&str]) {
    let mut config = format!(
        "schema: otohane.work.v1\nwork_id: {id}\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {{{audio}}}\n"
    );
    if !labels.is_empty() {
        config.push_str("se: {labels: labels.yaml}\n");
        let yaml: String = labels
            .iter()
            .map(|id| format!("{id}: {{asset: {id}}}\n"))
            .collect();
        fs::write(work.join("labels.yaml"), yaml).unwrap();
        fs::write(work.join("catalog.json"), "synthetic catalog").unwrap();
    }
    fs::write(work.join("otohane.yaml"), config).unwrap();
    fs::write(work.join("script.txt"), "合成入力\n").unwrap();
}

#[expect(
    clippy::too_many_arguments,
    reason = "The fixture sets independent WAV, media and catalog parameters"
)]
pub(super) fn catalog_wave(
    root: &Path,
    id: &str,
    category: Option<&str>,
    clock_id: u64,
    rate: u32,
    channels: u16,
    frames: u32,
    sample: impl Fn(u32, u16) -> i16,
) -> (CatalogEntry, SeAsset) {
    let path = root.join(format!("{id}.wav"));
    let sha256 = wave_samples(&path, rate, channels, frames, sample).to_hex();
    let entry = CatalogEntry {
        id: id.into(),
        category_id: category.map(str::to_owned),
        path,
        sha256,
        rate,
        channels: channels.into(),
        frames: frames.into(),
    };
    let rate = SampleRate::new(rate).unwrap();
    let channels = match channels {
        1 => Channels::Mono,
        2 => Channels::Stereo,
        _ => panic!("unsupported fixture channel count"),
    };
    let medium = MediaAsset::new(MediaId::new(id).unwrap(), rate, frames.into(), channels).unwrap();
    (
        entry,
        SeAsset::new(Clock::new(clock_id, rate).unwrap(), medium).unwrap(),
    )
}

pub(super) fn place_once(
    id: impl Into<String>,
    asset: &SeAsset,
    crop: AssetRange,
    at: ProgramFrame,
    gain: f64,
    pan: Pan,
) -> SePlacement {
    SePlacement::once(
        SePlacementId::new(id).unwrap(),
        asset.clone(),
        crop,
        at,
        GainDb::new(gain).unwrap(),
        pan,
    )
    .unwrap()
}
pub(super) fn repeated(
    id: &str,
    asset: &SeAsset,
    crop: AssetRange,
    program: ProgramRange,
    gain: f64,
) -> SePlacement {
    SePlacement::repeat(
        SePlacementId::new(id).unwrap(),
        asset.clone(),
        crop,
        program,
        GainDb::new(gain).unwrap(),
        Pan::center(),
    )
    .unwrap()
}

pub(super) fn background_noise(frame: u32) -> i16 {
    let mut state = frame ^ 0x293a_c057;
    state ^= state << 13;
    state ^= state >> 17;
    state ^= state << 5;
    let unit = f64::from(state >> 16) / 32768.0 - 1.0;
    let quiet = (96_000..144_000).contains(&frame) || (360_000..408_000).contains(&frame);
    (unit * if quiet { 30.0 } else { 1_000.0 }) as i16
}
pub(super) fn full_voice_ir(bundle: &ChannelBundle, gain: f64) -> TimelineIr {
    voice_ir(bundle, gain, &[("voice", 0, bundle.frames())])
}

pub(super) fn voice_ir(
    bundle: &ChannelBundle,
    gain: f64,
    clips: &[(&str, i64, i64)],
) -> TimelineIr {
    let empty = || DisjointSpans::empty(bundle.clock());
    let material =
        SourceMaterial::new_with_borrowable_deletions(bundle.clone(), empty(), empty(), empty())
            .unwrap();
    timeline_ir(material, gain, clips, vec![])
}

pub(super) fn timeline_ir(
    material: SourceMaterial,
    gain: f64,
    clips: &[(&str, i64, i64)],
    seams: Vec<SeamRequest>,
) -> TimelineIr {
    let clock = material.bundle().clock();
    let material = Arc::new(material);
    let gain = GainDb::new(gain).unwrap();
    let clips = clips
        .iter()
        .map(|&(id, start, end)| {
            let range = SourceRange::from_values(clock, start, end).unwrap();
            ItemRequest::Voice(ClipRequest::new(id, material.clone(), range, gain).unwrap())
        })
        .collect();
    TimelineIr::new(Clock::new(2, clock.rate()).unwrap(), clips, seams, vec![]).unwrap()
}
