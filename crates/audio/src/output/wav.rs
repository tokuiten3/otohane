use std::io;

pub fn float_wave_header(channels: u32, sample_rate: u32, frames: i64) -> io::Result<Vec<u8>> {
    if channels == 0 || sample_rate == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid WAV geometry",
        ));
    }
    let h_error = |_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "'H' format requires 0 <= number <= 65535",
        )
    };
    let i_error = |_| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "'I' format requires 0 <= number <= 4294967295",
        )
    };
    let channels = u16::try_from(channels).map_err(h_error)?;
    let frame_bytes = u64::from(channels) * 4;
    let byte_rate = u32::try_from(u64::from(sample_rate) * frame_bytes).map_err(i_error)?;
    let align = u16::try_from(frame_bytes).map_err(h_error)?;
    let frames = u32::try_from(frames).map_err(i_error)?;
    let payload = u64::from(frames) * frame_bytes;
    let riff_size = u32::try_from(payload + 48).map_err(i_error)?;
    let data_size = u32::try_from(payload).map_err(i_error)?;
    Ok([
        b"RIFF".as_slice(),
        &riff_size.to_le_bytes(),
        b"WAVEfmt ",
        &16u32.to_le_bytes(),
        &3u16.to_le_bytes(),
        &channels.to_le_bytes(),
        &sample_rate.to_le_bytes(),
        &byte_rate.to_le_bytes(),
        &align.to_le_bytes(),
        &32u16.to_le_bytes(),
        b"fact",
        &4u32.to_le_bytes(),
        &frames.to_le_bytes(),
        b"data",
        &data_size.to_le_bytes(),
    ]
    .concat())
}

pub fn pcm24_wave_header(frames: u64, rate: u32, channels: u16) -> io::Result<Vec<u8>> {
    pcm_wave_header(frames, rate, channels, 24)
}
pub fn pcm16_wave_header(frames: u64, rate: u32, channels: u16) -> io::Result<Vec<u8>> {
    pcm_wave_header(frames, rate, channels, 16)
}
fn pcm_wave_header(frames: u64, rate: u32, channels: u16, bits: u16) -> io::Result<Vec<u8>> {
    if channels == 0 || rate == 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid PCM WAV geometry",
        ));
    }
    let block = u32::from(channels) * u32::from(bits / 8);
    let too_long = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "切り出しが WAV の上限を超えます",
        )
    };
    let data = frames
        .checked_mul(u64::from(block))
        .and_then(|bytes| u32::try_from(bytes).ok())
        .ok_or_else(too_long)?;
    let riff = data
        .checked_add(36 + riff_padding(u64::from(data)).len() as u32)
        .ok_or_else(too_long)?;
    let bytes_per_second = rate.checked_mul(block).ok_or_else(too_long)?;
    let block = u16::try_from(block).map_err(|_| too_long())?;
    let mut h = Vec::with_capacity(44);
    h.extend_from_slice(b"RIFF");
    h.extend_from_slice(&riff.to_le_bytes());
    h.extend_from_slice(b"WAVEfmt ");
    h.extend_from_slice(&16u32.to_le_bytes());
    h.extend_from_slice(&1u16.to_le_bytes());
    h.extend_from_slice(&channels.to_le_bytes());
    h.extend_from_slice(&rate.to_le_bytes());
    h.extend_from_slice(&bytes_per_second.to_le_bytes());
    h.extend_from_slice(&block.to_le_bytes());
    h.extend_from_slice(&bits.to_le_bytes());
    h.extend_from_slice(b"data");
    h.extend_from_slice(&data.to_le_bytes());
    Ok(h)
}

pub fn append_pcm24(samples: &[f64], bytes: &mut Vec<u8>) {
    for &v in samples {
        let s = (v * 8_388_608.0)
            .round_ties_even()
            .clamp(-8_388_608.0, 8_388_607.0) as i32;
        bytes.extend_from_slice(&s.to_le_bytes()[..3]);
    }
}

pub fn riff_padding(payload_bytes: u64) -> &'static [u8] {
    if payload_bytes.is_multiple_of(2) {
        &[]
    } else {
        &[0]
    }
}
