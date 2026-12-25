#![forbid(unsafe_code)]

pub mod analysis;
pub mod audio;
pub mod build_artifacts;
pub mod edit_v3;
pub mod edit_v4;
pub mod envelope_levels;
pub mod excerpt;
pub mod filesystem;
pub mod observation_cache;
pub mod observations;
pub mod script;
pub mod se;
pub mod se_rate;
pub mod se_recipe_length;
pub mod se_vocabulary;
pub mod snapshot;
pub mod timeline;
pub mod timeline_v3;
pub mod work;

use otohane_audio::media::riff;
mod settings_hash;
mod yaml;

fn invalid(reason: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_string())
}
