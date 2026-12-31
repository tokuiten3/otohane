#![deny(unsafe_code)]

#[cfg(test)]
extern crate self as otohane_render;

mod measurement;
pub use measurement::RenderedVoice;
#[cfg(test)]
#[path = "../tests/qc_support/mod.rs"]
pub mod qc_support;
pub mod readings;
pub mod types;
pub use otohane_foundation::{Error, Result};
pub use types::*;

pub mod build_cache;
pub mod build_timing;
pub mod cutcheck;
pub mod dialogue_qc;
pub mod gain;
mod gap_qc;
mod join_qc;
mod onset_qc;
pub mod physical_qc;
pub mod program;
pub mod seam_qc;
pub mod soundcraft;
pub mod voice_build;
mod voice_identity;
pub mod voice_lanes;

pub mod projection;

pub(crate) fn invalid(reason: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, reason.to_string())
}
