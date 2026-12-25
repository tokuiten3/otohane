use crate::{
    filesystem::{open_source, resolve_input},
    snapshot::hash_file,
};
pub use otohane_audio::media::wave::AudioInfo;
use otohane_plan::snapshot::ContentHash;
use std::{
    fs::File,
    io,
    path::{Path, PathBuf},
};

#[derive(Debug)]
pub struct VerifiedPcm24 {
    pub info: AudioInfo,
    pub samples: Vec<f64>,
}

#[derive(Debug, Clone)]
pub struct VerifiedFileStamp {
    path: PathBuf,
    baseline: otohane_persistence::Metadata,
}

/// An opened source whose identity was recorded before any byte was read.
/// `stamp` is the only way to make a `VerifiedFileStamp`: it hands out that
/// recorded identity once it still holds, so a stamp can only identify the
/// bytes that were read through `file` in between.
pub(crate) struct StableSource {
    path: PathBuf,
    file: File,
    baseline: otohane_persistence::Metadata,
}

impl StableSource {
    pub(crate) fn open(path: &Path) -> io::Result<Self> {
        let path = resolve_input(path)?;
        let file = open_source(&path)?;
        let baseline = otohane_persistence::snapshot(&file)?;
        otohane_persistence::verify_stable_file(&path, &file, &baseline)?;
        Ok(Self {
            path,
            file,
            baseline,
        })
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn file(&mut self) -> &mut File {
        &mut self.file
    }

    pub(crate) fn byte_len(&self) -> u64 {
        self.baseline.len()
    }

    pub(crate) fn verify(&self) -> io::Result<()> {
        otohane_persistence::verify_stable_file(&self.path, &self.file, &self.baseline)
            .map_err(Into::into)
    }

    pub(crate) fn verify_sha256(&mut self, expected: ContentHash) -> io::Result<()> {
        if hash_file(self.file())? != expected {
            return Err(crate::invalid(format!(
                "audio differs from the recorded SHA-256: {}",
                self.path().display()
            )));
        }
        self.verify()
    }

    pub(crate) fn stamp(&self) -> io::Result<VerifiedFileStamp> {
        self.verify()?;
        Ok(VerifiedFileStamp {
            path: self.path.clone(),
            baseline: self.baseline.clone(),
        })
    }
}

impl VerifiedFileStamp {
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn identity(&self) -> (u64, u64, u64, i128, i128) {
        let value = otohane_persistence::file_identity(&self.baseline);
        (
            value.device,
            value.inode,
            value.size_bytes,
            value.mtime_ns,
            value.ctime_ns,
        )
    }

    pub(crate) fn matches_file(&self, file: &File) -> io::Result<bool> {
        let current = otohane_persistence::snapshot(file)?;
        Ok(otohane_persistence::file_identity(&current)
            == otohane_persistence::file_identity(&self.baseline))
    }

    pub fn verify_current(&self) -> io::Result<()> {
        let path = crate::filesystem::resolve_input(&self.path)?;
        let file = crate::filesystem::open_source(&path)?;
        otohane_persistence::verify_stable_file(&path, &file, &self.baseline).map_err(Into::into)
    }
}

pub struct Pcm24File {
    pub info: AudioInfo,
    source: std::sync::Mutex<StableSource>,
    offset: u64,
}

impl Pcm24File {
    pub fn open(path: &Path, expected: ContentHash) -> io::Result<Self> {
        let mut source = StableSource::open(path)?;
        let wave = Self::probe(&mut source)?;
        source.verify_sha256(expected)?;
        Ok(Self {
            info: wave.0,
            offset: wave.1,
            source: std::sync::Mutex::new(source),
        })
    }

    fn probe(source: &mut StableSource) -> io::Result<(AudioInfo, u64)> {
        let layout = crate::riff::probe_layout(source.file())?;
        let info = AudioReader::open_file(source.file().try_clone()?)?.info();
        if info.format & 0xffff != 3
            || layout.data_bytes != info.frames * u64::from(info.channels) * 3
        {
            return Err(crate::invalid("expected a PCM24 WAV"));
        }
        Ok((info, layout.data_offset))
    }

    pub fn scan(
        path: &Path,
        expected: ContentHash,
        mut consume: impl FnMut(AudioInfo, usize, &[f64]) -> io::Result<()>,
    ) -> io::Result<Self> {
        use sha2::{Digest, Sha256};
        use std::io::{Read, Seek};
        let mut source = StableSource::open(path)?;
        let (info, offset) = Self::probe(&mut source)?;
        let file = source.file();
        file.rewind()?;
        let mut hash = Sha256::new();
        if io::copy(&mut file.take(offset), &mut hash)? != offset {
            return Err(crate::invalid("truncated WAV header"));
        }
        let channels = info.channels as usize;
        let frames = usize::try_from(info.frames).map_err(io::Error::other)?;
        let block = (262144 / channels).max(1);
        let mut bytes = vec![0; block * channels * 3];
        let mut samples = vec![0.; block * channels];
        for start in (0..frames).step_by(block) {
            let n = (frames - start).min(block) * channels;
            let raw = &mut bytes[..n * 3];
            file.read_exact(raw)?;
            hash.update(&*raw);
            decode(raw, &mut samples[..n]);
            consume(info, start, &samples[..n])?;
        }
        io::copy(file, &mut hash)?;
        if ContentHash::from(<[u8; 32]>::from(hash.finalize())) != expected {
            return Err(crate::invalid("audio differs from the recorded SHA-256"));
        }
        source.verify()?;
        Ok(Self {
            info,
            offset,
            source: std::sync::Mutex::new(source),
        })
    }

    pub fn read(&self, range: std::ops::Range<usize>) -> io::Result<Vec<f64>> {
        use std::io::{Read, Seek, SeekFrom};
        if range.start > range.end || range.end as u64 > self.info.frames {
            return Err(crate::invalid("PCM range out of bounds"));
        }
        let channels = self.info.channels as usize;
        let mut samples = Vec::new();
        let n = range
            .len()
            .checked_mul(channels)
            .ok_or_else(|| crate::invalid("PCM size overflow"))?;
        samples.try_reserve_exact(n).map_err(io::Error::other)?;
        samples.resize(n, 0.);
        let mut source = self
            .source
            .lock()
            .map_err(|_| io::Error::other("PCM lock poisoned"))?;
        source.verify()?;
        let file = source.file();
        file.seek(SeekFrom::Start(
            self.offset + range.start as u64 * channels as u64 * 3,
        ))?;
        let mut bytes = vec![0; n.min(65536) * 3];
        for chunk in samples.chunks_mut(65536) {
            let raw = &mut bytes[..chunk.len() * 3];
            file.read_exact(raw)?;
            decode(raw, chunk);
        }
        source.verify()?;
        Ok(samples)
    }

    pub fn silent(&self, range: std::ops::Range<usize>) -> io::Result<bool> {
        if range.start > range.end || range.end as u64 > self.info.frames {
            return Err(crate::invalid("PCM range out of bounds"));
        }
        for start in range.clone().step_by(65536) {
            if self
                .read(start..range.end.min(start.saturating_add(65536)))?
                .iter()
                .any(|&x| x != 0.)
            {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

fn decode(bytes: &[u8], samples: &mut [f64]) {
    for (&[a, b, c], sample) in bytes.as_chunks::<3>().0.iter().zip(samples) {
        *sample = f64::from(i32::from_le_bytes([0, a, b, c])) / 2147483648.;
    }
}

pub fn read_verified_pcm24(path: &Path, expected_wav: ContentHash) -> io::Result<VerifiedPcm24> {
    const SF_FORMAT_SUBMASK: i32 = 0xffff;
    const SF_FORMAT_PCM_24: i32 = 0x0003;
    with_verified_audio(path, expected_wav, |reader| {
        let info = reader.info();
        if info.format & SF_FORMAT_SUBMASK != SF_FORMAT_PCM_24 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "expected a PCM24 WAV",
            ));
        }
        let channels = info.channels as usize;
        let count = usize::try_from(info.frames)
            .ok()
            .and_then(|frames| frames.checked_mul(channels))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "PCM size overflow"))?;
        let mut samples = Vec::new();
        samples.try_reserve_exact(count).map_err(io::Error::other)?;
        samples.resize(count, 0.0);
        for block in samples.chunks_mut(channels * 4096) {
            if reader.read_frames(block)? != block.len() / channels {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "rendered WAV is truncated",
                ));
            }
        }
        Ok(VerifiedPcm24 { info, samples })
    })
}

pub fn with_verified_audio<T>(
    path: &Path,
    expected: ContentHash,
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    let mut source = StableSource::open(path)?;
    let mut reader = AudioReader::open_file(source.file().try_clone()?)?;
    let value = read(&mut reader)?;
    drop(reader);
    source.verify_sha256(expected)?;
    Ok(value)
}

pub fn with_verified_audio_with_registry<T>(
    path: &Path,
    expected: ContentHash,
    registry: &crate::snapshot::VerifiedAudioRegistry,
    read: impl FnOnce(&mut AudioReader) -> io::Result<T>,
) -> io::Result<T> {
    let entry = registry.verify(path, expected)?;
    let mut source = StableSource::open(path)?;
    if !entry.stamp.matches_file(source.file())? {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "verified source changed before PCM read",
        ));
    }
    let mut reader = AudioReader::open_file(source.file().try_clone()?)?;
    let value = read(&mut reader)?;
    drop(reader);
    source.verify()?;
    entry.stamp.verify_current()?;
    Ok(value)
}

pub struct AudioReader(otohane_audio::media::wave::AudioReader);

impl AudioReader {
    pub fn open(path: &Path) -> io::Result<Self> {
        Self::open_file(open_source(path)?)
    }
    pub fn open_file(file: File) -> io::Result<Self> {
        otohane_audio::media::wave::AudioReader::open(file).map(Self)
    }
}
impl std::ops::Deref for AudioReader {
    type Target = otohane_audio::media::wave::AudioReader;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}
impl std::ops::DerefMut for AudioReader {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}
