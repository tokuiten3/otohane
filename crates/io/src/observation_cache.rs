use crate::envelope_levels::{
    hex32, EnvelopeKey, EnvelopeLevels, EnvelopeRole, WindowLevels, ENVELOPE_SCHEMA,
    MAX_ENVELOPE_WINDOWS,
};
use otohane_dsp::synchronization::{StoredSyncReport, SyncProfile};
use otohane_foundation::single_flight::SingleFlight;
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    sync::Arc,
};

const ENVELOPE_MAGIC: &[u8; 8] = b"ACENV01\0";
const ENVELOPE_FIXED: usize = 8 + 4 + 32 + 32 + 32 + 1 + 4 + 4 + 8 + 4 + 8;
const ENVELOPE_WINDOW_BYTES: usize = 4 * 8;
const SYNC_SCHEMA: u32 = 1;
const SYNC_METHOD_VERSION: u32 = 1;

static SYNC_HITS: AtomicU64 = AtomicU64::new(0);
static SYNC_MISSES: AtomicU64 = AtomicU64::new(0);
static SYNC_MEASUREMENTS: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone)]
pub struct ObservationCache {
    root: Option<PathBuf>,
    envelopes: Arc<SingleFlight<EnvelopeKey, EnvelopeLevels>>,
    syncs: Arc<SingleFlight<SyncCacheKey, StoredSyncReport>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CacheSource {
    Disk,
    Memory,
    Measured,
}

impl ObservationCache {
    pub fn discover() -> Self {
        Self {
            root: observation_root().ok(),
            envelopes: Arc::new(SingleFlight::default()),
            syncs: Arc::new(SingleFlight::default()),
        }
    }

    pub fn disabled() -> Self {
        Self {
            root: None,
            envelopes: Arc::new(SingleFlight::default()),
            syncs: Arc::new(SingleFlight::default()),
        }
    }

    #[doc(hidden)]
    pub fn with_root_for_testing(root: PathBuf) -> Self {
        Self {
            root: normalize_cache_path(&root).ok(),
            envelopes: Arc::new(SingleFlight::default()),
            syncs: Arc::new(SingleFlight::default()),
        }
    }

    fn envelope_path(&self, key: &EnvelopeKey) -> Option<PathBuf> {
        let root = self.root.as_ref()?;
        Some(
            root.join("envelope")
                .join(format!("{}.bin", hex32(&envelope_key_digest(key)))),
        )
    }

    /// A corrupt or inaccessible entry is a cache miss.
    pub fn load_envelope(&self, key: &EnvelopeKey) -> Option<Arc<EnvelopeLevels>> {
        let path = self.envelope_path(key)?;
        let size = envelope_size(key)?;
        let levels = load_entry(&path, size, |bytes| parse_envelope(bytes, key).ok())?;
        crate::envelope_levels::record_hit();
        Some(Arc::new(levels))
    }

    pub(crate) fn load_or_measure_envelope(
        &self,
        key: EnvelopeKey,
        measure: impl FnOnce() -> io::Result<EnvelopeLevels>,
    ) -> io::Result<(Arc<EnvelopeLevels>, CacheSource)> {
        if let Some(levels) = self.load_envelope(&key) {
            return Ok((levels, CacheSource::Disk));
        }
        let mut measured = false;
        let levels = self.envelopes.get_or_try_init(key, || {
            measured = true;
            crate::envelope_levels::record_miss();
            measure()
        })?;
        if measured {
            Ok((levels, CacheSource::Measured))
        } else {
            crate::envelope_levels::record_hit();
            Ok((levels, CacheSource::Memory))
        }
    }

    pub fn store_envelope(&self, levels: &EnvelopeLevels) -> io::Result<()> {
        if !levels.validate() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid envelope observation",
            ));
        }
        let Some(path) = self.envelope_path(levels.key()) else {
            return Ok(());
        };
        let bytes = serialize_envelope(levels);
        write_cache_file(&path, &bytes, bytes.len(), |candidate| {
            parse_envelope(candidate, levels.key()).is_ok()
        })
    }

    pub fn store_envelope_nonfatal(&self, levels: &EnvelopeLevels) {
        let _ = self.store_envelope(levels);
    }

    pub(crate) fn load_or_measure_sync(
        &self,
        key: SyncCacheKey,
        profile: SyncProfile,
        measure: impl FnOnce() -> io::Result<StoredSyncReport>,
    ) -> io::Result<(StoredSyncReport, CacheSource)> {
        if let Some(report) = self.load_sync(key, profile) {
            return Ok((report, CacheSource::Disk));
        }
        let mut measured = false;
        let report = self.syncs.get_or_try_init(key, || {
            measured = true;
            record_sync_miss();
            measure()
        })?;
        if measured {
            Ok((report.as_ref().clone(), CacheSource::Measured))
        } else {
            SYNC_HITS.fetch_add(1, Ordering::Relaxed);
            Ok((report.as_ref().clone(), CacheSource::Memory))
        }
    }

    fn sync_path(&self, key: &SyncCacheKey) -> Option<PathBuf> {
        let root = self.root.as_ref()?;
        Some(
            root.join("processed-sync")
                .join(format!("{}.json", hex32(&sync_key_digest(key)))),
        )
    }

    pub fn load_sync(&self, key: SyncCacheKey, profile: SyncProfile) -> Option<StoredSyncReport> {
        let path = self.sync_path(&key)?;
        let report = load_entry(&path, sync_size_bound(key.frames, profile)?, |bytes| {
            let wrapper: SyncCacheFile = serde_json::from_slice(bytes).ok()?;
            (wrapper.report.profile == profile
                && wrapper.report.frames == key.frames
                && wrapper.valid(&key))
            .then_some(wrapper.report)
        })?;
        SYNC_HITS.fetch_add(1, Ordering::Relaxed);
        Some(report)
    }

    pub fn store_sync_for_audio(
        &self,
        edit: ContentHash,
        processed: ContentHash,
        sample_rate: u32,
        method: ContentHash,
        channels: usize,
        report: &StoredSyncReport,
    ) -> io::Result<()> {
        report
            .validate(report.frames, channels, report.profile)
            .map_err(|message| io::Error::new(io::ErrorKind::InvalidData, message))?;
        let key = SyncCacheKey {
            edit_sha256: edit,
            processed_sha256: processed,
            sample_rate,
            channels,
            frames: report.frames,
            method_sha256: method,
        };
        let payload = serde_json::to_vec(report)?;
        let wrapper = SyncCacheFile {
            schema: SYNC_SCHEMA,
            key_sha256: hex32(&sync_key_digest(&key)),
            edit_sha256: edit.to_hex(),
            processed_sha256: processed.to_hex(),
            sample_rate: key.sample_rate,
            channels: key.channels,
            frames: key.frames,
            method_sha256: method.to_hex(),
            payload_sha256: hex32(&Sha256::digest(&payload).into()),
            report: report.clone(),
        };
        let bytes = serde_json::to_vec_pretty(&wrapper)?;
        let Some(path) = self.sync_path(&key) else {
            return Ok(());
        };
        let bound = sync_size_bound(report.frames, report.profile)
            .ok_or_else(|| crate::invalid("invalid synchronization cache size"))?;
        write_cache_file(&path, &bytes, bound, |candidate| {
            serde_json::from_slice::<SyncCacheFile>(candidate)
                .is_ok_and(|stored| stored.valid(&key))
        })
    }

    pub fn store_sync_for_audio_nonfatal(
        &self,
        edit: ContentHash,
        processed: ContentHash,
        sample_rate: u32,
        method: ContentHash,
        channels: usize,
        report: &StoredSyncReport,
    ) {
        let _ = self.store_sync_for_audio(edit, processed, sample_rate, method, channels, report);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SyncCacheKey {
    pub edit_sha256: ContentHash,
    pub processed_sha256: ContentHash,
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: usize,
    pub method_sha256: ContentHash,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SyncCacheFile {
    schema: u32,
    key_sha256: String,
    edit_sha256: String,
    processed_sha256: String,
    sample_rate: u32,
    channels: usize,
    frames: usize,
    method_sha256: String,
    payload_sha256: String,
    report: StoredSyncReport,
}

impl SyncCacheFile {
    fn matches(&self, key: &SyncCacheKey) -> bool {
        self.schema == SYNC_SCHEMA
            && self.key_sha256 == hex32(&sync_key_digest(key))
            && self.edit_sha256 == key.edit_sha256.to_hex()
            && self.processed_sha256 == key.processed_sha256.to_hex()
            && self.sample_rate == key.sample_rate
            && self.channels == key.channels
            && self.frames == key.frames
            && self.method_sha256 == key.method_sha256.to_hex()
    }

    fn valid(&self, key: &SyncCacheKey) -> bool {
        self.matches(key)
            && serde_json::to_vec(&self.report)
                .is_ok_and(|payload| hex32(&Sha256::digest(&payload).into()) == self.payload_sha256)
            && self
                .report
                .validate(key.frames, key.channels, self.report.profile)
                .is_ok()
    }
}

pub fn sync_method_identity(profile: SyncProfile) -> ContentHash {
    let mut hash = Sha256::new();
    hash.update(b"otohane.processed-sync.v1\0");
    hash.update(SYNC_METHOD_VERSION.to_le_bytes());
    hash.update(otohane_dsp::synchronization::DETECTOR_VERSION.as_bytes());
    hash.update(b"\0peak-normalize-then-remove-mean\0");
    hash.update(b"three regions; stride plus tail; middle midpoint\0");
    hash.update(b"rustfft gcc-phat f64\0");
    hash.update((profile.window_frames as u64).to_le_bytes());
    hash.update((profile.search_lag_frames as u64).to_le_bytes());
    for value in [
        profile.min_ac_rms,
        profile.min_correlation,
        profile.min_phat_peak_margin,
        profile.min_correlation_margin,
    ] {
        hash.update(value.to_bits().to_le_bytes());
    }
    let digest: [u8; 32] = hash.finalize().into();
    ContentHash::from(digest)
}

fn envelope_key_digest(key: &EnvelopeKey) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"otohane.envelope-cache-key.v1\0");
    hash.update(key.source_sha256.as_bytes());
    hash.update(match key.audio_role {
        EnvelopeRole::Edit => b"edit\0",
    });
    hash.update(key.sample_rate.to_le_bytes());
    hash.update(key.channels.to_le_bytes());
    hash.update(key.frames.to_le_bytes());
    hash.update(key.window_frames.to_le_bytes());
    hash.update(key.method_sha256.as_bytes());
    hash.finalize().into()
}

fn sync_key_digest(key: &SyncCacheKey) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"otohane.processed-sync-cache-key.v1\0");
    hash.update(key.edit_sha256.as_bytes());
    hash.update(key.processed_sha256.as_bytes());
    hash.update(key.sample_rate.to_le_bytes());
    hash.update((key.channels as u64).to_le_bytes());
    hash.update((key.frames as u64).to_le_bytes());
    hash.update(key.method_sha256.as_bytes());
    hash.finalize().into()
}

fn observation_root() -> io::Result<PathBuf> {
    let base = otohane_foundation::tempspace::resolve_temp_root(None)?;
    normalize_cache_path(&base.join("cache/audio-observations/v1"))
}

fn normalize_cache_path(path: &Path) -> io::Result<PathBuf> {
    if fs::symlink_metadata(path).is_ok_and(|meta| otohane_foundation::platform::link(&meta)) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "observation cache root must not be a symlink",
        ));
    }
    let mut current = path;
    let mut missing = Vec::new();
    let canonical = loop {
        match fs::symlink_metadata(current) {
            Ok(meta) if otohane_foundation::platform::link(&meta) && current == path => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "observation cache root must not be a symlink",
                ));
            }
            Ok(_) => break fs::canonicalize(current)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                missing.push(
                    current
                        .file_name()
                        .ok_or_else(|| io::Error::other("cache path has no parent"))?
                        .to_owned(),
                );
                current = current
                    .parent()
                    .ok_or_else(|| io::Error::other("cache path has no existing ancestor"))?;
            }
            Err(error) => return Err(error),
        }
    };
    let mut normalized = canonical;
    for name in missing.into_iter().rev() {
        normalized.push(name);
    }
    Ok(normalized)
}

fn safe_cache_path(path: &Path) -> bool {
    let mut current = PathBuf::new();
    for component in path.components() {
        current.push(component.as_os_str());
        if fs::symlink_metadata(&current)
            .is_ok_and(|meta| otohane_foundation::platform::link(&meta))
        {
            return false;
        }
    }
    true
}

fn read_bounded(path: &Path, max_bytes: usize) -> io::Result<Vec<u8>> {
    if !safe_cache_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe cache path",
        ));
    }
    let file = otohane_persistence::open_source(path).map_err(io::Error::from)?;
    let size = file.metadata()?.len();
    if size > max_bytes as u64 {
        return Err(crate::invalid("oversized cache entry"));
    }
    let mut result = Vec::new();
    file.take(size + 1).read_to_end(&mut result)?;
    if result.len() as u64 != size {
        return Err(crate::invalid("cache entry size changed"));
    }
    Ok(result)
}

fn load_entry<T>(
    path: &Path,
    max_bytes: usize,
    parse: impl FnOnce(&[u8]) -> Option<T>,
) -> Option<T> {
    parse(&read_bounded(path, max_bytes).ok()?)
}

fn sync_size_bound(frames: usize, profile: SyncProfile) -> Option<usize> {
    frames
        .checked_div(profile.window_frames)?
        .checked_add(4)?
        .checked_mul(2048)?
        .checked_add(2048)
}

fn envelope_size(key: &EnvelopeKey) -> Option<usize> {
    let windows = key
        .window_count()
        .filter(|&count| count <= MAX_ENVELOPE_WINDOWS)?;
    usize::try_from(windows)
        .ok()?
        .checked_mul(ENVELOPE_WINDOW_BYTES)?
        .checked_add(ENVELOPE_FIXED + 32)
}

fn write_cache_file(
    path: &Path,
    bytes: &[u8],
    max_bytes: usize,
    valid: impl Fn(&[u8]) -> bool,
) -> io::Result<()> {
    let write =
        |file: &mut fs::File| -> otohane_persistence::Result<()> { Ok(file.write_all(bytes)?) };
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("cache path has no parent"))?;
    let read = || match read_bounded(path, max_bytes) {
        Ok(old) => Ok(valid(&old)),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::InvalidData
            ) =>
        {
            Ok(false)
        }
        Err(e) => Err(e),
    };
    let publish = || otohane_persistence::publish_file(path, write, 0o600).map_err(io::Error::from);
    if !safe_cache_path(path) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe cache path",
        ));
    }
    otohane_persistence::durable_mkdirs(parent, 0o700)?;
    if !safe_cache_path(parent) {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "unsafe cache directory",
        ));
    }
    otohane_foundation::platform::private_mode(parent, 0o700)?;
    match publish() {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        result => return result,
    }
    if read()? {
        return Ok(());
    }
    let lock_path = parent.join(format!(
        ".{}.lock",
        path.file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("entry")
    ));
    let lock = otohane_persistence::exclusive_lock(lock_path, true)?;
    if !lock.acquired {
        return Ok(());
    }
    if read()? {
        return Ok(());
    }
    match otohane_persistence::replace_file(path, parent, write).map_err(io::Error::from) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => match publish() {
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && read()? => Ok(()),
            result => result,
        },
        result => result,
    }
}

fn append_envelope_header(out: &mut Vec<u8>, key: &EnvelopeKey, count: u64) {
    out.extend_from_slice(ENVELOPE_MAGIC);
    out.extend_from_slice(&ENVELOPE_SCHEMA.to_le_bytes());
    out.extend_from_slice(&envelope_key_digest(key));
    out.extend_from_slice(key.source_sha256.as_bytes());
    out.extend_from_slice(key.method_sha256.as_bytes());
    out.push(match key.audio_role {
        EnvelopeRole::Edit => 1,
    });
    out.extend_from_slice(&key.sample_rate.to_le_bytes());
    out.extend_from_slice(&key.channels.to_le_bytes());
    out.extend_from_slice(&key.frames.to_le_bytes());
    out.extend_from_slice(&key.window_frames.to_le_bytes());
    out.extend_from_slice(&count.to_le_bytes());
}

fn serialize_envelope(levels: &EnvelopeLevels) -> Vec<u8> {
    let key = levels.key();
    let count = levels.windows().len() as u64;
    let capacity = ENVELOPE_FIXED
        + levels
            .windows()
            .len()
            .checked_mul(ENVELOPE_WINDOW_BYTES)
            .expect("validated envelope size")
        + 32;
    let mut out = Vec::with_capacity(capacity);
    append_envelope_header(&mut out, key, count);
    for window in levels.windows() {
        for value in [
            window.mean_square[0],
            window.mean_square[1],
            window.rms[0],
            window.rms[1],
        ] {
            out.extend_from_slice(&value.to_bits().to_le_bytes());
        }
    }
    let checksum: [u8; 32] = Sha256::digest(&out).into();
    out.extend_from_slice(&checksum);
    out
}

fn parse_envelope(bytes: &[u8], key: &EnvelopeKey) -> Result<EnvelopeLevels, ()> {
    if envelope_size(key) != Some(bytes.len()) || !bytes.starts_with(ENVELOPE_MAGIC) {
        return Err(());
    }
    let checksum_at = bytes.len() - 32;
    let actual: [u8; 32] = Sha256::digest(&bytes[..checksum_at]).into();
    if actual != <[u8; 32]>::try_from(&bytes[checksum_at..]).map_err(|_| ())? {
        return Err(());
    }
    let count = key.window_count().ok_or(())?;
    let mut header = Vec::with_capacity(ENVELOPE_FIXED);
    append_envelope_header(&mut header, key, count);
    if !bytes.starts_with(&header) || count > MAX_ENVELOPE_WINDOWS {
        return Err(());
    }
    let payload_len = usize::try_from(count)
        .map_err(|_| ())?
        .checked_mul(ENVELOPE_WINDOW_BYTES)
        .ok_or(())?;
    if checksum_at != ENVELOPE_FIXED + payload_len {
        return Err(());
    }
    let mut windows = Vec::new();
    windows.try_reserve_exact(count as usize).map_err(|_| ())?;
    for data in bytes[ENVELOPE_FIXED..checksum_at]
        .as_chunks::<ENVELOPE_WINDOW_BYTES>()
        .0
    {
        let ([mean_left, mean_right, rms_left, rms_right], []) = data.as_chunks::<8>() else {
            return Err(());
        };
        windows.push(WindowLevels {
            mean_square: [*mean_left, *mean_right].map(f64::from_le_bytes),
            rms: [*rms_left, *rms_right].map(f64::from_le_bytes),
        });
    }
    let levels = EnvelopeLevels::from_parts(*key, windows);
    if !levels.validate() {
        return Err(());
    }
    Ok(levels)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SyncObservationStats {
    pub measurements: u64,
    pub cache_hits: u64,
    pub cache_misses: u64,
}

pub fn sync_stats() -> SyncObservationStats {
    SyncObservationStats {
        measurements: SYNC_MEASUREMENTS.load(Ordering::Relaxed),
        cache_hits: SYNC_HITS.load(Ordering::Relaxed),
        cache_misses: SYNC_MISSES.load(Ordering::Relaxed),
    }
}

pub fn reset_sync_stats() {
    SYNC_MEASUREMENTS.store(0, Ordering::Relaxed);
    SYNC_HITS.store(0, Ordering::Relaxed);
    SYNC_MISSES.store(0, Ordering::Relaxed);
}

pub(crate) fn record_sync_measurement() {
    SYNC_MEASUREMENTS.fetch_add(1, Ordering::Relaxed);
}

pub(crate) fn record_sync_miss() {
    SYNC_MISSES.fetch_add(1, Ordering::Relaxed);
}
