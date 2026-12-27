#![forbid(unsafe_code)]

#[path = "ctc.rs"]
mod ctc_kernel;
pub mod ctc {
    pub use crate::ctc_boundary::ctc_forced_align;
    pub use crate::ctc_kernel::{torch_mean_ranges, AlignJob, Aligned, WindowOutcome};
}
mod ctc_boundary;
pub mod dialogue_gap;
pub mod excerpt;
pub mod fade;
pub mod loop_seam;
pub mod loudness;
pub mod marker;
pub mod ncc;
pub mod numeric;
pub mod onset;
pub mod resample;
pub mod seam_level;
pub mod silence;
pub mod spectrum;
pub mod synchronization;
pub mod true_peak;
