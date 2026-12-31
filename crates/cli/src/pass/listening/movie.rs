use super::{read, scratch_dir};
use crate::util::invalid;
use otohane_io::audio::open_audio;
use std::{
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::atomic::AtomicBool,
    time::Duration,
};

const FFPROBE_TIMEOUT: Duration = Duration::from_secs(60);
const FFMPEG_MP4_TIMEOUT: Duration = Duration::from_secs(900);

pub(super) fn ffmpeg() -> io::Result<PathBuf> {
    otohane_perception::setup::local_ffmpeg().map_err(invalid)
}

fn ffprobe(encoder: &Path) -> io::Result<PathBuf> {
    let sibling = encoder.with_file_name(otohane_foundation::platform::program("ffprobe"));
    if sibling.is_file() && otohane_perception::setup::require_executable(&sibling).is_ok() {
        return Ok(sibling);
    }
    if let Some(found) = otohane_foundation::platform::search("ffprobe") {
        if otohane_perception::setup::require_executable(&found).is_ok() {
            return Ok(found);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::NotFound,
        "cannot find `ffprobe`; install ffmpeg/ffprobe or set OTOHANE_FFMPEG",
    ))
}

fn probe_duration(encoder: &Path, media: &Path) -> io::Result<f64> {
    let program = ffprobe(encoder)?;
    let scratch = scratch_dir()?;
    let out_file = scratch.path().join("duration.txt");
    let mut source = OsString::from("file:");
    source.push(media);
    let spec = otohane_perception::stage::StageCommand {
        program: program.into_os_string(),
        args: vec![
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-protocol_whitelist"),
            OsString::from("file"),
            OsString::from("-show_entries"),
            OsString::from("format=duration"),
            OsString::from("-of"),
            OsString::from("default=noprint_wrappers=1:nokey=1"),
            source,
        ],
        environment: otohane_perception::stage::media_environment(scratch.path()),
        stdout: Some(out_file.clone()),
    };
    otohane_perception::stage::run("ffprobe", &spec, FFPROBE_TIMEOUT, &AtomicBool::new(false))
        .map_err(|error| invalid(format!("ffprobe failed: {error}")))?;
    let bytes = read(&out_file)?;
    String::from_utf8_lossy(&bytes)
        .trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
        .ok_or_else(|| invalid("ffprobe could not measure the encoded movie"))
}

// Video-indexed listeners drop audio past the last whole second, so the picture always covers it.
pub(super) fn encode_wav_mp4(encoder: &Path, wav: &Path, mp4: &Path) -> io::Result<f64> {
    let info = open_audio(wav)?.info();
    let seconds = info.frames.div_ceil(u64::from(info.sample_rate));
    let scratch = scratch_dir()?;
    let mut source = OsString::from("file:");
    source.push(wav);
    let spec = otohane_perception::stage::StageCommand {
        program: encoder.as_os_str().to_os_string(),
        args: vec![
            OsString::from("-nostdin"),
            OsString::from("-v"),
            OsString::from("error"),
            OsString::from("-y"),
            OsString::from("-f"),
            OsString::from("lavfi"),
            OsString::from("-i"),
            OsString::from(format!("color=black:s=320x180:r=1:d={seconds}")),
            OsString::from("-protocol_whitelist"),
            OsString::from("file"),
            OsString::from("-i"),
            source,
            OsString::from("-map"),
            OsString::from("0:v"),
            OsString::from("-map"),
            OsString::from("1:a"),
            OsString::from("-c:v"),
            OsString::from("libx264"),
            OsString::from("-pix_fmt"),
            OsString::from("yuv420p"),
            OsString::from("-c:a"),
            OsString::from("aac"),
            OsString::from("-b:a"),
            OsString::from("320k"),
            mp4.as_os_str().to_os_string(),
        ],
        environment: otohane_perception::stage::media_environment(scratch.path()),
        stdout: None,
    };
    otohane_perception::stage::run(
        "encode_mp4",
        &spec,
        FFMPEG_MP4_TIMEOUT,
        &AtomicBool::new(false),
    )
    .map_err(|error| invalid(format!("ffmpeg mp4 encoding failed: {error}")))?;
    check_duration(encoder, mp4, seconds)
}

pub(super) fn check_duration(encoder: &Path, mp4: &Path, seconds: u64) -> io::Result<f64> {
    let measured = probe_duration(encoder, mp4)?;
    if (measured - seconds as f64).abs() > 0.1 {
        return Err(invalid(format!(
            "encoded movie lasts {measured}s instead of {seconds}s"
        )));
    }
    Ok(measured)
}
