use super::super::{
    ears, render_soundcraft_projection, render_speaker_projection, verify_bus_sum,
    ProjectionBinding,
};
use super::*;
use crate::projection::session::SessionProjection;
use otohane_audio::media::wave::AudioReader;
use otohane_plan::snapshot::ContentHash;
use std::collections::BTreeMap;

fn write_audio_f32(
    path: &Path,
    samples: &[f32],
    rate: u32,
    channels: u16,
    _: &str,
) -> std::io::Result<()> {
    let data = (samples.len() * 4) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend(b"RIFF");
    out.extend((36 + data).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend(3u16.to_le_bytes());
    out.extend(channels.to_le_bytes());
    out.extend(rate.to_le_bytes());
    out.extend((rate * u32::from(channels) * 4).to_le_bytes());
    out.extend((channels * 4).to_le_bytes());
    out.extend(32u16.to_le_bytes());
    out.extend(b"data");
    out.extend(data.to_le_bytes());
    samples.iter().for_each(|x| out.extend(x.to_le_bytes()));
    std::fs::write(path, out)
}

fn isolated_se_projection(
    voice_path: &Path,
    se_path: &Path,
    other_path: &Path,
    voice_sha: &str,
    se_sha: &str,
    other_sha: &str,
) -> SessionProjection {
    serde_json::from_value(json!({
        "sample_rate":48000,"program_frame_count":96000,"global_output_gain_db":-2.0,
        "media":[{"media_id":"v-media","source_id":"v","path":voice_path,"content_sha256":voice_sha,"frame_count":96000}],
        "tracks":[{"track_id":"voice","source_id":"v","roles":["edit_source"],"gain_db":1.0}],
        "regions":[{"region_id":"v0","track_id":"voice","media_id":"v-media","program_start_frame":0,"source_start_frame":0,"frame_count":96000}],
        "se_media":[
            {"media_id":"s-media","placement_id":"target","path":se_path,"content_sha256":se_sha,"frame_count":48000,"sample_rate":48000,"channels":2},
            {"media_id":"o-media","placement_id":"other","path":other_path,"content_sha256":other_sha,"frame_count":96000,"sample_rate":48000,"channels":2}
        ],
        "se_tracks":[{"track_id":"se","display_name":"対象","gain_db":-3.0},{"track_id":"other","display_name":"重なる別音","gain_db":0.0}],
        "se_regions":[
            {"region_id":"target:0","placement_id":"target","track_id":"se","media_id":"s-media","program_start_frame":0,"source_start_frame":0,"frame_count":48000,"gain_db":-6.0,"pan":0.0,"fade_in_frames":4800,"fade_out_frames":4800},
            {"region_id":"target:1","placement_id":"target","track_id":"se","media_id":"s-media","program_start_frame":48000,"source_start_frame":0,"frame_count":48000,"gain_db":-6.0,"pan":0.0,"fade_in_frames":4800,"fade_out_frames":4800},
            {"region_id":"other:0","placement_id":"other","track_id":"other","media_id":"o-media","program_start_frame":0,"source_start_frame":0,"frame_count":96000,"gain_db":0.0,"pan":0.0,"fade_in_frames":0,"fade_out_frames":0}
        ]
    }))
    .unwrap()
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
        write_audio_f32(&path, &pcm, 48000, 2, "FLOAT").unwrap();
        let hash = file_sha256(&path).unwrap();
        (path, hash)
    };
    let (a, hash_a) = source("A.wav", 0.06, 0.06);
    let (b, hash_b) = source("B.wav", 0.25, 0.);
    let (se, hash_se) = source("tap.wav", 0., 0.25);
    let mut projection: SessionProjection = serde_json::from_value(json!({
        "sample_rate":48000,"program_frame_count":96000,
        "media":[{"media_id":"mA","source_id":"a","path":a,"content_sha256":hash_a,"frame_count":96000},
                 {"media_id":"mB","source_id":"b","path":b,"content_sha256":hash_b,"frame_count":96000}],
        "tracks":[{"track_id":"A","speaker":"A","source_id":"a","roles":["edit_source"]},{"track_id":"B","speaker":"B","source_id":"b","roles":["edit_source"]}],
        "regions":[{"region_id":"rA","track_id":"A","media_id":"mA","program_start_frame":0,"source_start_frame":0,"frame_count":72000,"utterance":{"block_id":"b0001","utterance_id":"b0002","role":"lead"}},
                   {"region_id":"rB","track_id":"B","media_id":"mB","program_start_frame":48000,"source_start_frame":0,"frame_count":48000,"utterance":{"block_id":"b0001","utterance_id":"b0003","role":"overlay"}}],
        "se_media":[{"media_id":"tap","placement_id":"se0001","path":se,"content_sha256":hash_se,"frame_count":96000,"sample_rate":48000,"channels":2}],
        "se_tracks":[{"track_id":"se","display_name":"03 SE｜tap","gain_db":0.0}],
        "se_regions":[{"region_id":"s1","placement_id":"se0001","track_id":"se","media_id":"tap","program_start_frame":0,"source_start_frame":0,"frame_count":96000,"gain_db":0.0,"pan":0.0,"fade_in_frames":0,"fade_out_frames":0}]
    })).unwrap();
    let speakers = BTreeMap::from([("A".into(), "a".into()), ("B".into(), "b".into())]);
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
        (f.check, f.ear),
        ("se_qc", "R") | ("voice_masks_voice", "L")
    )));
    projection.regions[1].utterance.as_mut().unwrap().role = "peer".into();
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
    let mut reader = otohane_io::audio::AudioReader::open(&b).unwrap();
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
    oversized.program_frame_count = i128::MAX;
    assert_eq!(
        session::validate_session_inputs(&oversized).unwrap_err(),
        "program extent must be a bounded integer sample"
    );
    oversized.regions[0].source_start_frame = i128::MAX;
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
    write_audio_f32(&voice_path, &vec![0.07; 96000 * 2], 48000, 2, "FLOAT").unwrap();
    let se: Vec<_> = (0..48000).flat_map(|_| [0.075, 0.2]).collect();
    write_audio_f32(&se_path, &se, 48000, 2, "FLOAT").unwrap();
    write_audio_f32(&other_path, &vec![0.6; 96000 * 2], 48000, 2, "FLOAT").unwrap();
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
        "v",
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
    let isolated = renderer.render(&regions, 4800, 91200, &output).unwrap();
    std::fs::write(&unused_path, unused_source_bytes).unwrap();
    assert_eq!(isolated.origin_frame, 4800);
    assert_eq!(isolated.wav.frame_count, 86400);
    assert_eq!(isolated.region_ids, regions);
    let mut reference = projection.clone();
    reference.se_regions.retain(|r| r.placement_id == "target");
    reference.se_media.retain(|m| m.placement_id == "target");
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
        verify_soundcraft_wav(&reference_path, i64::MAX).unwrap_err(),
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
            0,
            4800,
            &dir.path().join("missing.wav")
        )
        .is_err());
    assert!(renderer
        .render(&regions, 0, 96001, &dir.path().join("outside.wav"))
        .is_err());
    assert!(
        renderer.render(&regions, 0, 96000, &output).is_err(),
        "既存出力を上書きしない"
    );
    let changed_binary = dir.path().join("changed-binary");
    std::fs::write(&changed_binary, b"different renderer").unwrap();
    renderer.binary = changed_binary;
    assert!(renderer
        .render(&regions, 0, 96000, &dir.path().join("wrong-renderer.wav"))
        .unwrap_err()
        .contains("renderer changed"));
}
