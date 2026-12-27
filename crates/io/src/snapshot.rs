use crate::invalid;
use crate::observation_cache::{sync_method_identity, ObservationCache, SyncCacheKey};
use crate::{
    audio::{AudioInfo, AudioReader, StableSource, VerifiedFileStamp},
    filesystem::resolve_input,
};
use otohane_dsp::synchronization::{
    self, StoredSyncReport, SyncProfile, SyncReadError, SyncReport, SyncStatus,
};
use otohane_plan::{
    bundle::{ChannelBundle, Channels, LagWindow, MediaAsset, MediaId, SynchronizedProcessed},
    decisions::{BindingInput, SourceBinding},
    interval::SourceRange,
    snapshot::{
        AudioIdentity, AudioRole, ContentHash, InputSnapshot, InputSnapshotInput, VersionedContent,
    },
    time::{Clock, SampleRate, Source},
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
};

#[derive(Debug, Clone)]
pub struct AudioInput {
    pub id: String,
    pub path: PathBuf,
}
#[derive(Debug, Clone)]
pub struct ProcessedInput {
    pub audio: AudioInput,
    pub sync_profile: SyncProfile,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileInput {
    pub id: String,
    pub version: String,
    pub hash: ContentHash,
}

impl ProfileInput {
    pub fn from_work(work: &crate::work::Work) -> io::Result<Self> {
        Ok(Self {
            id: "default".into(),
            version: otohane_foundation::config::WORK_SCHEMA_VERSION.into(),
            hash: ContentHash::parse_hex(&work.stage_hashes.analysis).map_err(invalid)?,
        })
    }
}
#[derive(Debug, Clone)]
pub struct SnapshotInput {
    pub work_id: String,
    pub track_id: String,
    pub clock_id: u64,
    pub edit: AudioInput,
    pub delivery: Option<AudioInput>,
    pub processed: Option<ProcessedInput>,
    pub marker: Option<AudioInput>,
    pub config: PathBuf,
    pub script: PathBuf,
    pub profile: ProfileInput,
    pub se_labels: Option<PathBuf>,
    pub se_assets: Vec<AudioInput>,
    pub se_asset_categories: BTreeMap<String, String>,
    pub se_catalog: Option<PathBuf>,
}
static PREPARATION_HASH_CALLS: AtomicU64 = AtomicU64::new(0);
static PREPARATION_HASH_BYTES: AtomicU64 = AtomicU64::new(0);
static PREPARATION_DECODE_FRAMES: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PreparationIoStats {
    pub hash_calls: u64,
    pub hash_bytes: u64,
    pub decoded_frames: u64,
}

pub fn preparation_io_stats() -> PreparationIoStats {
    PreparationIoStats {
        hash_calls: PREPARATION_HASH_CALLS.load(Ordering::Relaxed),
        hash_bytes: PREPARATION_HASH_BYTES.load(Ordering::Relaxed),
        decoded_frames: PREPARATION_DECODE_FRAMES.load(Ordering::Relaxed),
    }
}

pub fn reset_preparation_io_stats() {
    PREPARATION_HASH_CALLS.store(0, Ordering::Relaxed);
    PREPARATION_HASH_BYTES.store(0, Ordering::Relaxed);
    PREPARATION_DECODE_FRAMES.store(0, Ordering::Relaxed);
}

pub(crate) fn hash_file(file: &mut File) -> io::Result<ContentHash> {
    hash_file_inner(file, false)
}

fn hash_preparation_file(file: &mut File) -> io::Result<ContentHash> {
    hash_file_inner(file, true)
}

fn hash_file_inner(file: &mut File, preparation: bool) -> io::Result<ContentHash> {
    file.seek(SeekFrom::Start(0))?;
    if preparation {
        PREPARATION_HASH_CALLS.fetch_add(1, Ordering::Relaxed);
    }
    let mut hash = Sha256::new();
    let mut buffer = [0u8; 65536];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        if preparation {
            PREPARATION_HASH_BYTES.fetch_add(n as u64, Ordering::Relaxed);
        }
        hash.update(&buffer[..n]);
    }
    Ok(ContentHash::from(<[u8; 32]>::from(hash.finalize())))
}
pub fn hash_path(path: &std::path::Path) -> io::Result<ContentHash> {
    let mut source = StableSource::open(path)?;
    let hash = hash_file(source.file())?;
    source.verify()?;
    Ok(hash)
}
type HashedAudio = (MediaAsset, ContentHash);

pub trait VerifiedSources {
    fn verify(&self, path: &Path, expected: ContentHash) -> io::Result<()>;
}

impl VerifiedSources for VerifiedAudioRegistry {
    fn verify(&self, path: &Path, expected: ContentHash) -> io::Result<()> {
        VerifiedAudioRegistry::verify(self, path, expected).map(|_| ())
    }
}

#[derive(Debug, Clone)]
pub struct VerifiedAudioFile {
    pub info: AudioInfo,
    pub sha256: ContentHash,
    pub stamp: VerifiedFileStamp,
}

#[derive(Debug, Clone)]
struct AudioProof {
    file: VerifiedAudioFile,
    validated_pcm: bool,
}

#[derive(Debug, Default)]
struct AudioPath {
    proof: Mutex<Option<AudioProof>>,
    preparation: Arc<Mutex<()>>,
}

#[derive(Debug, Default)]
pub struct VerifiedAudioRegistry {
    paths: Mutex<BTreeMap<PathBuf, Arc<AudioPath>>>,
}

impl VerifiedAudioRegistry {
    fn path_state(&self, path: &Path) -> Arc<AudioPath> {
        self.paths
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(path.to_path_buf())
            .or_default()
            .clone()
    }

    fn check_proof(entry: &mut Option<AudioProof>) -> io::Result<Option<AudioProof>> {
        if let Some(proof) = entry {
            if let Err(error) = proof.file.stamp.verify_current() {
                *entry = None;
                return Err(invalid(format!("verified audio changed: {error}")));
            }
        }
        Ok(entry.clone())
    }

    fn proof(&self, path: &Path) -> io::Result<Option<AudioProof>> {
        let state = self.path_state(&resolve_input(path)?);
        let mut entry = state.proof.lock().unwrap_or_else(|e| e.into_inner());
        Self::check_proof(&mut entry)
    }

    pub fn get(&self, path: &Path) -> io::Result<Option<VerifiedAudioFile>> {
        Ok(self.proof(path)?.map(|entry| entry.file))
    }

    pub(crate) fn preparation_lock(&self, path: &Path) -> Arc<Mutex<()>> {
        let path = resolve_input(path).unwrap_or_else(|_| path.to_path_buf());
        self.path_state(&path).preparation.clone()
    }

    pub fn verify(&self, path: &Path, expected: ContentHash) -> io::Result<VerifiedAudioFile> {
        let path = resolve_input(path)?;
        let state = self.path_state(&path);
        let mut entry = state.proof.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(proof) = Self::check_proof(&mut entry)? {
            if proof.file.sha256 != expected {
                return Err(invalid("audio differs from the recorded SHA-256"));
            }
            return Ok(proof.file);
        }
        let mut source = StableSource::open(&path)?;
        let sha256 = hash_file(source.file())?;
        if sha256 != expected {
            return Err(invalid("audio differs from the recorded SHA-256"));
        }
        let info = AudioReader::open_file(source.file().try_clone()?)?.info();
        let file = VerifiedAudioFile {
            info,
            sha256,
            stamp: source.stamp()?,
        };
        *entry = Some(AudioProof {
            file: file.clone(),
            validated_pcm: false,
        });
        Ok(file)
    }

    pub(crate) fn register_known(
        &self,
        info: AudioInfo,
        sha256: ContentHash,
        stamp: &VerifiedFileStamp,
    ) -> io::Result<()> {
        let state = self.path_state(stamp.path());
        let mut entry = state.proof.lock().unwrap_or_else(|e| e.into_inner());
        stamp.verify_current()?;
        *entry = Some(AudioProof {
            file: VerifiedAudioFile {
                info,
                sha256,
                stamp: stamp.clone(),
            },
            validated_pcm: true,
        });
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum PcmValidation {
    Proven,
    ExactPcm24,
    Decode,
}

struct OpenedAudio {
    source: StableSource,
    reader: AudioReader,
    hash: ContentHash,
    media: MediaAsset,
    validation: PcmValidation,
}

impl OpenedAudio {
    fn open(input: &AudioInput, proof: Option<AudioProof>) -> io::Result<Self> {
        const SF_FORMAT_SUBMASK: i32 = 0xffff;
        const SF_FORMAT_PCM_24: i32 = 0x0003;

        let mut source = StableSource::open(&input.path)?;
        let layout = crate::riff::probe_layout(source.file())?;
        source.file().seek(SeekFrom::Start(0))?;
        let reader = AudioReader::open_file(source.file().try_clone()?)?;
        let info = reader.info();
        let verified = proof.as_ref().map(|entry| &entry.file);
        if let Some(entry) = verified {
            if !entry.stamp.matches_file(source.file())?
                || (
                    entry.info.sample_rate,
                    entry.info.channels,
                    entry.info.frames,
                ) != (info.sample_rate, info.channels, info.frames)
            {
                return Err(invalid("verified audio changed before preparation"));
            }
        }
        let pcm24_fast_path = layout.encoding == crate::riff::WaveEncoding::Pcm24
            && info.format & SF_FORMAT_SUBMASK == SF_FORMAT_PCM_24
            && (layout.sample_rate, layout.channels, layout.frames)
                == (info.sample_rate, info.channels, info.frames)
            && info
                .frames
                .checked_mul(u64::from(info.channels))
                .and_then(|samples| samples.checked_mul(3))
                == Some(layout.data_bytes)
            && layout.data_offset < source.byte_len();
        let channels = match info.channels {
            1 => Channels::Mono,
            2 => Channels::Stereo,
            _ => return Err(invalid("audio must be mono or stereo")),
        };
        let media = MediaAsset::new(
            MediaId::new(&input.id).map_err(invalid)?,
            SampleRate::new(info.sample_rate).map_err(invalid)?,
            i64::try_from(info.frames).map_err(invalid)?,
            channels,
        )
        .map_err(invalid)?;
        let hash = if let Some(entry) = verified {
            entry.sha256
        } else {
            source.file().seek(SeekFrom::Start(0))?;
            let hash = hash_preparation_file(source.file())?;
            source.verify()?;
            hash
        };
        Ok(Self {
            source,
            reader,
            hash,
            media,
            validation: if proof.is_some_and(|entry| entry.validated_pcm) {
                PcmValidation::Proven
            } else if pcm24_fast_path {
                PcmValidation::ExactPcm24
            } else {
                PcmValidation::Decode
            },
        })
    }

    fn finish(mut self, registry: &VerifiedAudioRegistry) -> io::Result<HashedAudio> {
        if matches!(self.validation, PcmValidation::Decode) {
            self.reader.seek_frame(0)?;
            let mut samples = vec![0.0; 4096 * self.reader.info().channels as usize];
            while {
                let frames = self.reader.read_frames(&mut samples)?;
                PREPARATION_DECODE_FRAMES.fetch_add(frames as u64, Ordering::Relaxed);
                frames != 0
            } {}
        }
        let info = self.reader.info();
        drop(self.reader);
        self.source.verify()?;
        if matches!(self.validation, PcmValidation::Decode)
            && self.hash != hash_preparation_file(self.source.file())?
        {
            return Err(invalid("audio changed during read"));
        }
        registry.register_known(info, self.hash, &self.source.stamp()?)?;
        Ok((self.media, self.hash))
    }
}

fn read_audio(input: &AudioInput, registry: &VerifiedAudioRegistry) -> io::Result<HashedAudio> {
    let preparation_lock = registry.preparation_lock(&input.path);
    let _preparation = preparation_lock.lock().unwrap_or_else(|e| e.into_inner());
    let proof = registry.proof(&input.path)?;
    if let Some(AudioProof {
        file: entry,
        validated_pcm: true,
    }) = &proof
    {
        let media = MediaAsset::new(
            MediaId::new(&input.id).map_err(invalid)?,
            SampleRate::new(entry.info.sample_rate).map_err(invalid)?,
            i64::try_from(entry.info.frames).map_err(invalid)?,
            match entry.info.channels {
                1 => Channels::Mono,
                2 => Channels::Stereo,
                _ => return Err(invalid("audio must be mono or stereo")),
            },
        )
        .map_err(invalid)?;
        return Ok((media, entry.sha256));
    }
    OpenedAudio::open(input, proof)?.finish(registry)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProcessedSyncEvidence {
    pub edit_sha256: ContentHash,
    pub processed_sha256: ContentHash,
    pub sample_rate: u32,
    pub channels: u32,
    pub report: SyncReport,
}

#[derive(Debug)]
pub struct ProcessedSyncFailure(pub Box<ProcessedSyncEvidence>);
impl fmt::Display for ProcessedSyncFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "processed synchronization is {:?}", self.0.report.status)
    }
}
impl std::error::Error for ProcessedSyncFailure {}

pub struct LoadedSnapshot {
    pub snapshot: InputSnapshot,
    pub processed_sync: Option<ProcessedSyncEvidence>,
    pub(crate) se_asset_hashes: BTreeMap<String, ContentHash>,
}

fn read_processed_pair(
    edit_input: &AudioInput,
    processed_input: &ProcessedInput,
    registry: &VerifiedAudioRegistry,
    cache: &ObservationCache,
) -> io::Result<(HashedAudio, HashedAudio, ProcessedSyncEvidence)> {
    let edit_path = resolve_input(&edit_input.path)?;
    let processed_path = resolve_input(&processed_input.audio.path)?;
    if edit_path == processed_path {
        return Err(invalid(
            "processed and original audio refer to the same file",
        ));
    }
    let edit_preparation = registry.preparation_lock(&edit_path);
    let processed_preparation = registry.preparation_lock(&processed_path);
    let (first, second) = if edit_path <= processed_path {
        (&edit_preparation, &processed_preparation)
    } else {
        (&processed_preparation, &edit_preparation)
    };
    let _first = first.lock().unwrap_or_else(|e| e.into_inner());
    let _second = second.lock().unwrap_or_else(|e| e.into_inner());
    let edit_verified = registry.proof(&edit_input.path)?;
    let processed_verified = registry.proof(&processed_input.audio.path)?;
    let mut edit = OpenedAudio::open(edit_input, edit_verified)?;
    let mut processed = OpenedAudio::open(&processed_input.audio, processed_verified)?;
    let edit_file = otohane_foundation::platform::file_id(edit.source.file())?;
    let processed_file = otohane_foundation::platform::file_id(processed.source.file())?;
    if edit_file.1 != 0 && edit_file == processed_file {
        return Err(invalid(
            "processed and original audio refer to the same file",
        ));
    }
    let info = edit.reader.info();
    let other = processed.reader.info();
    if info.frames != other.frames
        || info.sample_rate != other.sample_rate
        || info.channels != other.channels
    {
        return Err(invalid("processed audio shape differs from original"));
    }
    let channels = info.channels as usize;
    let frames = usize::try_from(info.frames).map_err(invalid)?;
    let method = sync_method_identity(processed_input.sync_profile);
    let (stored, source) = cache.load_or_measure_sync(
        SyncCacheKey {
            edit_sha256: edit.hash,
            processed_sha256: processed.hash,
            sample_rate: info.sample_rate,
            method_sha256: method,
            frames,
            channels,
        },
        processed_input.sync_profile,
        || {
            let report = synchronization::measure_windows(
                frames,
                channels,
                processed_input.sync_profile,
                |start, a, b| {
                    edit.reader.seek_frame(start as u64)?;
                    processed.reader.seek_frame(start as u64)?;
                    if edit.reader.read_frames(a)? != a.len() / channels
                        || processed.reader.read_frames(b)? != b.len() / channels
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::UnexpectedEof,
                            "incomplete synchronization window",
                        ));
                    }
                    Ok(())
                },
            )
            .map_err(|error| match error {
                SyncReadError::Invalid(message) => invalid(message),
                SyncReadError::Read(error) => error,
            })?;
            edit.source.verify()?;
            processed.source.verify()?;
            crate::observation_cache::record_sync_measurement();
            Ok::<_, io::Error>(StoredSyncReport::from_report(&report))
        },
    )?;
    let report = stored.into_report().map_err(invalid)?;
    let edit = edit.finish(registry)?;
    let processed = processed.finish(registry)?;
    let evidence = ProcessedSyncEvidence {
        edit_sha256: edit.1,
        processed_sha256: processed.1,
        sample_rate: info.sample_rate,
        channels: info.channels,
        report,
    };
    if evidence.report.status != SyncStatus::Synchronized {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            ProcessedSyncFailure(Box::new(evidence)),
        ));
    }
    if source == crate::observation_cache::CacheSource::Measured {
        cache.store_sync_for_audio_nonfatal(
            evidence.edit_sha256,
            evidence.processed_sha256,
            info.sample_rate,
            method,
            channels,
            &StoredSyncReport::from_report(&evidence.report),
        );
    }
    Ok((edit, processed, evidence))
}

fn plan_lags(clock: Clock<Source>, evidence: &ProcessedSyncEvidence) -> io::Result<Vec<LagWindow>> {
    evidence
        .report
        .proof_windows()
        .map(|window| {
            let range = SourceRange::from_values(
                clock,
                i64::try_from(window.start_frame).map_err(invalid)?,
                i64::try_from(window.end_frame).map_err(invalid)?,
            )
            .map_err(invalid)?;
            let (left, right) = window.zero_lags().ok_or_else(|| {
                invalid("uncertain channel cannot become a synchronization proof")
            })?;
            Ok(LagWindow::new(range, Some(left), right))
        })
        .collect()
}
fn add_audio(
    role: AudioRole,
    media: &MediaAsset,
    hash: ContentHash,
    clock: Clock<Source>,
    audio: &mut Vec<AudioIdentity>,
) -> io::Result<()> {
    audio.push(AudioIdentity::new(role, media.clone(), hash, clock).map_err(invalid)?);
    Ok(())
}
fn field(hash: &mut Sha256, value: impl AsRef<[u8]>) {
    let bytes = value.as_ref();
    hash.update((bytes.len() as u64).to_be_bytes());
    hash.update(bytes);
}
fn media_fields(fields: &mut Sha256, role: &str, value: Option<&(MediaAsset, ContentHash)>) {
    field(fields, role);
    match value {
        None => field(fields, "absent"),
        Some((m, h)) => {
            field(fields, "present");
            field(fields, m.id().as_str());
            field(fields, m.rate().hz().to_be_bytes());
            field(fields, m.frames().to_be_bytes());
            field(
                fields,
                match m.channels() {
                    Channels::Mono => "mono",
                    Channels::Stereo => "stereo",
                },
            );
            field(fields, h.as_bytes());
        }
    }
}

pub fn load_with_observation_cache(
    input: &SnapshotInput,
    registry: &VerifiedAudioRegistry,
    cache: &ObservationCache,
) -> io::Result<LoadedSnapshot> {
    load_snapshot(input, registry, cache, None, None)
}

pub(crate) fn load_snapshot(
    input: &SnapshotInput,
    registry: &VerifiedAudioRegistry,
    cache: &ObservationCache,
    labels_hash: Option<ContentHash>,
    catalog_hash: Option<ContentHash>,
) -> io::Result<LoadedSnapshot> {
    let (edit, processed, processed_sync) = if let Some(spec) = &input.processed {
        let (edit, processed, evidence) = read_processed_pair(&input.edit, spec, registry, cache)?;
        (edit, Some(processed), Some(evidence))
    } else {
        (read_audio(&input.edit, registry)?, None, None)
    };
    let delivery = input
        .delivery
        .as_ref()
        .map(|audio| read_audio(audio, registry))
        .transpose()?;
    let marker = input
        .marker
        .as_ref()
        .map(|audio| read_audio(audio, registry))
        .transpose()?;
    let clock = Clock::<Source>::new(input.clock_id, edit.0.rate()).map_err(invalid)?;
    let synchronized = match (&processed, &processed_sync) {
        (Some((media, _)), Some(evidence)) => Some(
            SynchronizedProcessed::new(
                clock,
                edit.0.clone(),
                media.clone(),
                plan_lags(clock, evidence)?,
            )
            .map_err(invalid)?,
        ),
        _ => None,
    };
    let bundle = ChannelBundle::new(
        clock,
        edit.0.clone(),
        delivery.as_ref().map(|x| x.0.clone()),
        synchronized,
    )
    .map_err(invalid)?;
    let source = SourceBinding::parse(BindingInput {
        work_id: input.work_id.clone(),
        track_id: input.track_id.clone(),
        source_id: edit.0.id().as_str().into(),
        sha256: edit.1.to_hex(),
        clock,
        frame_count: edit.0.frames(),
    })
    .map_err(|e| invalid(format!("{e:?}")))?;
    let config = crate::work::hash_analysis_config_for_track(&input.config, &input.track_id)?;
    let script = hash_path(&input.script)?;
    let profile_hash = input.profile.hash;
    let profile = VersionedContent::new(
        input.profile.id.clone(),
        input.profile.version.clone(),
        profile_hash,
    )
    .map_err(invalid)?;
    let se_labels = match labels_hash {
        Some(hash) => Some(hash),
        None => input
            .se_labels
            .as_deref()
            .map(crate::se::hash_analysis_labels)
            .transpose()?,
    };
    let mut se_assets = std::collections::BTreeMap::new();
    for asset in &input.se_assets {
        if asset.id.trim().is_empty() {
            return Err(invalid("empty SE asset id"));
        }
        let hash = if let Some(entry) = registry.get(&asset.path)? {
            entry.sha256
        } else {
            hash_path(&asset.path)?
        };
        if se_assets.insert(asset.id.clone(), hash).is_some() {
            return Err(invalid("duplicate SE asset id"));
        }
    }
    if input.se_asset_categories.iter().any(|(id, category)| {
        !se_assets.contains_key(id)
            || category.is_empty()
            || category
                .chars()
                .any(|ch| !(ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-')))
    }) {
        return Err(invalid("invalid SE catalog category binding"));
    }
    let se_catalog = match catalog_hash {
        Some(hash) => Some(hash),
        None => input.se_catalog.as_deref().map(hash_path).transpose()?,
    };
    let mut audio = Vec::new();
    for (role, value) in [
        (AudioRole::Edit, Some(&edit)),
        (AudioRole::Delivery, delivery.as_ref()),
        (AudioRole::Processed, processed.as_ref()),
        (AudioRole::Marker, marker.as_ref()),
    ] {
        if let Some((media, hash)) = value {
            add_audio(role, media, *hash, clock, &mut audio)?;
        }
    }
    let mut fields = Sha256::new();
    fields.update(b"otohane-input-snapshot-v1\0");
    field(&mut fields, &input.work_id);
    field(&mut fields, &input.track_id);
    field(&mut fields, input.clock_id.to_be_bytes());
    for (role, value) in [
        ("edit", Some(&edit)),
        ("delivery", delivery.as_ref()),
        ("processed", processed.as_ref()),
        ("marker", marker.as_ref()),
    ] {
        media_fields(&mut fields, role, value);
    }
    field(
        &mut fields,
        bundle
            .processed()
            .map_or(0, |processed| processed.windows().len())
            .to_be_bytes(),
    );
    if let (Some(evidence), Some(processed)) = (&processed_sync, bundle.processed()) {
        field(&mut fields, evidence.report.detector_version);
        let profile = evidence.report.profile;
        field(&mut fields, (profile.window_frames as u64).to_be_bytes());
        field(
            &mut fields,
            (profile.search_lag_frames as u64).to_be_bytes(),
        );
        for value in [
            profile.min_ac_rms,
            profile.min_correlation,
            profile.min_phat_peak_margin,
            profile.min_correlation_margin,
        ] {
            field(&mut fields, value.to_bits().to_be_bytes());
        }
        for lag in processed.windows() {
            field(&mut fields, lag.range().start().value().to_be_bytes());
            field(&mut fields, lag.range().end().value().to_be_bytes());
            let (l, r) = lag.lags();
            field(&mut fields, format!("{l:?}/{r:?}"));
        }
    }
    field(&mut fields, config.as_bytes());
    field(&mut fields, script.as_bytes());
    field(&mut fields, &input.profile.id);
    field(&mut fields, &input.profile.version);
    field(&mut fields, profile_hash.as_bytes());
    field(&mut fields, (se_assets.len() as u64).to_be_bytes());
    for (id, hash) in &se_assets {
        field(&mut fields, id);
        field(&mut fields, hash.as_bytes());
    }
    if !input.se_asset_categories.is_empty() {
        field(&mut fields, "se-asset-categories");
        field(
            &mut fields,
            (input.se_asset_categories.len() as u64).to_be_bytes(),
        );
        for (id, category) in &input.se_asset_categories {
            field(&mut fields, id);
            field(&mut fields, category);
        }
    }
    for value in [se_labels, se_catalog, None] {
        match value {
            Some(h) => {
                field(&mut fields, "present");
                field(&mut fields, h.as_bytes());
            }
            None => field(&mut fields, "absent"),
        }
    }
    let snapshot = InputSnapshot::new(InputSnapshotInput {
        identity: ContentHash::from(<[u8; 32]>::from(fields.finalize())),
        source,
        bundle,
        audio,
        config,
        script,
        profile,
        se_labels,
        se_catalog,
    })
    .map_err(invalid)?;
    Ok(LoadedSnapshot {
        snapshot,
        processed_sync,
        se_asset_hashes: se_assets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn registered_audio_rechecks_sha_and_recovers_from_stale_stamp() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("source.wav");
        otohane_audio::media::wave::write_pcm24(&path, &[0; 32], 48_000, 1).unwrap();
        let original = fs::read(&path).unwrap();
        let expected = hash_path(&path).unwrap();
        let registry = VerifiedAudioRegistry::default();
        registry.verify(&path, expected).unwrap();
        let wrong = ContentHash::from([0; 32]);
        assert_eq!(
            registry.verify(&path, wrong).unwrap_err().to_string(),
            "audio differs from the recorded SHA-256"
        );

        fs::write(&path, b"changed").unwrap();
        assert!(registry.verify(&path, expected).is_err());
        fs::write(&path, original).unwrap();
        assert_eq!(registry.verify(&path, expected).unwrap().sha256, expected);
    }
}
