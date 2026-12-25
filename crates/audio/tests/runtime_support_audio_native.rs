use otohane_audio::{media::audio_io::read_audio_f32, program::wav_readback::walk_riff_wave};
use std::io::{Cursor, Read};

#[test]
fn float32_native_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.wav");
    let samples = [-0.75_f32, 0.25, 0.1, -0.2];
    let mut bytes = otohane_audio::output::wav::float_wave_header(2, 48000, 2).unwrap();
    bytes.extend(samples.into_iter().flat_map(f32::to_le_bytes));
    bytes.extend(b"LGWV\x03\0\0\0abc\0");
    let riff_size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    let mut chunks = Vec::new();
    walk_riff_wave(&mut Cursor::new(&bytes), |id, offset, reader| {
        chunks.push((id, offset, reader.limit()));
        if &id == b"data" || &id == b"LGWV" {
            let mut payload = Vec::new();
            reader.read_to_end(&mut payload).unwrap();
            if &id == b"LGWV" {
                assert_eq!(payload, b"abc");
            } else {
                assert_eq!(
                    payload,
                    samples
                        .into_iter()
                        .flat_map(f32::to_le_bytes)
                        .collect::<Vec<_>>()
                );
            }
        }
        Ok(())
    })
    .unwrap();
    assert_eq!(
        chunks,
        [
            (*b"fmt ", 20, 16),
            (*b"fact", 44, 4),
            (*b"data", 56, 16),
            (*b"LGWV", 80, 3)
        ]
    );
    std::fs::write(&path, bytes).unwrap();
    let decoded = read_audio_f32(&path).unwrap();
    assert_eq!(decoded.samples, samples);
    assert_eq!(decoded.info.format_major(), Some("WAV"));
    assert_eq!(
        (
            decoded.info.samplerate,
            decoded.info.channels,
            decoded.info.frames
        ),
        (48000, 2, 2)
    );
}

#[test]
fn reader_needs_a_seek_after_rejecting_samples() {
    use otohane_audio::media::{audio_io::read_audio_f32_head, wave::AudioReader};
    use std::fs::File;

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("audio.wav");
    let samples = [0.25_f32, f32::NAN, -0.5];
    let mut bytes = otohane_audio::output::wav::float_wave_header(1, 48_000, 3).unwrap();
    bytes.extend(samples.into_iter().flat_map(f32::to_le_bytes));
    std::fs::write(&path, bytes).unwrap();

    let head = read_audio_f32_head(&path, 1).unwrap();
    assert_eq!(head.samples, [0.25]);
    assert_eq!(head.decoded_frames(), 1);
    assert_eq!(head.info.frames, 3);

    let mut reader = AudioReader::from_wave(File::open(&path).unwrap(), (48_000, 1, 3)).unwrap();
    let mut buffer = [0.0; 2];
    assert!(reader.read_frames(&mut buffer).is_err());
    assert!(reader.read_frames(&mut buffer).is_err());
    reader.seek_frame(2).unwrap();
    assert_eq!(reader.read_frames(&mut buffer).unwrap(), 1);
    assert_eq!(buffer[0], -0.5);
}

#[test]
fn pcm24_stream_keeps_high_bytes_interleaving_and_frame_offsets() {
    use otohane_audio::media::wave::{write_pcm24, AudioReader};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stereo.wav");
    let samples = [i32::MIN, i32::MAX, 0x100, -1, 0, -0x40000000];
    write_pcm24(&path, &samples, 48_000, 2).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(&bytes[44..50], &[0, 0, 128, 255, 255, 127]);
    let mut reader = AudioReader::open(std::fs::File::open(&path).unwrap()).unwrap();
    assert_eq!(reader.info().format, 0x010003);
    assert!(reader.read_frames(&mut [0.]).is_err());
    assert!(reader.seek_frame(4).is_err());
    let mut frame = [0.; 2];
    for i in [2, 0, 1] {
        reader.seek_frame(i).unwrap();
        assert_eq!(reader.read_frames(&mut frame).unwrap(), 1);
        let pair = &samples[2 * i as usize..][..2];
        assert_eq!(
            frame,
            [pair[0], pair[1]].map(|s| f64::from(s >> 8) / 8388608.)
        );
    }
    reader.seek_frame(3).unwrap();
    assert_eq!(reader.read_frames(&mut frame).unwrap(), 0);
    write_pcm24(&path, &[0x100], 48_000, 1).unwrap();
    assert_eq!(&std::fs::read(path).unwrap()[44..], &[1, 0, 0, 0]);
}

#[test]
fn flac_head_and_full_decode_preserve_stereo_order() {
    use otohane_audio::media::audio_io::read_audio_f32_head;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stereo.flac");
    let mut stream = b"fLaC".to_vec();
    stream.extend([
        128, 0, 0, 34, 16, 0, 16, 0, 0, 0, 0, 0, 0, 0, 11, 184, 2, 240, 0, 0, 0, 3,
    ]);
    stream.extend([0; 16]);
    stream.extend([
        255, 248, 106, 24, 0, 2, 139, 3, 0, 6, 16, 39, 255, 240, 0, 28, 0, 0, 118, 138,
    ]);
    std::fs::write(&path, stream).unwrap();
    let audio = read_audio_f32(&path).unwrap();
    assert_eq!(audio.info.format_major(), Some("FLAC"));
    assert_eq!(audio.info.frames, 3);
    assert_eq!(
        audio.samples,
        [-1., 32767. / 32768., 0., 1. / 32768., 0.5, -0.5]
    );
    assert_eq!(
        read_audio_f32_head(&path, 1).unwrap().samples,
        audio.samples[..2]
    );
}

#[cfg(unix)]
#[test]
fn foreign_containers_keep_their_exact_length() {
    let dir = tempfile::tempdir().unwrap();
    for (name, codec, major, tolerance) in [
        ("a.mp3", "libmp3lame", Some("MP3"), 0.02),
        ("a.w64", "pcm_s16le", Some("W64"), 1e-4),
        ("ulaw.wav", "pcm_mulaw", Some("WAV"), 0.02),
        ("a.aiff", "pcm_s16be", Some("AIFF"), 1e-4),
        ("a.m4a", "alac", None, 1e-4),
    ] {
        let path = dir.path().join(name);
        let status = std::process::Command::new("ffmpeg")
            .args(["-nostdin", "-v", "error", "-f", "lavfi", "-i"])
            .arg("sine=frequency=440:sample_rate=48000:duration=1.3")
            .args(["-c:a", codec])
            .arg(&path)
            .status()
            .unwrap();
        assert!(status.success(), "{name}");
        let audio = read_audio_f32(&path).unwrap();
        assert_eq!(audio.info.format_major(), major, "{name}");
        assert_eq!(audio.decoded_frames(), 62_400, "{name}");
        for (frame, sample) in audio.samples.iter().enumerate().skip(4800).take(48_000) {
            let phase = std::f32::consts::TAU * 440. * (frame % 48_000) as f32 / 48_000.;
            assert!(
                (sample - phase.sin() / 8.).abs() < tolerance,
                "{name} {frame}"
            );
        }
    }
}
