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
pub mod snapshot;
pub mod timeline;
pub mod timeline_v3;
pub mod work;
pub mod yaml;

mod settings_hash;
#[cfg(test)]
mod test_wav;

fn invalid(reason: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_string())
}

fn parse_id(value: impl Into<String>) -> std::io::Result<otohane_plan::decisions::Id> {
    otohane_plan::decisions::Id::parse(value.into()).map_err(invalid)
}
