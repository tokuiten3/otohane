use super::{
    read_yaml_list, AssetsSource, ManifestFile, SeLibraryAsset, SeLibraryManifest, SoundsSource,
    SE_LIBRARY_SCHEMA_VERSION,
};
use crate::{
    audio::StableSource,
    invalid,
    se::{
        cache::probe_wav,
        paths::{exists_no_symlink, metadata_no_symlink, parent_dir, portable_path},
    },
    snapshot::hash_file,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
};
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct IndexReport {
    pub library_path: PathBuf,
    pub assets_path: PathBuf,
    pub total_assets: usize,
    pub added: usize,
    pub updated: usize,
    pub preserved_categories: usize,
    pub removed: usize,
}

struct IndexedFile {
    key: String,
    asset_path: String,
    source_path: PathBuf,
    file: PathBuf,
    kept_id: Option<String>,
}

pub fn index_directory(dir: &Path, out_library: &Path) -> io::Result<IndexReport> {
    if !metadata_no_symlink(dir)?.is_dir() {
        return Err(invalid(format!(
            "SE index source is not a directory: {}",
            dir.display()
        )));
    }
    let out_dir = parent_dir(out_library);
    let manifest = match read_existing_manifest(out_library)? {
        Some(manifest) => manifest,
        None => SeLibraryManifest {
            schema: SE_LIBRARY_SCHEMA_VERSION.to_owned(),
            id: derive_library_id(dir, out_dir),
            loudness_reference_lufs: None,
            categories: BTreeMap::new(),
            assets: AssetsSource::File("assets.yaml".into()),
            sounds: None,
        },
    };

    let (assets_rel, assets_path) = match &manifest.assets {
        AssetsSource::File(rel) => (rel.clone(), resolve_output_relative(out_dir, rel)?),
        AssetsSource::Inline(_) => ("assets.yaml".into(), out_dir.join("assets.yaml")),
    };
    let sounds_path = match &manifest.sounds {
        Some(SoundsSource::File(rel)) => Some(resolve_output_relative(out_dir, rel)?),
        Some(SoundsSource::Inline(_)) | None => None,
    };
    reject_collisions(out_library, &assets_path, sounds_path.as_deref())?;

    let assets_dir = parent_dir(&assets_path);
    fs::create_dir_all(out_dir)?;
    fs::create_dir_all(assets_dir)?;

    let existing_assets = match &manifest.assets {
        AssetsSource::Inline(list) => list.clone(),
        AssetsSource::File(_) if exists_no_symlink(&assets_path)? => {
            read_yaml_list(&assets_path, "assets")?
        }
        AssetsSource::File(_) => Vec::new(),
    };
    let mut existing = BTreeMap::new();
    for asset in existing_assets {
        existing.insert(nfc_key(&portable_path(&asset.path)?), asset);
    }

    let mut used_ids = BTreeSet::new();
    let mut files = discover_files(dir, assets_dir)?;
    for file in &mut files {
        file.kept_id = existing
            .get(&file.key)
            .map(|asset| asset.id.clone())
            .filter(|id| !id.trim().is_empty() && !id.starts_with("path:"))
            .filter(|id| used_ids.insert(id.clone()));
    }
    let indexed: BTreeSet<_> = files.iter().map(|file| file.key.clone()).collect();
    let removed = existing
        .keys()
        .filter(|key| !indexed.contains(*key))
        .count();

    let mut assets = Vec::with_capacity(files.len());
    let mut added = 0;
    let mut updated = 0;
    let mut preserved_categories = 0;
    for file in files {
        let mut source = StableSource::open(&file.file)?;
        probe_wav(&mut source)?;
        let sha256 = hash_file(source.file())?.to_hex();
        source.verify()?;

        let previous = existing.get(&file.key);
        match previous {
            Some(previous) => {
                updated += usize::from(!previous.sha256.eq_ignore_ascii_case(&sha256));
                preserved_categories += usize::from(previous.category.is_some());
            }
            None => added += 1,
        }
        assets.push(SeLibraryAsset {
            id: match file.kept_id {
                Some(id) => id,
                None => allocate_asset_id(&file.source_path, &mut used_ids)?,
            },
            path: file.asset_path.into(),
            sha256,
            category: previous.and_then(|asset| asset.category.clone()),
        });
    }

    let assets_yaml = serde_yaml::to_string(&assets).map_err(invalid)?;
    let manifest_yaml = serde_yaml::to_string(&SeLibraryManifest {
        assets: AssetsSource::File(assets_rel),
        ..manifest
    })
    .map_err(invalid)?;
    write_yaml_file(&assets_path, &assets_yaml)?;
    write_yaml_file(out_library, &manifest_yaml)?;

    Ok(IndexReport {
        library_path: out_library.to_path_buf(),
        assets_path,
        total_assets: assets.len(),
        added,
        updated,
        preserved_categories,
        removed,
    })
}

fn read_existing_manifest(path: &Path) -> io::Result<Option<SeLibraryManifest>> {
    if !exists_no_symlink(path)? {
        return Ok(None);
    }
    let manifest = ManifestFile::open(path)?.parse().map_err(invalid)?;
    if manifest.schema != SE_LIBRARY_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported SE library schema: {}",
            manifest.schema
        )));
    }
    Ok(Some(manifest))
}

fn reject_collisions(manifest: &Path, assets: &Path, sounds: Option<&Path>) -> io::Result<()> {
    let collision = |pair: &str, path: &Path| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("SE library {pair} path: {}", path.display()),
        )
    };
    let manifest_key = normalize_path_for_comparison(manifest)?;
    let assets_key = normalize_path_for_comparison(assets)?;
    if manifest_key == assets_key {
        return Err(collision("manifest path collides with assets", manifest));
    }
    let Some(sounds) = sounds else {
        return Ok(());
    };
    let sounds_key = normalize_path_for_comparison(sounds)?;
    if manifest_key == sounds_key {
        return Err(collision("manifest path collides with sounds", manifest));
    }
    if assets_key == sounds_key {
        return Err(collision("assets path collides with sounds", assets));
    }
    Ok(())
}

fn resolve_output_relative(base: &Path, rel: &Path) -> io::Result<PathBuf> {
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return Err(invalid(format!(
            "expected relative path, got: {}",
            rel.display()
        )));
    }
    let mut current = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => current.push(".."),
            Component::Normal(part) => {
                current.push(part);
                exists_no_symlink(&current)?;
            }
            Component::RootDir | Component::Prefix(_) => {
                return Err(invalid(format!(
                    "expected relative path, got absolute path: {}",
                    rel.display()
                )));
            }
        }
    }
    Ok(current)
}

fn discover_files(dir: &Path, assets_dir: &Path) -> io::Result<Vec<IndexedFile>> {
    let mut paths = Vec::new();
    collect_audio_files(dir, &mut paths)?;
    let mut files = Vec::with_capacity(paths.len());
    for file in paths {
        let asset_path = portable_path(&relative_path(assets_dir, &file)?)?;
        files.push(IndexedFile {
            key: nfc_key(&asset_path),
            asset_path,
            source_path: relative_path(dir, &file)?,
            file,
            kept_id: None,
        });
    }
    files.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(files)
}

fn collect_audio_files(dir: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(dir)? {
        entries.push(entry?);
    }
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let meta = metadata_no_symlink(&path)?;
        if meta.is_dir() {
            collect_audio_files(&path, out)?;
        } else if meta.is_file() && is_supported_audio_extension(&path) {
            out.push(path);
        }
    }
    Ok(())
}

fn is_supported_audio_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
}

fn nfc_key(portable_path: &str) -> String {
    portable_path.nfc().collect()
}

fn relative_path(from_dir: &Path, to_file: &Path) -> io::Result<PathBuf> {
    let from = fs::canonicalize(from_dir)?;
    let to = fs::canonicalize(to_file)?;
    let from_parts: Vec<_> = from.components().collect();
    let to_parts: Vec<_> = to.components().collect();
    let common = from_parts
        .iter()
        .zip(to_parts.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let mut result = PathBuf::new();
    for _ in common..from_parts.len() {
        result.push("..");
    }
    for part in &to_parts[common..] {
        result.push(part.as_os_str());
    }
    if result.as_os_str().is_empty() {
        return Err(invalid("cannot compute relative path to audio file"));
    }
    Ok(result)
}

fn allocate_asset_id(rel_from_source: &Path, used: &mut BTreeSet<String>) -> io::Result<String> {
    let without_ext = rel_from_source.with_extension("");
    let raw_base = portable_path(&without_ext)?;
    let base = if raw_base.starts_with("path:") {
        format!("asset_{raw_base}")
    } else {
        raw_base
    };
    if used.insert(base.clone()) {
        return Ok(base);
    }
    if let Some(ext) = rel_from_source.extension().and_then(|e| e.to_str()) {
        let with_ext = format!("{base}_{}", ext.to_ascii_lowercase());
        if used.insert(with_ext.clone()) {
            return Ok(with_ext);
        }
    }
    let mut suffix = 2u64;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used.insert(candidate.clone()) {
            return Ok(candidate);
        }
        suffix = suffix
            .checked_add(1)
            .ok_or_else(|| invalid("asset id suffix overflow"))?;
    }
}

fn derive_library_id(source_dir: &Path, out_dir: &Path) -> String {
    let candidate = out_dir
        .file_name()
        .or_else(|| source_dir.file_name())
        .and_then(|name| name.to_str())
        .map(str::trim)
        .filter(|name| !name.is_empty());
    candidate.unwrap_or("default").to_owned()
}

fn normalize_path_for_comparison(path: &Path) -> io::Result<PathBuf> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let mut lexical = PathBuf::new();
    for component in abs.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                lexical.pop();
            }
            Component::Normal(part) => match part.to_str() {
                Some(text) => lexical.push(text.nfc().collect::<String>()),
                None => lexical.push(part),
            },
            Component::RootDir | Component::Prefix(_) => {
                lexical.push(component.as_os_str());
            }
        }
    }
    let mut existing = lexical.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let Some(name) = existing.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        match existing.parent() {
            Some(parent) => existing = parent,
            None => break,
        }
    }
    let mut normalized = if existing.exists() {
        fs::canonicalize(existing)?
    } else {
        existing.to_path_buf()
    };
    for part in tail.into_iter().rev() {
        normalized.push(part);
    }
    Ok(normalized)
}

fn write_yaml_file(path: &Path, content: &str) -> io::Result<()> {
    let write = |file: &mut fs::File| file.write_all(content.as_bytes());
    if exists_no_symlink(path)? {
        crate::filesystem::replace_file(path, parent_dir(path), write)
    } else {
        crate::filesystem::publish_file(path, write)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{check_library, LoadedSeLibrary};
    use super::*;
    use otohane_audio::media::wave::write_pcm24;

    fn write_wav(path: &Path, frames: usize) -> io::Result<()> {
        fs::create_dir_all(parent_dir(path))?;
        write_pcm24(path, &vec![0; frames], 48_000, 1)
    }

    #[test]
    fn index_directory_scans_wav_only_and_preserves_categories() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        write_wav(&audio_dir.join("b/knock.wav"), 4_800).expect("write wav b");
        write_wav(&audio_dir.join("a/rain.wav"), 9_600).expect("write wav a");
        fs::write(audio_dir.join("click.flac"), b"fLaC\x80\x00\x00\x22").expect("write flac");
        fs::write(audio_dir.join("readme.txt"), "ignored").expect("write txt");

        let lib_path = dir.path().join("se/library.yaml");
        let first = index_directory(&audio_dir, &lib_path).expect("first index");
        assert_eq!(first.total_assets, 2);
        assert_eq!(first.added, 2);
        assert_eq!(first.updated, 0);
        assert_eq!(first.preserved_categories, 0);
        assert_eq!(first.removed, 0);

        assert!(check_library(&lib_path).expect("check digests").valid);
        let loaded = LoadedSeLibrary::load_for_work(&lib_path).expect("load library");
        assert_eq!(loaded.assets.len(), 2);
        assert_eq!(
            loaded.assets.keys().cloned().collect::<Vec<_>>(),
            vec!["a/rain", "b/knock"]
        );

        let mut assets: Vec<SeLibraryAsset> =
            serde_yaml::from_str(&fs::read_to_string(&first.assets_path).expect("read assets"))
                .expect("parse assets");
        assets[0].category = Some("ambient".into());
        fs::write(
            &first.assets_path,
            serde_yaml::to_string(&assets).expect("serialize assets"),
        )
        .expect("write assets");

        let second = index_directory(&audio_dir, &lib_path).expect("second index");
        assert_eq!(second.total_assets, 2);
        assert_eq!(second.added, 0);
        assert_eq!(second.updated, 0);
        assert_eq!(second.preserved_categories, 1);
        assert_eq!(second.removed, 0);

        assert!(check_library(&lib_path).expect("recheck digests").valid);
        let reloaded = LoadedSeLibrary::load_for_work(&lib_path).expect("reload library");
        assert_eq!(
            reloaded.assets["a/rain"].category_id.as_deref(),
            Some("ambient")
        );
    }

    #[test]
    fn index_directory_preserves_custom_ids_inline_assets_and_nfc_paths() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        let z_wav = audio_dir.join("z_sound.wav");
        let nfd_wav = audio_dir.join("か\u{3099}.wav");
        write_wav(&z_wav, 4_800).expect("write z");
        write_wav(&nfd_wav, 4_800).expect("write nfd");
        let z_sha = crate::snapshot::hash_path(&z_wav).expect("hash z").to_hex();
        let nfd_sha = crate::snapshot::hash_path(&nfd_wav)
            .expect("hash nfd")
            .to_hex();

        let lib_path = dir.path().join("se/library.yaml");
        fs::create_dir_all(dir.path().join("se")).expect("mkdir se");
        fs::write(
            &lib_path,
            format!(
                concat!(
                    "schema: otohane.se-library.v1\n",
                    "id: custom_lib\n",
                    "assets:\n",
                    "  - id: a_new\n",
                    "    path: ../audio/z_sound.wav\n",
                    "    sha256: {z_sha}\n",
                    "    category: custom_cat\n",
                    "  - id: ga_custom\n",
                    "    path: ../audio/が.wav\n",
                    "    sha256: {nfd_sha}\n",
                    "    category: jp_cat\n",
                ),
                z_sha = z_sha,
                nfd_sha = nfd_sha,
            ),
        )
        .expect("write inline manifest");

        write_wav(&audio_dir.join("a_new.wav"), 4_800).expect("write colliding new file");
        let report = index_directory(&audio_dir, &lib_path).expect("reindex");
        assert_eq!(report.total_assets, 3);
        assert_eq!(report.added, 1);
        assert_eq!(report.preserved_categories, 2);
        assert_eq!(report.removed, 0);

        assert!(check_library(&lib_path).expect("check digests").valid);
        let loaded = LoadedSeLibrary::load_for_work(&lib_path).expect("load reindexed");
        assert!(loaded.assets.contains_key("a_new"));
        assert!(loaded.assets["a_new"]
            .path
            .to_string_lossy()
            .ends_with("z_sound.wav"));
        assert_eq!(
            loaded.assets["a_new"].category_id.as_deref(),
            Some("custom_cat")
        );
        assert!(loaded.assets.contains_key("ga_custom"));
        assert_eq!(
            loaded.assets["ga_custom"].category_id.as_deref(),
            Some("jp_cat")
        );
        let new_file_asset = loaded
            .assets
            .values()
            .find(|a| a.path.to_string_lossy().ends_with("a_new.wav"))
            .expect("new file indexed");
        assert_ne!(new_file_asset.id, "a_new");
    }

    #[test]
    fn index_directory_rejects_manifest_assets_and_sounds_path_collisions() {
        let dir = tempfile::tempdir().expect("tempdir");
        let audio_dir = dir.path().join("audio");
        write_wav(&audio_dir.join("bell.wav"), 4_800).expect("write wav");

        let colliding_assets = dir.path().join("fresh/assets.yaml");
        let err = index_directory(&audio_dir, &colliding_assets)
            .expect_err("--out .../assets.yaml must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with assets"), "{err}");
        assert!(!colliding_assets.exists());

        let sounds_dir = dir.path().join("sounds_collision");
        fs::create_dir_all(&sounds_dir).expect("mkdir sounds_collision");
        let colliding_sounds = sounds_dir.join("sounds.yaml");
        let original_sounds_manifest = concat!(
            "schema: otohane.se-library.v1\n",
            "id: bad_sounds\n",
            "assets: assets.yaml\n",
            "sounds: ./sounds.yaml\n",
        );
        fs::write(&colliding_sounds, original_sounds_manifest).expect("write manifest");
        let err = index_directory(&audio_dir, &colliding_sounds)
            .expect_err("--out .../sounds.yaml colliding with sounds must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with sounds"), "{err}");
        assert_eq!(
            fs::read_to_string(&colliding_sounds).expect("read preserved manifest"),
            original_sounds_manifest
        );

        let shared_dir = dir.path().join("assets_sounds_collision");
        fs::create_dir_all(&shared_dir).expect("mkdir shared_dir");
        let shared_lib = shared_dir.join("library.yaml");
        fs::write(
            &shared_lib,
            concat!(
                "schema: otohane.se-library.v1\n",
                "id: bad_shared\n",
                "assets: shared.yaml\n",
                "sounds: sub/../shared.yaml\n",
            ),
        )
        .expect("write shared manifest");
        let err = index_directory(&audio_dir, &shared_lib).expect_err("assets == sounds must fail");
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        assert!(err.to_string().contains("collides with sounds"), "{err}");
        assert!(!shared_dir.join("shared.yaml").exists());
    }
}
