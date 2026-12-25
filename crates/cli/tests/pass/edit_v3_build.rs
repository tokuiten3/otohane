use super::support::integration_tests;

#[path = "edit_v3_build/drop_listen.rs"]
mod drop_listen;
#[path = "edit_v3_build/edit_checks.rs"]
mod edit_checks;
#[path = "edit_v3_build/fixtures.rs"]
mod fixtures;
#[path = "edit_v3_build/multi_track.rs"]
mod multi_track;
#[path = "edit_v3_build/publication.rs"]
mod publication;
#[path = "edit_v3_build/rendering.rs"]
mod rendering;

integration_tests! {
    edit_checks => {
        edit_v3_help_matches_map_requirements,
        rendered_asr_opt_in_without_an_installed_server_stops_the_build,
        check_warns_about_unconfigured_marker_audio,
        retake_validation_requires_grounded_speech,
        edit_check_reports_a_short_unattributed_island_without_blocking,
        edit_check_enforces_catalog_and_ledger_evidence,
        edit_check_rejects_ungrounded_lines_mints_and_heard_and_reports_omissions,
        heard_lines_verify_listening_and_check_clip_intersection,
    },
    drop_listen => {
        check_blocks_non_lexical_wait_and_reports_the_shifted_oneshot_anchor,
        soft_unbound_audio_needs_heard_and_near_floor_activity_is_not_auto_wait,
        range_keyed_facts_and_unique_performance_gate,
        log_verified_facts_are_trusted_only_with_their_receipts,
        #[ignore = "requires the real headless SoundCraft CLI"]
        a_build_from_receipted_facts_stays_verifiable,
        merged_facts_keep_the_log_that_proved_each_range,
        a_pack_cannot_declare_away_part_of_its_audio,
        a_later_report_never_loses_the_evidence_it_replaces,
        legacy_drop_answers_migrate_once_with_their_sessions,
    },
    publication => {
        #[ignore = "requires the real headless SoundCraft CLI"]
        copied_build_verifies_with_external_publication_references,
        #[ignore = "requires the real headless SoundCraft CLI"]
        accepted_se_levels_survive_work_relocation,
        #[ignore = "requires the real headless SoundCraft CLI"]
        published_qc_verifies_across_executables_and_preserves_the_original_seal,
        #[ignore = "requires the real headless SoundCraft CLI"]
        rebuild_restores_missing_report_from_another_executable,
        #[ignore = "requires the real headless SoundCraft CLI"]
        stale_published_checks_allow_rebuild_with_current_findings_accepted,
        #[ignore = "requires an attested release binary and the real SoundCraft CLI"]
        installed_release_reuses_qc_but_a_different_binary_remeasures,
    },
    multi_track => {
        #[ignore = "requires the real headless SoundCraft CLI"]
        multi_track_runner_reuses_checks_and_updates_all_approvals_atomically,
    },
    rendering => {
        #[ignore = "requires the real headless SoundCraft CLI"]
        ordinary_mono_voice_passes_input_check_and_renders_a_stereo_mix,
        #[ignore = "requires the real headless SoundCraft CLI"]
        draft_build_replaces_only_the_working_mix,
        #[ignore = "requires the real headless SoundCraft CLI"]
        edit_build_publishes_reordered_voice_and_boundary_anchored_se,
        #[ignore = "requires the real headless SoundCraft CLI"]
        edit_v3_build_and_verify_use_the_adopted_retake,
        #[ignore = "requires the real headless audio engine"]
        reviewed_noise_next_to_performance_builds_and_requires_listening_after_gain,
        #[ignore = "requires the real headless audio engine"]
        edit_v3_build_and_verify_accept_pause_trimming_and_wait_borrowing,
        #[ignore = "requires the real headless SoundCraft CLI"]
        edit_build_cannot_accept_true_peak_stop,
        #[ignore = "requires the real headless SoundCraft CLI"]
        edit_ledger_distinguishes_time_deletion_mute_and_attenuation,
    },
}
