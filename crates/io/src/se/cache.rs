use super::{labels::parse_catalog, Asset, CatalogEntry, Labels, Layer};
use crate::{
    audio::{read_all_frames, AudioInfo, AudioReader, StableSource, VerifiedFileStamp},
    filesystem::resolve_input,
    invalid,
};
use otohane_dsp::loop_seam;
use otohane_foundation::single_flight::SingleFlight;
use otohane_plan::snapshot::ContentHash;
use sha2::{Digest, Sha256};
use std::{
    io::{self, Read, Seek},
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
struct CachedCatalog {
    entries: Arc<Vec<CatalogEntry>>,
    catalog_stamp: VerifiedFileStamp,
    labels_stamp: VerifiedFileStamp,
}

impl CachedCatalog {
    fn verify_current(&self) -> io::Result<()> {
        self.catalog_stamp.verify_current()?;
        self.labels_stamp.verify_current()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct LabelsKey {
    labels_sha256: ContentHash,
    catalog_identity: ContentHash,
    work_root: PathBuf,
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
            let entries = parse_catalog(catalog.stamp.path(), &catalog.text, &labels.text)?;
            Ok(CachedCatalog {
                entries: Arc::new(entries),
                catalog_stamp: catalog.stamp,
                labels_stamp: labels.stamp,
            })
        })?;
        cached.verify_current()?;
        Ok(Arc::clone(&cached.entries))
    }

    pub(crate) fn inspect_loop(&self, layer: &Layer) -> io::Result<()> {
        let key = loop_key(layer);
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
            &asset.sha256.to_hex(),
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

#[derive(Debug, Clone)]
pub(crate) struct VerifiedSeAsset {
    path: PathBuf,
    pub(crate) sha256: ContentHash,
    pub(crate) info: AudioInfo,
    pub(crate) stamp: VerifiedFileStamp,
}

impl VerifiedSeAsset {
    fn for_entry(&self, entry: &CatalogEntry) -> Asset {
        Asset {
            id: entry.id.clone(),
            category_id: entry.category_id.clone(),
            path: self.path.clone(),
            sha256: self.sha256,
            rate: self.info.sample_rate,
            channels: self.info.channels,
            frames: self.info.frames,
        }
    }
}

fn loop_key(layer: &Layer) -> LoopInspectionKey {
    LoopInspectionKey {
        sha256: layer.asset.sha256,
        start: layer.start,
        end: layer.end,
        rate: layer.asset.rate,
        channels: layer.asset.channels,
        frames: layer.asset.frames,
    }
}

fn inspect_loop_uncached(layer: &Layer) -> io::Result<()> {
    let asset = &layer.asset;
    crate::audio::with_verified_audio(&asset.path, asset.sha256, |reader| {
        let info = reader.info();
        if (info.sample_rate, info.channels, info.frames)
            != (asset.rate, asset.channels, asset.frames)
        {
            return Err(invalid("SE loop asset geometry differs from its snapshot"));
        }
        let samples = read_all_frames(reader)?;
        let start = usize::try_from(layer.start).map_err(invalid)?;
        let end = usize::try_from(layer.end).map_err(invalid)?;
        let report = loop_seam::inspect_samples(
            &samples,
            info.channels as usize,
            info.sample_rate,
            start,
            end,
        )
        .map_err(invalid)?;
        if !report.findings.is_empty() {
            return Err(invalid(report.summary()));
        }
        Ok(())
    })
}

pub(super) fn probe_wav(source: &mut StableSource) -> io::Result<AudioInfo> {
    let shown_path = source.path().display().to_string();
    let file = source.file();
    file.rewind()?;
    let mut magic = [0u8; 4];
    file.read_exact(&mut magic)
        .map_err(|e| invalid(format!("unreadable SE audio {shown_path}: {e}")))?;
    file.rewind()?;
    if &magic != b"RIFF" && &magic != b"RF64" {
        return Err(invalid(format!(
            "unsupported SE audio format (WAV required): {shown_path}"
        )));
    }
    let info = AudioReader::open_file(file.try_clone()?)?.info();
    if !(1..=2).contains(&info.channels) || info.frames == 0 || info.sample_rate == 0 {
        return Err(invalid(format!(
            "invalid WAV SE asset geometry: {shown_path}"
        )));
    }
    Ok(info)
}

pub(super) fn asset(entry: &CatalogEntry, cache: &SePreparationCache) -> io::Result<Asset> {
    let key = AssetKey::new(
        &entry.path,
        &entry.sha256,
        entry.rate,
        entry.channels,
        entry.frames,
    )?;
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
        Ok(VerifiedSeAsset {
            path: entry.path.clone(),
            sha256: digest,
            info,
            stamp,
        })
    })?;
    verified.stamp.verify_current()?;
    Ok(verified.for_entry(entry))
}

impl Labels {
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
            work_root: work_root.to_path_buf(),
        };
        let labels = cache.labels.get_or_try_init(key, || {
            Self::from_text(&input.text, work_root, catalog, cache)
        })?;
        input.stamp.verify_current()?;
        Ok(labels)
    }
}
