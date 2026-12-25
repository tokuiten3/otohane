use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom},
};
fn bad(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}
fn unsupported() -> io::Error {
    io::Error::new(
        io::ErrorKind::Unsupported,
        "only RIFF/RF64 WAVE audio has validated geometry",
    )
}
fn le32(b: &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(
        b.try_into().map_err(|_| bad("invalid 32-bit RIFF field"))?,
    ))
}
fn le64(b: &[u8]) -> io::Result<u64> {
    Ok(u64::from_le_bytes(
        b.try_into().map_err(|_| bad("invalid 64-bit RF64 field"))?,
    ))
}
fn seek_forward(file: &mut File, n: u64) -> io::Result<()> {
    file.seek(SeekFrom::Current(
        i64::try_from(n).map_err(|_| bad("chunk size overflow"))?,
    ))?;
    Ok(())
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WaveEncoding {
    Pcm24,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WaveLayout {
    pub sample_rate: u32,
    pub channels: u32,
    pub frames: u64,
    pub encoding: WaveEncoding,
    pub format: i32,
    pub width: usize,
    pub data_offset: u64,
    pub data_bytes: u64,
}

pub fn probe_layout(file: &mut File) -> io::Result<WaveLayout> {
    file.seek(SeekFrom::Start(0))?;
    let size = file.metadata()?.len();
    let mut header = [0; 12];
    file.read_exact(&mut header)
        .map_err(|_| bad("truncated audio header"))?;
    if &header[8..] != b"WAVE" || (&header[..4] != b"RIFF" && &header[..4] != b"RF64") {
        return Err(unsupported());
    }
    let rf64 = &header[..4] == b"RF64";
    let mut remaining = size - 12;
    let mut data64 = None;
    let mut samples64 = None;
    let mut table: Vec<([u8; 4], u64)> = Vec::new();
    if rf64 {
        if le32(&header[4..8])? != u32::MAX || remaining < 8 {
            return Err(bad("invalid RF64 header"));
        }
        let mut ds = [0; 8];
        file.read_exact(&mut ds)?;
        remaining -= 8;
        if &ds[..4] != b"ds64" {
            return Err(bad("RF64 ds64 must be first"));
        }
        let n = u64::from(le32(&ds[4..8])?);
        let extent = n + (n & 1);
        if n < 28 || extent > remaining {
            return Err(bad("invalid RF64 ds64 size"));
        }
        let mut base = [0; 28];
        file.read_exact(&mut base)?;
        if le64(&base[..8])?.checked_add(8) != Some(size) {
            return Err(bad("RF64 size disagrees with file length"));
        }
        data64 = Some(le64(&base[8..16])?);
        samples64 = Some(le64(&base[16..24])?);
        let entries = u64::from(le32(&base[24..28])?);
        let table_bytes = entries
            .checked_mul(12)
            .ok_or_else(|| bad("RF64 table overflow"))?;
        if table_bytes > n - 28 {
            return Err(bad("truncated RF64 table"));
        }
        for _ in 0..entries {
            let mut entry = [0; 12];
            file.read_exact(&mut entry)?;
            table.push(([entry[0], entry[1], entry[2], entry[3]], le64(&entry[4..])?));
        }
        seek_forward(file, extent - 28 - table_bytes)?;
        remaining -= extent;
    } else if u64::from(le32(&header[4..8])?) + 8 != size {
        return Err(bad("RIFF size disagrees with file length"));
    }
    let (mut format, mut data) = (None, None);
    let mut data_offset = None;
    while remaining != 0 {
        if remaining < 8 {
            return Err(bad("truncated RIFF chunk header"));
        }
        let mut chunk = [0; 8];
        file.read_exact(&mut chunk)?;
        remaining -= 8;
        let kind: [u8; 4] = [chunk[0], chunk[1], chunk[2], chunk[3]];
        if &kind == b"ds64" {
            return Err(bad("unexpected or duplicate ds64"));
        }
        let raw = le32(&chunk[4..])?;
        let n = if raw == u32::MAX {
            if !rf64 {
                return Err(bad("oversized chunk outside RF64"));
            }
            if &kind == b"data" {
                data64.ok_or_else(|| bad("missing RF64 data size"))?
            } else {
                let index = table
                    .iter()
                    .position(|(id, _)| id == &kind)
                    .ok_or_else(|| bad("missing RF64 chunk size"))?;
                table.remove(index).1
            }
        } else {
            u64::from(raw)
        };
        if rf64 && &kind == b"data" && (raw != u32::MAX || Some(n) != data64) {
            return Err(bad("invalid RF64 data size"));
        }
        let extent = n
            .checked_add(n & 1)
            .ok_or_else(|| bad("chunk size overflow"))?;
        if extent > remaining {
            return Err(bad("RIFF chunk exceeds file length"));
        }
        if &kind == b"fmt " {
            if format.is_some() {
                return Err(bad("duplicate fmt chunk"));
            }
            let mut bytes = vec![0; n.min(40) as usize];
            file.read_exact(&mut bytes)?;
            seek_forward(file, extent - bytes.len() as u64)?;
            format = Some((n, bytes));
        } else {
            if &kind == b"data" {
                data_offset = Some(file.stream_position()?);
                if data.replace(n).is_some() {
                    return Err(bad("duplicate data chunk"));
                }
            }
            seek_forward(file, extent)?;
        }
        remaining -= extent;
    }
    let (n, b) = format.ok_or_else(|| bad("missing fmt"))?;
    if b.len() < 16 {
        return Err(bad("truncated fmt"));
    }
    let data = data.ok_or_else(|| bad("missing data"))?;
    let u16at = |i| u16::from_le_bytes([b[i], b[i + 1]]) as u64;
    let u32at = |i| le32(&b[i..i + 4]).map(u64::from);
    let (mut tag, channels, rate, byte_rate, align, bits) = (
        u16at(0),
        u16at(2),
        u32at(4)?,
        u32at(8)?,
        u16at(12),
        u16at(14),
    );
    let mut extensible = false;
    if tag == 0xfffe {
        extensible = true;
        if n < 40
            || b.len() < 40
            || u16at(16) < 22
            || b[26..40] != [0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]
        {
            return Err(bad("invalid extensible fmt"));
        }
        tag = u16at(24);
    }
    if ![1, 3].contains(&tag) {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported WAV encoding",
        ));
    }
    let width = bits / 8;
    if channels == 0
        || rate == 0
        || width == 0
        || bits % 8 != 0
        || align != channels * width
        || byte_rate != rate * align
        || data % align != 0
    {
        return Err(bad("inconsistent WAV geometry"));
    }
    let frames = data / align;
    if samples64.is_some_and(|samples| samples != frames) {
        return Err(bad("RF64 sample count disagrees with data"));
    }
    file.seek(SeekFrom::Start(0))?;
    let encoding = if !extensible && tag == 1 && bits == 24 {
        WaveEncoding::Pcm24
    } else {
        WaveEncoding::Other
    };
    let subtype = match (tag, bits) {
        (1, 8) => 5,
        (1, 16) => 2,
        (1, 24) => 3,
        (1, 32) => 4,
        (3, 32) => 6,
        (3, 64) => 7,
        _ => return Err(bad("unsupported WAV encoding")),
    };
    let major = if rf64 {
        0x220000
    } else if extensible {
        0x130000
    } else {
        0x010000
    };
    Ok(WaveLayout {
        format: major | subtype,
        width: width as usize,
        sample_rate: rate as u32,
        channels: channels as u32,
        frames,
        encoding,
        data_offset: data_offset.ok_or_else(|| bad("missing data offset"))?,
        data_bytes: data,
    })
}
