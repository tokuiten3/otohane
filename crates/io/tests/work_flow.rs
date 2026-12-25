#![cfg(test)]

#[path = "support/links.rs"]
pub mod links;
#[path = "support/wave.rs"]
pub mod wave;
mod support {
    pub use super::links::link_fixture;
    pub use super::wave::{pcm, Container};
}
#[path = "support/work_yaml.rs"]
mod work_yaml;

#[path = "work_flow/audio_roles.rs"]
mod audio_roles;
#[path = "work_flow/build_settings.rs"]
mod build_settings;
#[path = "work_flow/fixtures.rs"]
mod fixtures;
#[path = "work_flow/label_gain.rs"]
mod label_gain;
#[path = "work_flow/parallel.rs"]
mod parallel;
#[path = "work_flow/scripts.rs"]
mod scripts;
#[path = "work_flow/se_bindings.rs"]
mod se_bindings;
#[path = "work_flow/work_config.rs"]
mod work_config;

macro_rules! work_flow_tests {
    ($($module:ident => { $($test:ident),+ $(,)? }),+ $(,)?) => {
        $($(
            #[test]
            fn $test() {
                $module::$test();
            }
        )+)+
    };
}

work_flow_tests! {
    se_bindings => {
        work_script_and_se_bindings,
        se_ranges_are_checked_in_source_frames,
        continuous_cue_errors_identify_the_script_lines,
        patterns_preserve_relative_seconds_and_validate_first_layer,
        yaml_decimal_seconds_keep_precision_before_ties_even_rounding,
        asset_labels_reject_pattern_only_duration_fields,
        vocabulary_gain_fields_are_checked_when_loading_labels_and_catalog,
        empty_labels_bind_the_snapshot_without_a_catalog,
        numeric_field_names_are_valid_se_labels,
        standalone_se_event_gap_override_validates_by_mode,
    },
    work_config => {
        input_errors_are_not_guessed,
        track_number_and_existing_output_parent,
        rejects_legacy_audio_sequences_and_tuple_tracks,
        work_text_fields_require_yaml_strings,
        identifiers_and_canonically_duplicate_tracks_are_rejected,
    },
    audio_roles => {
        overrides_marker_and_measured_processed_audio,
        explicit_null_override_and_unsupported_interpretation,
        processed_is_consistent_across_tracks_after_overrides,
        explicit_delivery_mute_requires_delivery,
        audio_roles_cannot_share_same_file_or_inode,
    },
    scripts => {
        script_ids_survive_distant_changes,
        script_ignores_decorative_rules_but_keeps_performable_lines,
        editing_script_binds_the_recording_and_archives_both_inputs,
    },
    parallel => {
        unison_event_without_reference_uses_first_listed_voice,
        allow_solo_is_rejected_outside_parallel_group_and_unison,
        resolves_speaker_roles_without_suggesting_another_actors_recording,
        rejects_shared_recordings_across_resolved_speaker_roles,
        editing_parallel_controls_are_typed_and_independent_of_recording_structure,
    },
    build_settings => {
        build_only_settings_change_the_build_digest_not_the_snapshot,
        discontinuous_pause_bounds_are_build_only,
        build_settings_are_scoped_to_track_gain_adjustments,
        every_se_build_setting_is_bound_to_referencing_track,
        build_settings_guard_rejects_changes_during_preparation,
    },
    label_gain => {
        prepare_track_loads_label_gain_adjustments_and_scopes_them_to_the_selected_track,
        prepare_track_matches_normalized_script_label,
        prepare_track_accepts_continuous_label_gain,
        prepare_track_rejects_unknown_unused_and_other_track_only_label_gain,
        prepare_track_rejects_label_gain_without_se_cues,
        intake_and_final_excerpt_ignore_label_gain_usage,
        build_settings_are_scoped_to_track_label_gain,
        label_gain_equivalent_spellings_signed_zero_comments_and_key_order_preserve_build_hash,
        label_gain_changes_preserve_analysis_snapshot_and_raw_config_change_guard,
    },
}
