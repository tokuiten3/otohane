use otohane_foundation::{Error, Result};
use std::io::{Read, Seek, SeekFrom};

pub const READER_VERSION: &str = "2/rust-riff";

fn io_error(e: std::io::Error) -> Error {
    Error::new(e.to_string())
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

pub struct RiffWave {
    pub fmt: Vec<u8>,
    pub data_offset: u64,
    pub data_bytes: u64,
}

pub fn inspect_riff_wave<R: Read + Seek>(handle: &mut R) -> Result<RiffWave> {
    let mut fmt = None;
    let mut data = None;
    handle.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let mut header = [0u8; 12];
    if handle.read_exact(&mut header).is_err() || &header[..4] != b"RIFF" || &header[8..] != b"WAVE"
    {
        return Err(Error::new("reader_requires_RIFF_WAVE"));
    }
    let end = u32le(&header[4..]) as u64 + 8;
    if handle.seek(SeekFrom::End(0)).map_err(io_error)? != end {
        return Err(Error::new("RIFF size disagrees with the file length"));
    }
    let mut pos = 12u64;
    while pos < end {
        if end - pos < 8 {
            return Err(Error::new("truncated WAV chunk header"));
        }
        handle.seek(SeekFrom::Start(pos)).map_err(io_error)?;
        let mut chunk = [0; 8];
        handle.read_exact(&mut chunk).map_err(io_error)?;
        let size = u32le(&chunk[4..]) as u64;
        let offset = pos + 8;
        let next = offset + size + (size & 1);
        if next > end {
            return Err(Error::new("truncated WAV chunk or missing padding"));
        }
        match &chunk[..4] {
            b"fmt " => {
                if fmt.is_some() || size < 16 {
                    return Err(Error::new("invalid or duplicate fmt chunk"));
                }
                let mut bytes = vec![0; size.min(40) as usize];
                handle.read_exact(&mut bytes).map_err(io_error)?;
                fmt = Some(bytes);
            }
            b"data" => {
                if data.is_some() {
                    return Err(Error::new("multiple_data_chunks_not_supported"));
                }
                data = Some((offset, size));
            }
            _ => (),
        }
        pos = next;
    }
    fmt.zip(data)
        .map(|(fmt, (data_offset, data_bytes))| RiffWave {
            fmt,
            data_offset,
            data_bytes,
        })
        .ok_or_else(|| Error::new("WAV requires fmt and data chunks"))
}
