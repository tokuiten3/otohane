use otohane_foundation::{Error, Result};
use std::io::{Read, Seek, SeekFrom};

pub fn reader_version() -> String {
    "2/rust-riff".into()
}

fn unsupported(message: &str) -> Error {
    Error {
        kind: "UnsupportedRender".into(),
        message: message.into(),
    }
}
fn io_error(e: std::io::Error) -> Error {
    Error::value(e.to_string())
}
fn u32le(b: &[u8]) -> u32 {
    u32::from_le_bytes([b[0], b[1], b[2], b[3]])
}

/// Visits each chunk with its FourCC, payload offset, and a reader bounded to the payload.
pub fn walk_riff_wave<R: Read + Seek>(
    handle: &mut R,
    mut visit: impl FnMut([u8; 4], u64, &mut std::io::Take<&mut R>) -> Result<()>,
) -> Result<()> {
    handle.seek(SeekFrom::Start(0)).map_err(io_error)?;
    let mut header = [0u8; 12];
    if handle.read_exact(&mut header).is_err() || &header[..4] != b"RIFF" || &header[8..] != b"WAVE"
    {
        return Err(unsupported("reader_requires_RIFF_WAVE"));
    }
    let end = u32le(&header[4..]) as u64 + 8;
    if handle.seek(SeekFrom::End(0)).map_err(io_error)? != end {
        return Err(Error::value("RIFF size disagrees with the file length"));
    }
    let mut pos = 12u64;
    while pos < end {
        if end - pos < 8 {
            return Err(Error::value("truncated WAV chunk header"));
        }
        handle.seek(SeekFrom::Start(pos)).map_err(io_error)?;
        let mut chunk = [0; 8];
        handle.read_exact(&mut chunk).map_err(io_error)?;
        let size = u32le(&chunk[4..]) as u64;
        let offset = pos + 8;
        let next = offset + size + (size & 1);
        if next > end {
            return Err(Error::value("truncated WAV chunk or missing padding"));
        }
        visit(
            [chunk[0], chunk[1], chunk[2], chunk[3]],
            offset,
            &mut handle.take(size),
        )?;
        pos = next;
    }
    Ok(())
}

pub fn inspect_riff_wave<R: Read + Seek>(handle: &mut R) -> Result<(Vec<u8>, (u64, u64))> {
    let mut fmt = None;
    let mut data = None;
    walk_riff_wave(handle, |id, offset, payload| {
        let size = payload.limit();
        match &id {
            b"fmt " => {
                if fmt.is_some() || size < 16 {
                    return Err(Error::value("invalid or duplicate fmt chunk"));
                }
                let mut bytes = vec![0; size.min(40) as usize];
                payload.read_exact(&mut bytes).map_err(io_error)?;
                fmt = Some(bytes);
            }
            b"data" => {
                if data.is_some() {
                    return Err(unsupported("multiple_data_chunks_not_supported"));
                }
                data = Some((offset, size));
            }
            _ => (),
        }
        Ok(())
    })?;
    fmt.zip(data)
        .ok_or_else(|| Error::value("WAV requires fmt and data chunks"))
}
