use super::support::integration_tests;

#[path = "observations/coverage.rs"]
mod coverage;
#[path = "observations/fixtures.rs"]
mod fixtures;
#[path = "observations/machine_routes.rs"]
mod machine_routes;
#[path = "observations/replay.rs"]
mod replay;
#[path = "observations/tail_pickups.rs"]
mod tail_pickups;

integration_tests! {
    replay => {
        public_replay_links_local_ctc_marker_protection_and_take_groups,
        #[ignore = "requires the real SoundCraft CLI"]
        retained_ctc_kana_cue_reaches_probe_and_build,
    },
    machine_routes => {
        public_machine_observations_bind_local_and_replay,
        installed_cloud_asr_replays_and_switches_only_on_terminal_provider_failure,
    },
    coverage => {
        unbound_verified_speech_can_be_kept_or_deleted_from_the_ir,
        coverage_checks_unbound_readings_with_replayed_ctc,
        coverage_checks_between_neighboring_retakes,
        coarse_unverified_script_words_are_not_gap_candidates,
        neighboring_script_suffix_with_matching_reading_is_not_a_gap_candidate,
    },
    tail_pickups => {
        public_replay_places_selected_tail_pickups_at_body_positions,
    },
}
