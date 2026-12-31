use std::{fs, path::Path};

#[derive(Clone, Copy)]
pub enum Container {
    Riff,
    Rf64,
    ExtensibleRf64,
}

fn chunk(wav: &mut Vec<u8>, id: &[u8; 4], bytes: &[u8], size: u32) {
    wav.extend(id);
    wav.extend(size.to_le_bytes());
    wav.extend(bytes);
    if bytes.len() % 2 == 1 {
        wav.push(0);
    }
}

fn wave(
    container: Container,
    rate: u32,
    channels: u16,
    bits: u16,
    format: u16,
    fact: bool,
    data: &[u8],
) -> Vec<u8> {
    let align = channels * (bits / 8);
    let data_len = u32::try_from(data.len()).unwrap();
    let frames = data_len / u32::from(align);
    let mut chunks = Vec::new();
    let mut fmt = Vec::new();
    let extensible = matches!(container, Container::ExtensibleRf64);
    fmt.extend(if extensible { 0xfffe } else { format }.to_le_bytes());
    fmt.extend(channels.to_le_bytes());
    fmt.extend(rate.to_le_bytes());
    fmt.extend((rate * u32::from(align)).to_le_bytes());
    fmt.extend(align.to_le_bytes());
    fmt.extend(bits.to_le_bytes());
    if extensible {
        fmt.extend(22u16.to_le_bytes());
        fmt.extend(bits.to_le_bytes());
        fmt.extend(0u32.to_le_bytes());
        fmt.extend(format.to_le_bytes());
        fmt.extend([0, 0, 0, 0, 16, 0, 128, 0, 0, 170, 0, 56, 155, 113]);
    } else if fact {
        fmt.extend(0u16.to_le_bytes());
    }
    chunk(&mut chunks, b"fmt ", &fmt, fmt.len() as u32);
    if fact {
        chunk(&mut chunks, b"fact", &frames.to_le_bytes(), 4);
    }
    let riff_size = 4 + chunks.len() as u32 + 8 + data_len + data_len % 2;
    let mut wav = Vec::new();
    let size = match container {
        Container::Riff => {
            wav.extend(b"RIFF");
            wav.extend(riff_size.to_le_bytes());
            wav.extend(b"WAVE");
            data_len
        }
        Container::Rf64 | Container::ExtensibleRf64 => {
            wav.extend(b"RF64");
            wav.extend(u32::MAX.to_le_bytes());
            wav.extend(b"WAVE");
            let mut ds64 = Vec::new();
            for value in [riff_size + 36, data_len, frames] {
                ds64.extend(u64::from(value).to_le_bytes());
            }
            ds64.extend(0u32.to_le_bytes());
            chunk(&mut wav, b"ds64", &ds64, 28);
            u32::MAX
        }
    };
    wav.extend(chunks);
    chunk(&mut wav, b"data", data, size);
    wav
}

pub fn pcm(
    container: Container,
    rate: u32,
    channels: u16,
    bits: u16,
    frames: usize,
    sample: impl Fn(usize, usize) -> i32,
) -> Vec<u8> {
    let width = usize::from(bits / 8);
    let mut data = Vec::with_capacity(frames * usize::from(channels) * width);
    for frame in 0..frames {
        for channel in 0..usize::from(channels) {
            data.extend(&sample(frame, channel).to_le_bytes()[..width]);
        }
    }
    wave(container, rate, channels, bits, 1, false, &data)
}

pub fn float_wave(rate: u32, channels: u16, samples: &[f32], with_fact: bool) -> Vec<u8> {
    let data: Vec<_> = samples
        .iter()
        .flat_map(|sample| sample.to_le_bytes())
        .collect();
    wave(Container::Riff, rate, channels, 32, 3, with_fact, &data)
}

pub fn write_pcm24(
    path: &Path,
    rate: u32,
    channels: u16,
    frames: usize,
    sample: impl Fn(usize, usize) -> i32,
) {
    fs::write(
        path,
        pcm(Container::Riff, rate, channels, 24, frames, |f, c| {
            sample(f, c).clamp(-8_388_608, 8_388_607)
        }),
    )
    .unwrap();
}
