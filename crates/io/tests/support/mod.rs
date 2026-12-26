mod links;
#[expect(
    dead_code,
    reason = "Tests use different subsets of shared WAV fixtures"
)]
mod wave;

pub use links::link_fixture;
pub use wave::{pcm, write_pcm24, Container};
