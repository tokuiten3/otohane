use super::{
    bounce::Bounce,
    session::{self, file_sha256},
    verify_soundcraft_wav, ProjectionRender, WavReadback,
};
use crate::build_cache::{sha256_json, BuildCache, CacheKind};
use crate::build_timing::{self, TimingStage};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

pub struct IsolatedSeRenderer {
    binary: PathBuf,
    document: Value,
    placements: Vec<session::Placement>,
    frame_count: i64,
    renderer_binary_sha256: String,
    bound_media: std::collections::BTreeMap<i64, (PathBuf, String)>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IsolatedSeRender {
    pub path: PathBuf,
    pub origin_frame: i64,
    pub region_ids: Vec<String>,
    pub wav: WavReadback,
    pub renderer_binary_sha256: String,
    pub isolated_session_sha256: String,
}

struct IsolatedSession<'a> {
    document: Value,
    media: Vec<&'a (PathBuf, String)>,
}

impl IsolatedSeRenderer {
    pub fn open_for_projection(
        binary: &Path,
        rendered: &Path,
        projection: &ProjectionRender,
    ) -> Result<Self, String> {
        let manifest: Value = serde_json::from_slice(
            &std::fs::read(rendered.join("render-manifest.json")).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        if manifest["schema_version"] != projection.schema_version {
            return Err("isolated SE requires a SoundCraft program manifest".into());
        }
        let binary = session::absolute(&binary.to_string_lossy())?;
        let renderer_binary_sha256 = file_sha256(&binary)?;
        if manifest["soundcraft"]["binary_sha256"].as_str() != Some(renderer_binary_sha256.as_str())
        {
            return Err("isolated SE renderer differs from the program renderer".into());
        }
        let placements = serde_json::to_value(&projection.placements).map_err(|e| e.to_string())?;
        let media = serde_json::to_value(&projection.media).map_err(|e| e.to_string())?;
        if manifest["snapshot_sha256"] != projection.snapshot_sha256
            || manifest["ir_sha256"] != projection.ir_sha256
            || manifest["session_sha256"] != projection.session_sha256
            || renderer_binary_sha256 != projection.soundcraft.binary_sha256
            || manifest["placements"] != placements
            || manifest["media"] != media
        {
            return Err("isolated SE manifest differs from verified program readback".into());
        }
        let session_path =
            session::absolute(&rendered.join("session/program.scraft").to_string_lossy())?;
        let document_bytes = std::fs::read(&session_path).map_err(|e| e.to_string())?;
        let session_sha256 = format!("{:x}", Sha256::digest(&document_bytes));
        if manifest["session_sha256"].as_str() != Some(session_sha256.as_str()) {
            return Err("isolated SE session differs from the program manifest".into());
        }
        let mut document: Value =
            serde_json::from_slice(&document_bytes).map_err(|e| e.to_string())?;
        if document["sample_rate"] != 48000 {
            return Err("isolated SE requires the original 48000 Hz program".into());
        }
        let parent = session_path.parent().ok_or("session has no parent")?;
        for source in document["sources"]
            .as_array_mut()
            .ok_or("invalid session sources")?
        {
            let path = source["path"]
                .as_str()
                .ok_or("session source has no path")?;
            if !Path::new(path).is_absolute() {
                source["path"] = json!(parent.join(path));
            }
        }
        let frame_count = manifest["wavs"]["mix"]["frame_count"]
            .as_i64()
            .filter(|v| *v > 0)
            .ok_or("program manifest has no frame count")?;
        let placements =
            serde_json::from_value(manifest["placements"].clone()).map_err(|e| e.to_string())?;
        let bound_media = projection
            .media
            .iter()
            .map(|medium| {
                (
                    medium.id,
                    (parent.join(&medium.path), medium.content_sha256.clone()),
                )
            })
            .collect();
        Ok(Self {
            binary,
            document,
            placements,
            frame_count,
            renderer_binary_sha256,
            bound_media,
        })
    }

    fn require_renderer(&self) -> Result<(), String> {
        if file_sha256(&self.binary)? != self.renderer_binary_sha256 {
            return Err("isolated SE renderer changed after the program was rendered".into());
        }
        Ok(())
    }

    pub fn render(
        &self,
        region_ids: &[String],
        start: i64,
        end: i64,
        output: &Path,
    ) -> Result<IsolatedSeRender, String> {
        if start < 0 || end <= start || end > self.frame_count {
            return Err("isolated SE range is outside the program".into());
        }
        let IsolatedSession { document, media } = self.isolated_session(region_ids)?;
        let verify_media = || -> Result<(), String> {
            for (path, sha) in &media {
                if file_sha256(path)? != *sha {
                    return Err("isolated SE media changed after program playback".into());
                }
            }
            Ok(())
        };
        let output = std::path::absolute(output).map_err(|e| e.to_string())?;
        if output.symlink_metadata().is_ok() {
            return Err("isolated SE output already exists".into());
        }
        let parent = output.parent().ok_or("isolated SE output has no parent")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let scratch = tempfile::Builder::new()
            .prefix(".isolated-se-")
            .tempdir_in(parent)
            .map_err(|e| e.to_string())?;
        let path = scratch.path().join("isolated.scraft");
        std::fs::write(&path, session::json_bytes(&document)?).map_err(|e| e.to_string())?;
        let isolated_session_sha256 = file_sha256(&path)?;
        let media_identity: Vec<_> = media.iter().map(|(_, sha)| json!({"sha256":sha})).collect();
        let mut key_document = document.clone();
        if let Some(tracks) = key_document["tracks"].as_array_mut() {
            tracks
                .retain(|track| track["kind"] == "Master" || track["mixer"]["mute"] != json!(true));
        }
        if let Some(sources) = key_document["sources"].as_array_mut() {
            for source in sources {
                source["path"] = json!("content-sha256-bound");
            }
        }
        let isolated_key_sha256 = sha256_json(&key_document).map_err(|e| e.to_string())?;
        let cache_key = sha256_json(&json!({
            "schema":"otohane.isolated-se-render.v1",
            "isolated_session_sha256":isolated_key_sha256,
            "renderer_binary_sha256":self.renderer_binary_sha256,
            "start_frame":start,
            "end_frame":end,
            "sample_rate":48000,
            "channels":2,
            "bit_depth":24,
            "product_code":otohane_foundation::product_code::current(),
            "media":media_identity,
        }))
        .map_err(|e| e.to_string())?;
        let cache = BuildCache::from_env();
        let cached = cache.as_ref().and_then(|cache| {
            let hit = cache
                .load::<serde_json::Value>(
                    CacheKind::IsolatedSe,
                    &cache_key,
                    "otohane.isolated-se-render.v1",
                )
                .ok()?;
            build_timing::measure(TimingStage::IsolatedSeMediaVerify, verify_media).ok()?;
            super::wav::restore_verified_wav(cache, &hit, "se.wav", &output, end - start).ok()
        });
        let result = (|| {
            let wav = if let Some(wav) = cached {
                wav
            } else {
                self.require_renderer()?;
                build_timing::measure(TimingStage::IsolatedSeMediaVerify, verify_media)?;
                let response = build_timing::measure(TimingStage::IsolatedSeBounce, || {
                    build_timing::record_process_launch(TimingStage::IsolatedSeBounce);
                    Bounce::new(&output.to_string_lossy(), start, end)
                        .run(&self.binary, &path)
                        .map_err(|e| e.to_string())
                })?;
                self.require_renderer()?;
                build_timing::measure(TimingStage::IsolatedSeMediaVerify, verify_media)?;
                let wav = build_timing::measure(TimingStage::SoundcraftWavVerify, || {
                    verify_soundcraft_wav(&output, end - start)
                })
                .map_err(|error| format!("{error}; SoundCraft response: {response}"))?;
                if let Some(cache) = &cache {
                    let _ = cache.store(
                        CacheKind::IsolatedSe,
                        &cache_key,
                        "otohane.isolated-se-render.v1",
                        &self.renderer_binary_sha256,
                        &json!({"stored":true}),
                        &[("se.wav", &output)],
                    );
                }
                wav
            };
            Ok(IsolatedSeRender {
                path: output.clone(),
                origin_frame: start,
                region_ids: region_ids.to_vec(),
                wav,
                renderer_binary_sha256: self.renderer_binary_sha256.clone(),
                isolated_session_sha256,
            })
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&output);
        }
        result
    }

    fn isolated_session(&self, region_ids: &[String]) -> Result<IsolatedSession<'_>, String> {
        let wanted: HashSet<_> = region_ids.iter().map(String::as_str).collect();
        if wanted.is_empty() || wanted.len() != region_ids.len() {
            return Err("isolated SE region selection must be nonempty and unique".into());
        }
        let selected: Vec<_> = self
            .placements
            .iter()
            .filter(|p| p.component == "se" && wanted.contains(p.region_id.as_str()))
            .collect();
        if selected.len() != wanted.len() {
            return Err("isolated SE region selection is not present in the program".into());
        }
        let mut clip_ids = HashSet::new();
        for placement in &selected {
            if placement.segments.is_empty() {
                clip_ids.insert(placement.clip_id);
            } else {
                for segment in &placement.segments {
                    clip_ids.insert(segment.clip_id);
                }
            }
        }
        let mut document = self.document.clone();
        let mut found = HashSet::new();
        let mut needed_sources = HashSet::new();
        for track in document["tracks"]
            .as_array_mut()
            .ok_or("invalid session tracks")?
        {
            if track["kind"] == "Master" {
                continue;
            }
            let mut contains_target = false;
            for playlist in track["playlists"]
                .as_array_mut()
                .ok_or("invalid session playlists")?
            {
                let clips = playlist["clips"]
                    .as_array_mut()
                    .ok_or("invalid session clips")?;
                clips.retain(|clip| {
                    if let Some(id) = clip["id"].as_i64().filter(|id| clip_ids.contains(id)) {
                        found.insert(id);
                        contains_target = true;
                        true
                    } else {
                        false
                    }
                });
            }
            if !contains_target {
                track["mixer"]["mute"] = json!(true);
            }
        }
        if found != clip_ids {
            return Err("isolated SE clip/segment selection differs from the session".into());
        }
        for track in document["tracks"]
            .as_array()
            .ok_or("invalid session tracks")?
        {
            if track["kind"] == "Master" {
                continue;
            }
            for playlist in track["playlists"]
                .as_array()
                .ok_or("invalid session playlists")?
            {
                for clip in playlist["clips"]
                    .as_array()
                    .ok_or("invalid session clips")?
                {
                    let content = clip["content"]
                        .as_object()
                        .ok_or("isolated SE clip has invalid content")?;
                    if content.len() != 1 || !content.contains_key("Audio") {
                        return Err("isolated SE clip has unsupported content".into());
                    }
                    needed_sources.insert(
                        content["Audio"]["source"]
                            .as_i64()
                            .ok_or("isolated SE clip has no audio source")?,
                    );
                }
            }
        }
        let sources = document["sources"]
            .as_array_mut()
            .ok_or("invalid session sources")?;
        sources.retain(|source| {
            source["id"]
                .as_i64()
                .is_some_and(|id| needed_sources.contains(&id))
        });
        let present_sources: HashSet<_> = sources
            .iter()
            .filter_map(|source| source["id"].as_i64())
            .collect();
        if present_sources != needed_sources || sources.len() != needed_sources.len() {
            return Err("isolated SE audio source inventory differs from its clips".into());
        }
        let mut checked_media = Vec::new();
        for source in sources {
            let id = source["id"]
                .as_i64()
                .ok_or("invalid isolated SE media id")?;
            let binding = self
                .bound_media
                .get(&id)
                .ok_or("isolated SE media is absent from program readback")?;
            if source["path"].as_str().map(Path::new) != Some(binding.0.as_path()) {
                return Err("isolated SE media path differs from program readback".into());
            }
            checked_media.push(binding);
        }
        Ok(IsolatedSession {
            document,
            media: checked_media,
        })
    }
}

#[cfg(test)]
mod tests;
