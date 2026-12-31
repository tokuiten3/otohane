#![cfg(test)]

#[path = "../src/voice_lanes/test_wave.rs"]
mod test_wave;

#[path = "session_projection/cutcheck.rs"]
mod cutcheck;
#[path = "session_projection/fixtures.rs"]
mod fixtures;
#[path = "session_projection/prepared_work.rs"]
mod prepared_work;
#[path = "session_projection/render_cache.rs"]
mod render_cache;
#[path = "session_projection/se_projection.rs"]
mod se_projection;
#[path = "session_projection/se_qc.rs"]
mod se_qc;
#[path = "session_projection/voice_projection.rs"]
mod voice_projection;
