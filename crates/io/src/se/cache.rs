use super::{
    labels::parse_catalog_for_labels, Asset, CatalogEntry, Labels, Layer, VerifiedSeAsset,
};
use crate::{
    audio::{AudioReader, StableSource, VerifiedFileStamp},
    filesystem::resolve_input,
    invalid,
};
use otohane_dsp::loop_seam;
use otohane_foundation::single_flight::SingleFlight;
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct AssetKey {
    path: PathBuf,
    sha256: String,
    rate: u32,
    channels: u32,
    frames: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LoopInspectionKey {
    sha256: ContentHash,
    start: u64,
    end: u64,
    rate: u32,
    channels: u32,
    frames: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct CatalogKey {
    paths: [PathBuf; 2],
    stamps: [(u64, u64, u64, i128, i128); 2],
    digests: [ContentHash; 2],
}

#[derive(Debug, Clone)]
pub(crate) struct StableText {
    pub(crate) text: String,
    pub(crate) stamp: VerifiedFileStamp,
    pub(crate) sha256: ContentHash,
}

impl StableText {
    pub(crate) fn read(path: &Path) -> io::Result<Self> {
        let mut source = StableSource::open(path)?;
        let mut text = String::new();
        source.file().read_to_string(&mut text)?;
        let stamp = source.stamp()?;
        let sha256 = ContentHash::from(<[u8; 32]>::from(Sha256::digest(text.as_bytes())));
        Ok(Self {
            text,
            stamp,
            sha256,
        })
    }
}

#[derive(Debug, Clone)]
pub(crate) struct CachedCatalog {
    entries: Arc<Vec<CatalogEntry>>,
    pub(crate) labels: Arc<StableText>,
    stamp: VerifiedFileStamp,
}

impl CachedCatalog {
    pub(crate) fn verify_current(&self) -> io::Result<()> {
        self.stamp.verify_current()?;
        self.labels.stamp.verify_current()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LabelsKey {
    labels_sha256: ContentHash,
    catalog_identity: ContentHash,
    work_root: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct SePreparationCache {
    catalogs: SingleFlight<CatalogKey, CachedCatalog>,
    labels: SingleFlight<LabelsKey, Labels>,
    assets: SingleFlight<AssetKey, VerifiedSeAsset>,
    loops: SingleFlight<LoopInspectionKey, ()>,
}

impl SePreparationCache {
    pub(crate) fn catalog(&self, path: &Path, labels: &Path) -> io::Result<Arc<Vec<CatalogEntry>>> {
        let catalog = StableText::read(path)?;
        let labels = StableText::read(labels)?;
        let key = CatalogKey {
            paths: [
                catalog.stamp.path().to_path_buf(),
                labels.stamp.path().to_path_buf(),
            ],
            stamps: [catalog.stamp.identity(), labels.stamp.identity()],
            digests: [catalog.sha256, labels.sha256],
        };
        let cached = self.catalogs.get_or_try_init(key, || -> io::Result<_> {
            let entries =
                parse_catalog_for_labels(catalog.stamp.path(), &catalog.text, &labels.text)?;
            Ok(CachedCatalog {
                entries: Arc::new(entries),
                stamp: catalog.stamp,
                labels: Arc::new(labels),
            })
        })?;
        cached.verify_current()?;
        Ok(Arc::clone(&cached.entries))
    }

    pub(crate) fn inspect_loop_or_cache(&self, layer: &Layer) -> io::Result<()> {
        let key = loop_key(layer)?;
        if let Ok(verified) = self.verified_asset(&layer.asset) {
            self.loops.get_or_try_init(key, || {
                inspect_loop_uncached(layer)?;
                verified.stamp.verify_current()
            })?;
            return verified.stamp.verify_current();
        }
        self.loops
            .get_or_try_init(key, || inspect_loop_uncached(layer))?;
        Ok(())
    }

    pub(crate) fn verified_asset(&self, asset: &Asset) -> io::Result<Arc<VerifiedSeAsset>> {
        let key = AssetKey::new(
            &asset.path,
            &asset.sha256,
            asset.rate,
            asset.channels,
            asset.frames,
        )?;
        let asset = self
            .assets
            .get_ready(&key)
            .ok_or_else(|| invalid("SE loop asset was not verified by preparation"))?;
        asset.stamp.verify_current()?;
        Ok(asset)
    }
}

fn catalog_identity(entries: &[CatalogEntry]) -> ContentHash {
    let mut hash = Sha256::new();
    hash.update(b"otohane.se-catalog-content.v1\0");
    let field = |hash: &mut Sha256, bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    for entry in entries {
        field(&mut hash, entry.id.as_bytes());
        field(
            &mut hash,
            entry.category_id.as_deref().unwrap_or("").as_bytes(),
        );
        field(&mut hash, entry.path.as_os_str().as_encoded_bytes());
        field(&mut hash, entry.sha256.to_ascii_lowercase().as_bytes());
        hash.update(entry.rate.to_le_bytes());
        hash.update(entry.channels.to_le_bytes());
        hash.update(entry.frames.to_le_bytes());
    }
    ContentHash::from(<[u8; 32]>::from(hash.finalize()))
}

impl AssetKey {
    fn new(path: &Path, sha256: &str, rate: u32, channels: u32, frames: u64) -> io::Result<Self> {
        Ok(Self {
            path: resolve_input(path)?,
            sha256: sha256.to_ascii_lowercase(),
            rate,
            channels,
            frames,
        })
    }
}
impl VerifiedSeAsset {
    fn for_entry(&self, entry: &CatalogEntry) -> Asset {
        Asset {
            id: entry.id.clone(),
            category_id: entry.category_id.clone(),
            ..self.asset.clone()
        }
    }
}

pub(crate) fn inspect_loop_cached(layer: &Layer, cache: &SePreparationCache) -> io::Result<()> {
    cache.inspect_loop_or_cache(layer)
}

fn loop_key(layer: &Layer) -> io::Result<LoopInspectionKey> {
    let sha = ContentHash::parse_hex(&layer.asset.sha256).map_err(invalid)?;
    Ok(LoopInspectionKey {
        sha256: sha,
        start: layer.start,
        end: layer.end,
        rate: layer.asset.rate,
        channels: layer.asset.channels,
        frames: layer.asset.frames,
    })
}

fn inspect_loop_uncached(layer: &Layer) -> io::Result<()> {
    let asset = &layer.asset;
    let sha = ContentHash::parse_hex(&asset.sha256).map_err(invalid)?;
    crate::audio::with_verified_audio(&asset.path, sha, |reader| {
        let info = reader.info();
        if (info.sample_rate, info.channels, info.frames)
            != (asset.rate, asset.channels, asset.frames)
        {
            return Err(invalid("SE loop asset geometry differs from its snapshot"));
        }
        let frames = usize::try_from(info.frames).map_err(invalid)?;
        let channels = info.channels as usize;
        let mut samples = vec![
            0.0;
            frames
                .checked_mul(channels)
                .ok_or_else(|| invalid("SE loop size overflow"))?
        ];
        if reader.read_frames(&mut samples)? != frames {
            return Err(invalid("unexpected end of SE loop asset"));
        }
        let start = usize::try_from(layer.start).map_err(invalid)?;
        let end = usize::try_from(layer.end).map_err(invalid)?;
        let report = loop_seam::inspect_samples(&samples, channels, info.sample_rate, start, end)
            .map_err(invalid)?;
        if !report.findings.is_empty() {
            return Err(invalid(report.summary()));
        }
        Ok(())
    })
}

pub(super) fn asset(entry: &CatalogEntry, cache: &SePreparationCache) -> io::Result<Asset> {
    let key = AssetKey::new(
        &entry.path,
        &entry.sha256,
        entry.rate,
        entry.channels,
        entry.frames,
    )?;
    if let Some(cached) = cache.assets.get_ready(&key) {
        cached.stamp.verify_current()?;
        if cached.asset.sha256 != entry.sha256.to_ascii_lowercase()
            || cached.asset.rate != entry.rate
            || cached.asset.channels != entry.channels
            || cached.asset.frames != entry.frames
        {
            return Err(invalid(
                "SE asset differs from catalog identity or geometry",
            ));
        }
        return Ok(cached.for_entry(entry));
    }
    let verified = cache.assets.get_or_try_init(key, || {
        let mut source = StableSource::open(&entry.path)?;
        let mut reader = AudioReader::open_file(source.file().try_clone()?)?;
        let info = reader.info();
        if !(1..=2).contains(&info.channels) || info.frames == 0 {
            return Err(invalid("invalid SE asset geometry"));
        }
        let mut samples = vec![0.; 4096 * info.channels as usize];
        while reader.read_frames(&mut samples)? != 0 {}
        drop(reader);
        let digest = crate::snapshot::hash_file(source.file())?;
        source.verify()?;
        if !digest.to_hex().eq_ignore_ascii_case(&entry.sha256)
            || info.sample_rate != entry.rate
            || info.channels != entry.channels
            || info.frames != entry.frames
        {
            return Err(invalid(
                "SE asset differs from catalog identity or geometry",
            ));
        }
        let stamp = source.stamp()?;
        let asset = Asset {
            id: entry.id.clone(),
            category_id: entry.category_id.clone(),
            path: entry.path.clone(),
            sha256: digest.to_hex(),
            rate: info.sample_rate,
            channels: info.channels,
            frames: info.frames,
        };
        Ok(VerifiedSeAsset { asset, info, stamp })
    })?;
    verified.stamp.verify_current()?;
    Ok(verified.for_entry(entry))
}

impl Labels {
    pub fn load(path: &Path, catalog: &[CatalogEntry]) -> io::Result<Self> {
        let cache = SePreparationCache::default();
        Ok((*Self::load_with_cache(path, catalog, &cache)?).clone())
    }

    pub(crate) fn load_with_cache(
        path: &Path,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Arc<Self>> {
        let input = StableText::read(path)?;
        Self::load_verified(&input, catalog, cache)
    }

    pub(crate) fn load_in_work_with_cache(
        path: &Path,
        work_root: &Path,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Arc<Self>> {
        let input = StableText::read(path)?;
        let key = LabelsKey {
            labels_sha256: input.sha256,
            catalog_identity: catalog_identity(catalog),
            work_root: Some(work_root.to_path_buf()),
        };
        let labels = cache.labels.get_or_try_init(key, || {
            Self::from_text_in_root(&input.text, Some(work_root), catalog, cache)
        })?;
        input.stamp.verify_current()?;
        Ok(labels)
    }

    pub(crate) fn load_verified(
        input: &StableText,
        catalog: &[CatalogEntry],
        cache: &SePreparationCache,
    ) -> io::Result<Arc<Self>> {
        let key = LabelsKey {
            labels_sha256: input.sha256,
            catalog_identity: catalog_identity(catalog),
            work_root: None,
        };
        let labels = cache
            .labels
            .get_or_try_init(key, || Self::from_text(&input.text, catalog, cache))?;
        input.stamp.verify_current()?;
        Ok(labels)
    }
}
