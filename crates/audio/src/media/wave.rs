use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

use std::{fs::File, io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioInfo {
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u32,
    pub format: i32,
}

pub struct AudioReader {
    decoder: BufReader<File>,
    offset: u64,
    width: usize,
    info: AudioInfo,
    remaining: Option<u64>,
}
impl AudioReader {
    pub fn from_wave(file: File, geometry: (u32, u32, u64)) -> io::Result<Self> {
        let reader = Self::open(file)?;
        let info = reader.info;
        if (info.sample_rate, info.channels, info.frames) != geometry {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "decoder geometry differs from RIFF",
            ));
        }
        Ok(reader)
    }
    pub fn open(mut file: File) -> io::Result<Self> {
        let layout = super::riff::probe_layout(&mut file)?;
        let offset = layout.data_offset;
        let width = layout.width;
        let info = AudioInfo {
            sample_rate: layout.sample_rate,
            channels: layout.channels,
            frames: layout.frames,
            format: layout.format,
        };
        file.seek(SeekFrom::Start(offset))?;
        Ok(Self {
            decoder: BufReader::new(file),
            offset,
            width,
            info,
            remaining: Some(info.frames),
        })
    }
    pub fn info(&self) -> AudioInfo {
        self.info
    }
    pub fn seek_frame(&mut self, frame: u64) -> io::Result<()> {
        if frame > self.info.frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio seek is out of bounds",
            ));
        }
        self.remaining = None;
        self.decoder.seek(SeekFrom::Start(
            self.offset + frame * u64::from(self.info.channels) * self.width as u64,
        ))?;
        self.remaining = Some(self.info.frames - frame);
        Ok(())
    }
    pub fn read_frames(&mut self, buffer: &mut [f64]) -> io::Result<usize> {
        let channels = self.info.channels as usize;
        if !buffer.len().is_multiple_of(channels) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "buffer must hold whole frames",
            ));
        }
        let remaining = self.remaining.ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidData,
                "audio position is unknown; seek before reading",
            )
        })?;
        let requested = ((buffer.len() / channels) as u64).min(remaining) as usize;
        if requested == 0 {
            return Ok(0);
        }
        self.remaining = None;
        let mut bytes = [0u8; 8192];
        for chunk in buffer[..requested * channels].chunks_mut(bytes.len() / self.width) {
            let payload = &mut bytes[..chunk.len() * self.width];
            self.decoder.read_exact(payload)?;
            for (dst, b) in chunk.iter_mut().zip(payload.chunks_exact(self.width)) {
                *dst = match self.info.format & 0xffff {
                    5 => (f64::from(b[0]) - 128.) / 128.,
                    2 => f64::from(i16::from_le_bytes([b[0], b[1]])) / 32768.,
                    3 => f64::from(i32::from_le_bytes([0, b[0], b[1], b[2]])) / 2147483648.,
                    4 => f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) / 2147483648.,
                    6 => f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]])),
                    _ => f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]),
                };
            }
        }
        if buffer[..requested * channels]
            .iter()
            .any(|v| !v.is_finite())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "audio contains non-finite samples",
            ));
        }
        self.remaining = Some(remaining - requested as u64);
        Ok(requested)
    }
}

pub fn write_pcm24(path: &Path, samples: &[i32], rate: i32, channels: i32) -> io::Result<()> {
    if channels <= 0 || rate <= 0 || !samples.len().is_multiple_of(channels as usize) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid PCM24 geometry",
        ));
    }
    let header = crate::output::wav::pcm24_wave_header(
        (samples.len() / channels as usize) as u64,
        rate as u32,
        u16::try_from(channels).map_err(io::Error::other)?,
    )?;
    let mut writer = BufWriter::new(File::create(path)?);
    writer.write_all(&header)?;
    for sample in samples {
        writer.write_all(&sample.to_le_bytes()[1..])?;
    }
    writer.write_all(crate::output::wav::riff_padding(samples.len() as u64 * 3))?;
    writer.flush()
}
