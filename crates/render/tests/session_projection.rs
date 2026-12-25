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

macro_rules! projection_tests {
    ($($(#[$attr:meta])* $module:ident::$test:ident;)*) => {
        $(
            #[test]
            $(#[$attr])*
            fn $test() {
                $module::$test();
            }
        )*
    };
}

projection_tests! {
    #[ignore = "requires the real renderer"]
    se_qc::rendered_se_qc_detects_local_oversize_silent_crops_and_quiet_switches;
    #[ignore = "requires the real headless SoundCraft CLI"]
    se_projection::finite_effects_reach_soundcraft_and_verify_against_the_ir;
    #[ignore = "requires the real headless SoundCraft CLI"]
    voice_projection::soundcraft_renders_the_same_ir_with_the_edit_lane_only;
    #[ignore = "requires the real headless SoundCraft CLI"]
    prepared_work::prepared_work_and_file_edit_reach_the_render_and_pcm_qc;
    #[ignore = "requires the real headless SoundCraft CLI"]
    prepared_work::processed_render_measures_onsets_against_original_edit_audio;
    #[ignore = "requires the real headless SoundCraft CLI"]
    cutcheck::cutcheck_finds_a_real_click_at_the_rendered_ir_join;
    #[ignore = "requires the real headless SoundCraft CLI"]
    render_cache::soundcraft_se_gain_only_rebuild_reuses_voice_and_matches_cold_build;
}
