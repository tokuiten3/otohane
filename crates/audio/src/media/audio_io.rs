use std::path::Path;

use super::wave::AudioReader;
use std::{
    fs::File,
    io::{Read, Seek},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub detail: String,
}
impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "decode: {}", self.detail)
    }
}
impl std::error::Error for DecodeError {}
fn err(detail: impl Into<String>) -> DecodeError {
    DecodeError {
        detail: detail.into(),
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SoundInfo {
    pub samplerate: i32,
    pub channels: i32,
    pub frames: i64,
    pub container: Container,
    pub pcm24: bool,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    Wav,
    Wavex,
    Rf64,
    Aiff,
    Au,
    W64,
    Caf,
    Ogg,
    Mp3,
    Flac,
    Mp4,
}
impl Container {
    pub fn name(self) -> &'static str {
        match self {
            Self::Wav => "WAV",
            Self::Wavex => "WAVEX",
            Self::Rf64 => "RF64",
            Self::Aiff => "AIFF",
            Self::Au => "AU",
            Self::W64 => "W64",
            Self::Caf => "CAF",
            Self::Ogg => "OGG",
            Self::Mp3 => "MP3",
            Self::Flac => "FLAC",
            Self::Mp4 => "n/a",
        }
    }
}

fn resolve_ffmpeg_program_for(
    home: Option<&Path>,
    env_override: Option<std::ffi::OsString>,
) -> Result<std::ffi::OsString, DecodeError> {
    if let Some(program) = env_override.filter(|value| !value.is_empty()) {
        return Ok(program);
    }
    if let Some(home) = home {
        if let Some(path) =
            otohane_foundation::config::configured_ffmpeg(home).map_err(|e| err(e.to_string()))?
        {
            return Ok(path.into_os_string());
        }
    }
    Ok(otohane_foundation::platform::resolve("ffmpeg"))
}

fn convert(
    path: &Path,
    demuxer: &str,
    container: Container,
) -> Result<(u32, u32, u64, Container, bool), DecodeError> {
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
        info.sample_rate,
        info.channels,
        info.frames,
        container,
        false,
    ))
}
fn foreign_format(path: &Path, magic: [u8; 4]) -> Option<(&'static str, Container)> {
    Some(match &magic {
        b"FORM" => ("aiff", Container::Aiff),
        b"OggS" => ("ogg", Container::Ogg),
        b"caff" => ("caf", Container::Caf),
        b".snd" => ("au", Container::Au),
        b"riff" => ("w64", Container::W64),
        [b'I', b'D', b'3', _] | [255, 224..=255, _, _] => ("mp3", Container::Mp3),
        b"RIFF" | b"RF64" => return None,
        _ if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("m4a")) =>
        {
            ("mov", Container::Mp4)
        }
        _ => return None,
    })
}
pub fn sound_info(path: &Path) -> Result<SoundInfo, DecodeError> {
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
    let (rate, channels, frames, container, pcm24) = if &magic == b"fLaC" {
        let r = claxon::FlacReader::new(file).map_err(|e| err(e.to_string()))?;
        let i = r.streaminfo();
        if !matches!(i.bits_per_sample, 8 | 16 | 24 | 32) {
            return Err(err("unsupported FLAC depth"));
        }
        (
            i.sample_rate,
            i.channels,
            i.samples.ok_or_else(|| err("unknown FLAC length"))?,
            Container::Flac,
            i.bits_per_sample == 24,
        )
    } else if let Some((demuxer, container)) = foreign_format(path, magic) {
        convert(path, demuxer, container)?
    } else {
        match AudioReader::open(file) {
            Ok(r) => {
                let i = r.info();
                (
                    i.sample_rate,
                    i.channels,
                    i.frames,
                    if &magic == b"RF64" {
                        Container::Rf64
                    } else if r.layout().extensible {
                        Container::Wavex
                    } else {
                        Container::Wav
                    },
                    i.is_pcm24(),
                )
            }
            Err(e) if e.kind() == std::io::ErrorKind::Unsupported && &magic == b"RIFF" => {
                convert(path, "wav", Container::Wav)?
            }
            Err(e) => return Err(fail(e)),
        }
    };
    Ok(SoundInfo {
        samplerate: i32::try_from(rate).map_err(|_| err("invalid rate"))?,
        channels: channels as i32,
        frames: frames as i64,
        container,
        pcm24,
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;

    #[test]
    fn decode_failures_name_the_operation_once() {
        let dir = tempfile::tempdir().expect("tempdir");
        let missing = dir.path().join("missing.wav");
        let error = sound_info(&missing).expect_err("missing source");
        assert_eq!(error.to_string(), format!("decode: {}", error.detail));
    }

    #[test]
    fn audio_io_ffmpeg_resolution_prefers_env_over_config_over_path() {
        let dir = tempfile::tempdir().expect("tempdir");
        let home = dir.path();
        let cfg_bin = home.join("bin/ffmpeg");
        std::fs::write(
            home.join(otohane_foundation::config::MACHINE_CONFIG_FILE),
            format!(
                "schema = \"otohane.machine.v1\"\n[paths]\nffmpeg = '{}'\n",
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
    #[test]
    fn reported_container_names_are_stable() {
        for (container, name) in [
            (Container::Wav, "WAV"),
            (Container::Aiff, "AIFF"),
            (Container::Au, "AU"),
            (Container::W64, "W64"),
            (Container::Wavex, "WAVEX"),
            (Container::Flac, "FLAC"),
            (Container::Caf, "CAF"),
            (Container::Ogg, "OGG"),
            (Container::Rf64, "RF64"),
            (Container::Mp3, "MP3"),
            (Container::Mp4, "n/a"),
        ] {
            assert_eq!(container.name(), name);
        }
    }
}
