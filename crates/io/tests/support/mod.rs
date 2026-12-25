mod links;
#[expect(
    dead_code,
    reason = "共用の WAV fixture のうち CLI が使う部分はテストごとに異なる"
)]
mod wave;

pub use links::link_fixture;
pub use wave::{pcm, write_pcm24, Container};
