use super::{
    bounce::{manifest_command, Bounce},
    session::{self, SoundcraftSession},
    wav::{restore_verified_wav, verify_soundcraft_wav},
    SoundcraftError, WavReadback,
};
use crate::build_cache::{sha256_json, BuildCache, CacheKey, CacheKind};
use crate::build_timing::{self, TimingStage};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub(super) fn stem_document(
    s: &SoundcraftSession,
    component: &str,
) -> Result<Value, SoundcraftError> {
    let mut document = s.document.clone();
    let wanted: HashSet<_> = s
        .placements
        .iter()
        .filter(|x| x.component == component)
        .map(|x| x.soundcraft_track_id)
        .collect();
    for track in document["tracks"].as_array_mut().ok_or("invalid tracks")? {
        if track["kind"] != "Master"
            && !wanted.contains(&track["id"].as_i64().ok_or("invalid track id")?)
        {
            track["mixer"]["mute"] = json!(true);
        }
    }
    Ok(document)
}

fn write_stem(root: &Path, name: &str, document: &Value) -> Result<PathBuf, SoundcraftError> {
    let path = root.join("session").join(format!("{name}.scraft"));
    std::fs::write(&path, session::json_bytes(document)?)?;
    Ok(path)
}

#[expect(
    clippy::too_many_arguments,
    reason = "The cache key and bounce depend on independent engine, session and output inputs"
)]
fn bounce_cached_voice(
    cache: &BuildCache,
    renderer_binary_sha256: &str,
    session: &SoundcraftSession,
    document: Value,
    output: &Path,
    extent: i64,
    voice_timeline_sha256: Option<&str>,
    run: impl FnOnce() -> Result<String, SoundcraftError>,
) -> Result<WavReadback, SoundcraftError> {
    let (key, media) = voice_cache_key(
        document,
        session,
        renderer_binary_sha256,
        extent,
        voice_timeline_sha256,
    )?;
    if let Ok(hit) = cache.load::<Value>(&key) {
        if media.iter().all(|m| {
            session::file_sha256(Path::new(&m.path)).is_ok_and(|sha| sha == m.content_sha256)
        }) {
            if let Ok(wave) = restore_verified_wav(cache, &hit, PAYLOAD, output, extent) {
                return Ok(wave);
            }
        }
    }
    run()?;
    let wave = build_timing::measure(TimingStage::SoundcraftWavVerify, || {
        verify_soundcraft_wav(output, extent)
    })?;
    let _ = cache.store(
        &key,
        renderer_binary_sha256,
        &json!({"stored":true}),
        &[(PAYLOAD, output)],
    );
    Ok(wave)
}

struct Job {
    component: String,
    stage: Option<TimingStage>,
    document: Option<Value>,
    path: PathBuf,
}
pub(super) fn bounce_all(
    binary: &Path,
    renderer_binary_sha256: &str,
    s: &SoundcraftSession,
    speaker_stems: Vec<(String, Value)>,
    root: &Path,
    extent: i64,
    voice_timeline_sha256: Option<&str>,
) -> Result<(Vec<Value>, std::collections::BTreeMap<String, WavReadback>), SoundcraftError> {
    let mut commands = Vec::new();
    let cache = BuildCache::from_env();
    let mut jobs = Vec::new();
    for (component, stage) in [
        ("voice", TimingStage::SoundcraftBounceVoice),
        ("se", TimingStage::SoundcraftBounceSe),
        ("mix", TimingStage::SoundcraftBounceMix),
    ] {
        let document = (component != "mix")
            .then(|| stem_document(s, component))
            .transpose()?;
        let path = match &document {
            Some(document) => write_stem(root, component, document)?,
            None => s.session_path.clone(),
        };
        commands.push(manifest_command(component, extent));
        jobs.push(Job {
            component: component.into(),
            stage: Some(stage),
            document,
            path,
        });
    }
    for (component, document) in speaker_stems {
        let path = write_stem(root, &component, &document)?;
        commands.push(manifest_command(&component, extent));
        jobs.push(Job {
            component,
            stage: None,
            document: None,
            path,
        });
    }
    let cache = &cache;
    let results: Vec<Result<(String, WavReadback), SoundcraftError>> =
        std::thread::scope(|scope| {
            let handles: Vec<_> = jobs
                .into_iter()
                .map(|job| {
                    scope.spawn(move || {
                        let Job {
                            component,
                            stage,
                            document,
                            path,
                        } = job;
                        let output_path = root.join(format!("{component}.wav"));
                        let output = output_path.to_string_lossy();
                        let bounce = Bounce::new(&output, 0, extent);
                        let run = || match stage {
                            None => bounce.run(binary, &path),
                            Some(stage) => build_timing::measure(stage, || {
                                build_timing::record_process_launch(stage);
                                bounce.run(binary, &path)
                            }),
                        };
                        let wave = match (cache.as_ref(), document) {
                            (Some(cache), Some(document)) if component == "voice" => {
                                bounce_cached_voice(
                                    cache,
                                    renderer_binary_sha256,
                                    s,
                                    document,
                                    &output_path,
                                    extent,
                                    voice_timeline_sha256,
                                    run,
                                )
                            }
                            _ => {
                                run()?;
                                let verify = || verify_soundcraft_wav(&output_path, extent);
                                if stage.is_some() {
                                    build_timing::measure(TimingStage::SoundcraftWavVerify, verify)
                                } else {
                                    verify()
                                }
                            }
                        }?;
                        Ok((component, wave))
                    })
                })
                .collect();
            handles.into_iter().map(join_bounce).collect()
        });
    let wavs = results.into_iter().collect::<Result<_, _>>()?;
    Ok((commands, wavs))
}

fn join_bounce<T>(
    handle: std::thread::ScopedJoinHandle<'_, Result<T, SoundcraftError>>,
) -> Result<T, SoundcraftError> {
    handle
        .join()
        .unwrap_or_else(|_| Err("SoundCraft bounce thread panicked".into()))
}

const SCHEMA: &str = "otohane.voice-render.v1";
const PAYLOAD: &str = "voice.wav";
fn voice_cache_key<'a>(
    mut document: Value,
    session: &'a SoundcraftSession,
    renderer_binary_sha256: &str,
    extent: i64,
    voice_timeline_sha256: Option<&str>,
) -> Result<(CacheKey, Vec<&'a session::MediaRecord>), SoundcraftError> {
    let (mut tracks, mut media_ids) = (HashSet::new(), HashSet::new());
    for placement in session.placements.iter().filter(|p| p.component == "voice") {
        tracks.insert(placement.soundcraft_track_id);
        media_ids.insert(placement.media_id.as_str());
    }
    if let Some(items) = document["tracks"].as_array_mut() {
        items.retain(|track| {
            track["kind"] == "Master" || track["id"].as_i64().is_some_and(|id| tracks.contains(&id))
        });
    }
    let stem_sha256 = sha256_json(&document)?;
    let media: Vec<_> = session
        .media
        .iter()
        .filter(|m| media_ids.contains(m.media_id.as_str()))
        .collect();
    let mut media_identity: Vec<_> = media
        .iter()
        .map(|m| {
            json!({
                "media_id":m.media_id,
                "content_sha256":m.content_sha256,
                "sample_rate":m.sample_rate,
                "channels":m.channels,
                "frame_count":m.frame_count,
            })
        })
        .collect();
    media_identity.sort_by_key(|value| value["media_id"].as_str().unwrap_or("").to_owned());
    let key = CacheKey::new(
        CacheKind::VoiceRender,
        SCHEMA,
        &key_document(
            &stem_sha256,
            renderer_binary_sha256,
            extent,
            voice_timeline_sha256,
            &media_identity,
            otohane_foundation::product_code::current(),
        ),
    )?;

    Ok((key, media))
}
fn key_document(
    stem_sha256: &str,
    renderer_binary_sha256: &str,
    extent: i64,
    voice_timeline_sha256: Option<&str>,
    media_identity: &[Value],
    product_code: &str,
) -> serde_json::Value {
    json!({
        "schema":SCHEMA,
        "voice_session_sha256":stem_sha256,
        "renderer_binary_sha256":renderer_binary_sha256,
        "start_frame":0,
        "end_frame":extent,
        "sample_rate":48000,
        "channels":2,
        "bit_depth":24,
        "product_code":product_code,
        "voice_input_sha256":voice_timeline_sha256,
        "media":media_identity,
    })
}
#[test]
fn cache_identity_is_stable() {
    assert_eq!(
        sha256_json(&key_document(
            "session",
            "binary",
            48000,
            None,
            &[],
            "product"
        ))
        .unwrap(),
        "dbe90f7d96eb52ba0aedfba66534665e431e1d9ed0068afac0c0ecc75f88a6f9"
    );
    assert_eq!(
        sha256_json(&key_document(
            "session",
            "binary",
            48000,
            Some("timeline"),
            &[],
            "product"
        ))
        .unwrap(),
        "827956297dab8cff04659d67e2a44803053d394a698ed56183aadabb11cd9dc9"
    );
}
