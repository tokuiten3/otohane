use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};

use std::{fs::File, io, path::Path};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AudioInfo {
    pub frames: u64,
    pub sample_rate: u32,
    pub channels: u32,
    pub sample_format: SampleFormat,
}

impl AudioInfo {
    pub fn is_pcm24(self) -> bool {
        self.sample_format == SampleFormat::Pcm24
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleFormat {
    PcmU8,
    Pcm16,
    Pcm24,
    Pcm32,
    Float32,
    Float64,
}
impl SampleFormat {
    pub fn bytes(self) -> usize {
        match self {
            Self::PcmU8 => 1,
            Self::Pcm16 => 2,
            Self::Pcm24 => 3,
            Self::Pcm32 | Self::Float32 => 4,
            Self::Float64 => 8,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::PcmU8 => "PCM_U8",
            Self::Pcm16 => "PCM_16",
            Self::Pcm24 => "PCM_24",
            Self::Pcm32 => "PCM_32",
            Self::Float32 => "FLOAT",
            Self::Float64 => "DOUBLE",
        }
    }
}
pub use super::riff::WaveLayout;

pub struct AudioReader {
    decoder: BufReader<File>,
    layout: WaveLayout,
    remaining: Option<u64>,
}
impl AudioReader {
    pub fn open(mut file: File) -> io::Result<Self> {
        let layout = super::riff::probe_layout(&mut file)?;
        file.seek(SeekFrom::Start(layout.data_offset))?;
        Ok(Self {
            decoder: BufReader::new(file),
            layout,
            remaining: Some(layout.info.frames),
        })
    }
    pub fn layout(&self) -> &WaveLayout {
        &self.layout
    }
    pub fn info(&self) -> AudioInfo {
        self.layout.info
    }
    pub fn seek_frame(&mut self, frame: u64) -> io::Result<()> {
        if frame > self.layout.info.frames {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "audio seek is out of bounds",
            ));
        }
        self.remaining = None;
        self.decoder.seek(SeekFrom::Start(
            self.layout.data_offset
                + frame
                    * u64::from(self.layout.info.channels)
                    * self.layout.info.sample_format.bytes() as u64,
        ))?;
        self.remaining = Some(self.layout.info.frames - frame);
        Ok(())
    }
    pub fn read_frames(&mut self, buffer: &mut [f64]) -> io::Result<usize> {
        let channels = self.layout.info.channels as usize;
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
        let width = self.layout.info.sample_format.bytes();
        let mut bytes = [0u8; 8192];
        for chunk in buffer[..requested * channels].chunks_mut(bytes.len() / width) {
            let payload = &mut bytes[..chunk.len() * width];
            self.decoder.read_exact(payload)?;
            for (dst, b) in chunk.iter_mut().zip(payload.chunks_exact(width)) {
                *dst = match self.layout.info.sample_format {
                    SampleFormat::PcmU8 => (f64::from(b[0]) - 128.) / 128.,
                    SampleFormat::Pcm16 => f64::from(i16::from_le_bytes([b[0], b[1]])) / 32768.,
                    SampleFormat::Pcm24 => {
                        f64::from(i32::from_le_bytes([0, b[0], b[1], b[2]])) / 2147483648.
                    }
                    SampleFormat::Pcm32 => {
                        f64::from(i32::from_le_bytes([b[0], b[1], b[2], b[3]])) / 2147483648.
                    }
                    SampleFormat::Float32 => {
                        f64::from(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                    }
                    SampleFormat::Float64 => {
                        f64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]])
                    }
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

pub fn write_pcm24(path: &Path, samples: &[i32], rate: u32, channels: u16) -> io::Result<()> {
    if channels == 0 || rate == 0 || !samples.len().is_multiple_of(channels as usize) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid PCM24 geometry",
        ));
    }
    let header = crate::output::wav::pcm24_wave_header(
        (samples.len() / channels as usize) as u64,
        rate,
        channels,
    )?;
    let mut writer = BufWriter::new(File::create(path)?);
    writer.write_all(&header)?;
    for sample in samples {
        writer.write_all(&sample.to_le_bytes()[1..])?;
    }
    writer.write_all(crate::output::wav::riff_padding(samples.len() as u64 * 3))?;
    writer.flush()
}
