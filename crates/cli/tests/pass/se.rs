use super::support::integration_tests;

#[path = "se/anchors.rs"]
mod anchors;
#[path = "se/build_settings.rs"]
mod build_settings;
#[path = "se/compiled_script.rs"]
mod compiled_script;
#[path = "se/continuous.rs"]
mod continuous;
#[path = "se/fixtures.rs"]
mod fixtures;
#[path = "se/label_gain.rs"]
mod label_gain;
#[path = "se/spacing.rs"]
mod spacing;
#[path = "se/track_gain.rs"]
mod track_gain;

pub(super) use fixtures::{se_fixture_with_labels, se_prepared, SE_LABELS};

integration_tests! {
    anchors => {
        generated_se_boundaries_preserve_voice_and_performance_geometry,
        #[ignore = "requires the real SoundCraft CLI"]
        selected_se_anchors_reach_both_outputs_and_review_check,
        cli_check_rejects_reversed_continuous_se_and_identifies_deleted_se_point,
    },
    track_gain => {
        cli_check_rejects_invalid_label_gain,
        #[ignore = "requires the real renderer"]
        multi_track_status_and_check_compare_published_se_levels,
        #[ignore = "requires the real renderer"]
        unrelated_track_gain_and_comments_keep_the_other_track_build,
        #[ignore = "requires the real renderer"]
        multi_track_label_gain_rebuilds_only_changed_track,
        #[ignore = "requires the real SoundCraft CLI"]
        cli_build_stops_on_unknown_label_gain,
    },
    label_gain => {
        #[ignore = "requires the real SoundCraft CLI"]
        label_gain_matches_equivalent_individual_adjustments,
        #[ignore = "requires the real SoundCraft CLI"]
        label_gain_applies_to_continuous_se,
        #[ignore = "requires the real SoundCraft CLI"]
        vocabulary_gain_matches_manual_soundcraft_build_and_published_audition,
    },
    continuous => {
        #[ignore = "requires the real SoundCraft CLI"]
        continuous_switch_fades_reach_the_render_and_verify_pack,
    },
    build_settings => {
        #[ignore = "requires the real SoundCraft CLI"]
        build_only_settings_reuse_analysis_but_rebuild_and_stale_the_previous_build,
    },
    spacing => {
        #[ignore = "requires the real SoundCraft CLI"]
        after_se_gap_requires_a_safe_boundary_and_renders_both_one_sided_fades,
        #[ignore = "requires the real SoundCraft CLI"]
        post_gap_requires_verified_following_but_not_for_terminal_cue,
    },
    compiled_script => {
        #[ignore = "requires the real SoundCraft CLI"]
        compiled_script_places_simultaneous_se_and_bakes_the_session_media,
    },
}
