#![cfg(test)]

#[path = "../../plan/tests/support/edit.rs"]
mod edit_fixture;
#[path = "support/scene.rs"]
mod scene;

#[path = "observations/asr_fixture.rs"]
mod asr_fixture;
#[path = "observations/asr_replay.rs"]
mod asr_replay;
#[path = "observations/ctc.rs"]
mod ctc;
#[path = "observations/dialogue_fixture.rs"]
mod dialogue_fixture;
#[path = "observations/dialogue_pipeline.rs"]
mod dialogue_pipeline;
#[path = "observations/gaps.rs"]
mod gaps;
#[path = "observations/inside_read.rs"]
mod inside_read;
#[path = "observations/lexical_scene.rs"]
mod lexical_scene;
#[path = "observations/midline.rs"]
mod midline;
#[path = "observations/take_boundaries.rs"]
mod take_boundaries;
