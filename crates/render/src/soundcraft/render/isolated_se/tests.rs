use super::super::{
    ears, render_soundcraft_projection, render_speaker_projection, verify_bus_sum,
    ProjectionBinding,
};
use super::*;
use crate::projection::session::SessionProjection;
use crate::projection::session::{
    fixture::{effect, project},
    FadeOutShape,
};
use otohane_audio::{media::wave::AudioReader, output::wav::float_wave_header};
use otohane_io::timeline_v3::ClipRole;
use otohane_plan::snapshot::ContentHash;
use std::collections::BTreeMap;

fn write_stereo_f32(path: &Path, samples: &[f32]) {
    let mut wav = float_wave_header(2, 48_000, (samples.len() / 2) as i64).unwrap();
    wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    std::fs::write(path, wav).unwrap();
}

fn isolated_se_projection(
    voice_path: &Path,
    se_path: &Path,
    other_path: &Path,
    voice_sha: &str,
    se_sha: &str,
    other_sha: &str,
) -> SessionProjection {
    let mut p = project(96000);
    p.global_output_gain_db = -2.0;
    p.add_voice("voice", "v-media", voice_path, voice_sha, 0..96000, None);
    p.tracks[0].gain_db = 1.;
    p.regions[0].region_id = "v0".into();
    p.add_effect("se", "s-media", se_path, se_sha, 48000);
    p.add_effect("other", "o-media", other_path, other_sha, 96000);
    p.se_tracks[0].gain_db = -3.0;
    for (start, id) in [(0, "target:0"), (48000, "target:1")] {
        let mut region = effect("se", "s-media", "target", id, start..start + 48000);
        region.gain_db = -6.;
        region.fade_in_frames = 4800;
        region.fade_out_frames = 4800;
        p.se_regions.push(region);
    }
    p.se_regions
        .push(effect("other", "o-media", "other", "other:0", 0..96000));
    p
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn separate_speaker_stems_sum_to_the_voice_bus_with_only_active_regions() {
    let binary = PathBuf::from(std::env::var_os("SOUNDCRAFT_TEST_BINARY").unwrap());
    let dir = tempfile::tempdir().unwrap();
    let source = |name, left: f32, right: f32| {
        let path = dir.path().join(name);
        let pcm = (0..96000)
            .flat_map(|i| {
                let v = (i as f32 * std::f32::consts::TAU / 48.).sin();
                [v * left, v * right]
            })
            .collect::<Vec<_>>();
        write_stereo_f32(&path, &pcm);
        let hash = file_sha256(&path).unwrap();
        (path, hash)
    };
    let (a, hash_a) = source("A.wav", 0.06, 0.06);
    let (b, hash_b) = source("B.wav", 0.25, 0.);
    let (se, hash_se) = source("tap.wav", 0., 0.25);
    let mut projection = project(96000);
    projection.add_voice(
        "A",
        "mA",
        &a,
        &hash_a,
        0..72000,
        Some(("b0002", ClipRole::Lead)),
    );
    projection.add_voice(
        "B",
        "mB",
        &b,
        &hash_b,
        48000..96000,
        Some(("b0003", ClipRole::Overlay)),
    );
    projection.add_effect("se", "tap", &se, &hash_se, 96000);
    projection
        .se_regions
        .push(effect("se", "tap", "se0001", "s1", 0..96000));
    let speakers = BTreeMap::from([("A".into(), "mA".into()), ("B".into(), "mB".into())]);
    let out = dir.path().join("soundcraft");
    let hash = ContentHash::from([0; 32]);
    let render = render_speaker_projection(
        &projection,
        &speakers,
        ProjectionBinding {
            snapshot_sha256: hash,
            ir_sha256: hash,
        },
        &binary,
        &out,
    )
    .unwrap();
    assert!(render
        .ear_findings
        .iter()
        .any(|f| f.check == "se_qc" && f.ear == "R"));
    assert!(render
        .ear_findings
        .iter()
        .any(|f| f.check == "voice_masks_voice" && f.ear == "L"));
    assert!(render.ear_findings.iter().all(|f| matches!(
        (f.check.as_ref(), f.ear.as_ref()),
        ("se_qc", "R") | ("voice_masks_voice", "L")
    )));
    projection.regions[1].utterance.as_mut().unwrap().role = ClipRole::Peer;
    let peer = ears::measure(&projection, &out, &render.wavs).unwrap();
    assert!(!peer.iter().any(|f| f.check == "voice_masks_voice"));
    assert!(render
        .ear_findings
        .iter()
        .all(|f| f.target_pcm == render.wavs["mix"].pcm_sha256));
    projection.tracks[1].muted = true;
    let missing = render_speaker_projection(
        &projection,
        &speakers,
        ProjectionBinding {
            snapshot_sha256: hash,
            ir_sha256: hash,
        },
        &binary,
        &dir.path().join("muted"),
    )
    .unwrap_err();
    assert!(missing.to_string().contains("missing_active_voice: B"));
    let a = out.join("voice_A.wav");
    let b = out.join("voice_B.wav");
    let mut reader = otohane_io::audio::open_audio(&b).unwrap();
    let mut prefix = vec![0.; 48000 * 2];
    assert_eq!(reader.read_frames(&mut prefix).unwrap(), 48000);
    assert!(prefix.iter().all(|x| *x == 0.));
    verify_bus_sum(&out.join("voice.wav"), &[a.clone(), b]).unwrap();
    let failure = verify_bus_sum(&out.join("voice.wav"), &[a]).unwrap_err();
    assert!(failure.to_string().contains("bus_sum_mismatch"));
}

#[test]
fn projection_bounds_do_not_require_soundcraft() {
    let projection = isolated_se_projection(
        Path::new("voice.wav"),
        Path::new("effect.wav"),
        Path::new("other.wav"),
        "unused",
        "unused",
        "unused",
    );
    let mut oversized = projection.clone();
    oversized.program_frame_count = i64::MAX;
    assert_eq!(
        session::validate_session_inputs(&oversized).unwrap_err(),
        "program extent must be a bounded integer sample"
    );
    oversized.regions[0].source_start_frame = i64::MAX;
    let error = crate::projection::validation::validate_projection(&oversized).unwrap_err();
    assert!(error.to_string().contains("exceeds full source"), "{error}");
}

#[test]
#[ignore = "requires the real headless SoundCraft CLI"]
fn soundcraft_producer_isolates_loop_regions_and_all_fade_segments() {
    let binary = std::env::var_os("SOUNDCRAFT_TEST_BINARY")
        .expect("set SOUNDCRAFT_TEST_BINARY to the real SoundCraft CLI");
    let binary = Path::new(&binary);
    let dir = tempfile::tempdir().unwrap();
    let voice_path = dir.path().join("voice.wav");
    let se_path = dir.path().join("effect.wav");
    let other_path = dir.path().join("other.wav");
    write_stereo_f32(&voice_path, &vec![0.07; 96000 * 2]);
    let se: Vec<_> = (0..48000).flat_map(|_| [0.075, 0.2]).collect();
    write_stereo_f32(&se_path, &se);
    write_stereo_f32(&other_path, &vec![0.6; 96000 * 2]);
    let voice_sha = file_sha256(&voice_path).unwrap();
    let se_sha = file_sha256(&se_path).unwrap();
    let other_sha = file_sha256(&other_path).unwrap();
    let projection = isolated_se_projection(
        &voice_path,
        &se_path,
        &other_path,
        &voice_sha,
        &se_sha,
        &other_sha,
    );
    let rendered = dir.path().join("artifacts");
    let producer = render_soundcraft_projection(
        &projection,
        "v-media",
        ProjectionBinding {
            snapshot_sha256: ContentHash::parse_hex(&voice_sha).unwrap(),
            ir_sha256: ContentHash::parse_hex(&voice_sha).unwrap(),
        },
        binary,
        &rendered,
        None,
    )
    .unwrap();
    assert_eq!(
        producer
            .placements
            .iter()
            .find(|p| p.region_id == "target:0")
            .unwrap()
            .segments
            .len(),
        3
    );
    assert_eq!(
        producer
            .placements
            .iter()
            .find(|p| p.region_id == "target:1")
            .unwrap()
            .segments
            .len(),
        3
    );
    let mut renderer =
        IsolatedSeRenderer::open_for_projection(binary, &rendered, &producer).unwrap();
    let output = dir.path().join("isolated.wav");
    let regions = vec!["target:0".into(), "target:1".into()];
    let packaged = producer
        .media
        .iter()
        .find(|medium| medium.media_id == "o-media")
        .unwrap();
    let unused_path = rendered.join("session").join(&packaged.path);
    let unused_source_bytes = std::fs::read(&unused_path).unwrap();
    std::fs::remove_file(&unused_path).unwrap();
    let isolated = renderer.render(&regions, 4800..91200, &output).unwrap();
    std::fs::write(&unused_path, unused_source_bytes).unwrap();
    assert_eq!(isolated.wav.frame_count, 86400);
    let mut reference = projection.clone();
    reference.se_regions.retain(|r| r.placement_id == "target");
    reference.se_media.retain(|m| m.media_id == "s-media");
    reference.se_tracks.retain(|t| t.track_id == "se");
    let reference =
        session::write_projection_session(&reference, &dir.path().join("reference-session"))
            .unwrap();
    let reference_path = dir.path().join("reference.wav");
    let mut doc = reference.document.clone();
    for track in doc["tracks"].as_array_mut().unwrap() {
        if track["kind"] != "Master" && !track["name"].as_str().unwrap().starts_with("se-") {
            track["mixer"]["mute"] = json!(true);
        }
    }
    let reference_session = reference.session_path.with_file_name("reference.scraft");
    std::fs::write(&reference_session, session::json_bytes(&doc).unwrap()).unwrap();
    Bounce::new(&reference_path.to_string_lossy(), 4800, 91200)
        .run(binary, &reference_session)
        .unwrap();
    let reference_pcm = verify_soundcraft_wav(&reference_path, 86400).unwrap();
    assert_eq!(
        verify_soundcraft_wav(&reference_path, i64::MAX)
            .unwrap_err()
            .to_string(),
        "WAV PCM data length mismatch"
    );
    assert_eq!(
        isolated.wav.pcm_sha256, reference_pcm.pcm_sha256,
        "全loop region・fade分割・gain/pan/Masterを維持する"
    );
    let mut audio = AudioReader::open(std::fs::File::open(&output).unwrap()).unwrap();
    assert_eq!(audio.info().channels, 2);
    let mut samples = vec![0.; 2 * audio.info().frames as usize];
    audio.read_frames(&mut samples).unwrap();
    assert!(samples.iter().any(|v| v.abs() > 0.001));
    assert!(
        samples.iter().all(|v| v.abs() < 0.25),
        "別音/声が孤立PCMへ混入しない"
    );
    assert_eq!(
        file_sha256(&rendered.join("session/program.scraft")).unwrap(),
        producer.session_sha256,
        "元sessionを書き換えない"
    );
    assert!(renderer
        .render(
            &["missing".into()],
            0..4800,
            &dir.path().join("missing.wav")
        )
        .is_err());
    assert!(renderer
        .render(&regions, 0..96001, &dir.path().join("outside.wav"))
        .is_err());
    assert!(
        renderer.render(&regions, 0..96000, &output).is_err(),
        "既存出力を上書きしない"
    );
    let changed_binary = dir.path().join("changed-binary");
    std::fs::write(&changed_binary, b"different renderer").unwrap();
    renderer.binary = changed_binary;
    assert!(renderer
        .render(&regions, 0..96000, &dir.path().join("wrong-renderer.wav"))
        .unwrap_err()
        .to_string()
        .contains("renderer changed"));
}

#[test]
fn voice_crossfade_and_se_session_bytes_are_stable() {
    let dir = tempfile::tempdir().unwrap();
    let make = |name: &str, frames: usize| {
        let path = dir.path().join(name);
        write_stereo_f32(&path, &vec![0.; frames * 2]);
        let hash = file_sha256(&path).unwrap();
        (path, hash)
    };
    let (voice, a) = make("voice.wav", 96000);
    let (se, b) = make("tap.wav", 48000);
    let (other, c) = make("other.wav", 96000);
    let mut p = isolated_se_projection(&voice, &se, &other, &a, &b, &c);
    let mut incoming = p.regions[0].clone();
    p.regions[0].frame_count = 48000;
    p.regions[0].fade_out_frames = 480;
    p.regions[0].fade_out_shape = FadeOutShape::EqualPower;
    incoming.region_id = "v1".into();
    incoming.program_start_frame = 48000;
    incoming.source_start_frame = 48000;
    incoming.frame_count = 48000;
    p.regions.push(incoming);
    session::validate_session_inputs(&p).unwrap();
    let root = dir.path().join("session");
    let s = session::write_projection_session(&p, &root).unwrap();
    let bytes = std::fs::read(&s.session_path).unwrap();
    let document: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(session::json_bytes(&document).unwrap(), bytes);
    let normalized = |bytes: Vec<u8>| {
        let mut text = String::from_utf8(bytes).unwrap();
        let path = serde_json::to_string(&session::absolute(&voice).unwrap()).unwrap();
        assert!(text.contains(&path));
        text = text.replace(&path, "\"voice.wav\"");
        ContentHash::of(text.as_bytes()).to_hex()
    };
    let stem = super::super::stems::stem_document(&s, "voice").unwrap();
    let mut renderer = IsolatedSeRenderer {
        binary: PathBuf::new(),
        document,
        placements: s.placements,
        frame_count: 96000,
        renderer_binary_sha256: a,
        bound_media: s
            .media
            .iter()
            .map(|m| (m.id, (root.join(&m.path), m.content_sha256.clone())))
            .collect(),
    };
    for src in renderer.document["sources"].as_array_mut().unwrap() {
        let path = root.join(src["path"].as_str().unwrap());
        src["path"] = json!(path);
    }
    let mut key = renderer
        .isolated_session(&["target:0".into(), "target:1".into()])
        .unwrap()
        .document;
    key["tracks"]
        .as_array_mut()
        .unwrap()
        .retain(|track| track["kind"] == "Master" || track["mixer"]["mute"] != json!(true));
    for source in key["sources"].as_array_mut().unwrap() {
        source["path"] = json!("content-sha256-bound");
    }
    assert_eq!(
        [
            normalized(bytes),
            normalized(session::json_bytes(&stem).unwrap()),
            sha256_json(&key).unwrap()
        ],
        [
            "6e72f12a51326a76d8788a6d50f8d70dda0bbcdab2d0fa45f8ef42e8e1df811c",
            "6f89f8437190725f71e4f186d45654199ac27092026eeb427a9dcbe7127c3df2",
            "37fa1efc3b59424c9ba32ba074bd5fa5fa5d73236d6da897a90fe4f8e46fd398"
        ]
    );
}
