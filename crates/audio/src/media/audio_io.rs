use std::path::Path;

use super::wave::AudioReader;
use std::{
    fs::File,
    io::{Read, Seek},
};

pub use otohane_foundation::audio::AudioAdapterError;
fn err(detail: impl Into<String>) -> AudioAdapterError {
    AudioAdapterError {
        operation: "decode".into(),
        detail: detail.into(),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundInfo {
    pub samplerate: i32,
    pub channels: i32,
    pub frames: i64,
    pub subtype: String,
    pub format: i32,
}
impl SoundInfo {
    pub fn format_major(&self) -> Option<&'static str> {
        format_name(MAJOR_FORMATS, self.format & 0x0fff0000)
    }
}

#[rustfmt::skip]
const MAJOR_FORMATS: &[(i32, &str)] = &[
    (0x010000, "WAV"), (0x020000, "AIFF"), (0x030000, "AU"),
    (0x040000, "RAW"), (0x050000, "PAF"), (0x060000, "SVX"),
    (0x070000, "NIST"), (0x080000, "VOC"), (0x0a0000, "IRCAM"),
    (0x0b0000, "W64"), (0x0c0000, "MAT4"), (0x0d0000, "MAT5"),
    (0x0e0000, "PVF"), (0x0f0000, "XI"), (0x100000, "HTK"),
    (0x110000, "SDS"), (0x120000, "AVR"), (0x130000, "WAVEX"),
    (0x160000, "SD2"), (0x170000, "FLAC"), (0x180000, "CAF"),
    (0x190000, "WVE"), (0x200000, "OGG"), (0x210000, "MPC2K"),
    (0x220000, "RF64"), (0x230000, "MP3"),
];
#[rustfmt::skip]
const SUBTYPES: &[(i32, &str)] = &[
    (0x0000, "FILE"), (0x0001, "PCM_S8"), (0x0002, "PCM_16"),
    (0x0003, "PCM_24"), (0x0004, "PCM_32"), (0x0005, "PCM_U8"),
    (0x0006, "FLOAT"), (0x0007, "DOUBLE"), (0x0010, "ULAW"),
    (0x0011, "ALAW"), (0x0012, "IMA_ADPCM"), (0x0013, "MS_ADPCM"),
    (0x0020, "GSM610"), (0x0021, "VOX_ADPCM"), (0x0022, "NMS_ADPCM_16"),
    (0x0023, "NMS_ADPCM_24"), (0x0024, "NMS_ADPCM_32"), (0x0030, "G721_32"),
    (0x0031, "G723_24"), (0x0032, "G723_40"), (0x0040, "DWVW_12"),
    (0x0041, "DWVW_16"), (0x0042, "DWVW_24"), (0x0043, "DWVW_N"),
    (0x0050, "DPCM_8"), (0x0051, "DPCM_16"), (0x0060, "VORBIS"),
    (0x0064, "OPUS"), (0x0070, "ALAC_16"), (0x0071, "ALAC_20"),
    (0x0072, "ALAC_24"), (0x0073, "ALAC_32"), (0x0080, "MPEG_LAYER_I"),
    (0x0081, "MPEG_LAYER_II"), (0x0082, "MPEG_LAYER_III"),
];

fn format_name(table: &[(i32, &'static str)], code: i32) -> Option<&'static str> {
    table
        .binary_search_by_key(&code, |entry| entry.0)
        .ok()
        .map(|i| table[i].1)
}

#[derive(Clone, Debug)]
pub struct DecodedAudioF32 {
    pub info: SoundInfo,
    pub samples: Vec<f32>,
}
impl DecodedAudioF32 {
    pub fn decoded_frames(&self) -> usize {
        self.samples
            .len()
            .checked_div(self.info.channels as usize)
            .unwrap_or_default()
    }
}

fn resolve_ffmpeg_program_for(
    home: Option<&Path>,
    env_override: Option<std::ffi::OsString>,
) -> Result<std::ffi::OsString, AudioAdapterError> {
    if let Some(program) = env_override.filter(|value| !value.is_empty()) {
        return Ok(program);
    }
    if let Some(home) = home {
        if let Some(config) = otohane_foundation::config::MachineConfig::load_from_home(home)
            .map_err(|e| err(e.to_string()))?
        {
            if let Some(path) = config
                .try_resolve_ffmpeg(home)
                .map_err(|e| err(e.to_string()))?
            {
                return Ok(path.into_os_string());
            }
        }
    }
    Ok(otohane_foundation::platform::resolve("ffmpeg"))
}

fn convert(
    path: &Path,
    demuxer: &str,
    major: i32,
) -> Result<(Decoder, u32, u32, u64, i32), AudioAdapterError> {
    let temp = tempfile::tempdir().map_err(|e| err(e.to_string()))?;
    let target = temp.path().join("decoded.wav");
    let env_override = std::env::var_os("OTOHANE_FFMPEG");
    let home = if env_override.as_ref().is_some_and(|v| !v.is_empty()) {
        None
    } else {
        otohane_foundation::config::machine_home().ok()
    };
    let program = resolve_ffmpeg_program_for(home.as_deref(), env_override)?;
    let mut source = std::ffi::OsString::from("file:");
    source.push(path);
    let status = std::process::Command::new(program)
        .args([
            "-nostdin",
            "-v",
            "error",
            "-protocol_whitelist",
            "file",
            "-f",
            demuxer,
            "-i",
        ])
        .arg(source)
        .args(["-map", "0:a:0", "-c:a", "pcm_f32le", "-rf64", "auto"])
        .stdin(std::process::Stdio::null())
        .arg(&target)
        .status()
        .map_err(|e| err(e.to_string()))?;
    if !status.success() {
        return Err(err("FFmpeg audio conversion failed"));
    }
    let wave = File::open(target)
        .and_then(AudioReader::open)
        .map_err(|e| err(e.to_string()))?;
    let info = wave.info();
    Ok((
        Decoder::Wave(wave),
        info.sample_rate,
        info.channels,
        info.frames,
        major | 6,
    ))
}
fn foreign_format(path: &Path, magic: [u8; 4]) -> Option<(&'static str, i32)> {
    Some(match &magic {
        b"FORM" => ("aiff", 0x020000),
        b"OggS" => ("ogg", 0x200000),
        b"caff" => ("caf", 0x180000),
        b".snd" => ("au", 0x030000),
        b"riff" => ("w64", 0x0b0000),
        [b'I', b'D', b'3', _] | [255, 224..=255, _, _] => ("mp3", 0x230000),
        b"RIFF" | b"RF64" => return None,
        _ if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("m4a")) =>
        {
            ("mov", 0)
        }
        _ => return None,
    })
}
enum Decoder {
    Wave(AudioReader),
    Flac(claxon::FlacReader<File>, f32),
}
fn open(path: &Path) -> Result<(Decoder, SoundInfo), AudioAdapterError> {
    let fail = |error: std::io::Error| {
        err(format!(
            "Error opening {}: {error}",
            otohane_foundation::quoted(&path.to_string_lossy())
        ))
    };
    let mut file = File::open(path).map_err(fail)?;
    let mut magic = [0; 4];
    file.read_exact(&mut magic).map_err(fail)?;
    file.rewind().map_err(fail)?;
    let (decoder, rate, channels, frames, format) = if &magic == b"fLaC" {
        let r = claxon::FlacReader::new(file).map_err(|e| err(e.to_string()))?;
        let i = r.streaminfo();
        let subtype = match i.bits_per_sample {
            8 => 1,
            16 => 2,
            24 => 3,
            32 => 4,
            _ => return Err(err("unsupported FLAC depth")),
        };
        (
            Decoder::Flac(r, 2f32.powi(1 - i.bits_per_sample as i32)),
            i.sample_rate,
            i.channels,
            i.samples.ok_or_else(|| err("unknown FLAC length"))?,
            0x170000 | subtype,
        )
    } else if let Some((demuxer, major)) = foreign_format(path, magic) {
        convert(path, demuxer, major)?
    } else {
        match AudioReader::open(file) {
            Ok(r) => {
                let i = r.info();
                (
                    Decoder::Wave(r),
                    i.sample_rate,
                    i.channels,
                    i.frames,
                    i.format,
                )
            }
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported && &magic == b"RIFF" => {
                convert(path, "wav", 0x010000)?
            }
            Err(e) => return Err(fail(e)),
        }
    };
    Ok((
        decoder,
        SoundInfo {
            samplerate: i32::try_from(rate).map_err(|_| err("invalid rate"))?,
            channels: channels as i32,
            frames: frames as i64,
            subtype: format_name(SUBTYPES, format & 0xffff)
                .unwrap_or("n/a")
                .into(),
            format,
        },
    ))
}
pub fn sound_info(path: &Path) -> Result<SoundInfo, AudioAdapterError> {
    Ok(open(path)?.1)
}
pub fn read_audio_f32(path: &Path) -> Result<DecodedAudioF32, AudioAdapterError> {
    read_audio_f32_head(path, usize::MAX)
}
pub fn read_audio_f32_head(
    path: &Path,
    max_frames: usize,
) -> Result<DecodedAudioF32, AudioAdapterError> {
    read_audio_f32_head_with(path, max_frames, |_| Ok(()))
}

pub fn read_audio_f32_head_with(
    path: &Path,
    max_frames: usize,
    validate: impl FnOnce(&SoundInfo) -> Result<(), AudioAdapterError>,
) -> Result<DecodedAudioF32, AudioAdapterError> {
    let (mut decoder, info) = open(path)?;
    validate(&info)?;
    let channels = info.channels as usize;
    let frames = usize::try_from((info.frames as u64).min(max_frames as u64))
        .map_err(|_| err("invalid audio geometry"))?;
    let len = frames
        .checked_mul(channels)
        .ok_or_else(|| err("invalid audio geometry"))?;
    if len > isize::MAX as usize / std::mem::size_of::<f32>() {
        return Err(err("decoded audio exceeds maximum allocation size"));
    }
    let mut samples = Vec::new();
    match &mut decoder {
        Decoder::Wave(reader) => {
            let mut buf = vec![0.; len.min((65536 / channels).max(1) * channels)];
            while samples.len() < len {
                let n = buf.len().min(len - samples.len());
                reader
                    .read_frames(&mut buf[..n])
                    .map_err(|e| err(e.to_string()))?;
                samples.try_reserve(n).map_err(|e| err(e.to_string()))?;
                samples.extend(buf[..n].iter().map(|v| *v as f32));
            }
        }
        Decoder::Flac(reader, scale) => {
            for sample in reader.samples().take(len) {
                samples.push(sample.map_err(|e| err(e.to_string()))? as f32 * *scale);
            }
            if samples.len() != len {
                return Err(err("decoder returned incomplete frame geometry"));
            }
        }
    }
    Ok(DecodedAudioF32 { info, samples })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn audio_io_ffmpeg_resolution_prefers_env_over_config_over_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let cfg_bin = home.join("bin/ffmpeg");
        std::fs::write(
            home.join(otohane_foundation::config::MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\nffmpeg = \"{}\"\n",
                cfg_bin.display()
            ),
        )
        .expect("write config.toml");

        assert_eq!(
            resolve_ffmpeg_program_for(Some(home), Some(OsString::from("/env/ffmpeg")))
                .expect("env override"),
            OsString::from("/env/ffmpeg")
        );
        assert_eq!(
            resolve_ffmpeg_program_for(Some(home), Some(OsString::new()))
                .expect("empty env uses config"),
            cfg_bin.as_os_str()
        );
        assert_eq!(
            resolve_ffmpeg_program_for(Some(home), None).expect("config override"),
            cfg_bin.as_os_str()
        );
    }
}
