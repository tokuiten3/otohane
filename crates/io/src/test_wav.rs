use std::path::Path;

pub(crate) fn write_constant(path: &Path, frames: usize, level: i32) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    let samples = vec![level; frames];
    otohane_audio::media::wave::write_pcm24(path, &samples, 48_000, 1).unwrap();
}
