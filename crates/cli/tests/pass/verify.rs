use super::support::integration_tests;

#[path = "verify/dropped_source.rs"]
mod dropped_source;
#[path = "verify/fixtures.rs"]
mod fixtures;
#[path = "verify/pack.rs"]
mod pack;
#[path = "verify/performance_attribution.rs"]
mod performance_attribution;
#[path = "verify/script_evidence.rs"]
mod script_evidence;

integration_tests! {
    pack => {
        verification_pack_extracts_every_event_and_overlapping_sections_from_mix,
        verification_requires_one_current_structured_verdict_for_every_clip,
        verification_requires_complete_build_even_with_passing_answers_and_asr,
    },
    script_evidence => {
        verification_checks_bound_post_mix_asr_and_sealed_script_duplicates,
        verification_blocks_confirmed_short_seam_repeats_but_only_warns_on_candidates,
        verification_detects_short_seam_repeats_from_post_mix_asr_and_merges_them,
        verification_upgrades_a_build_candidate_and_keeps_both_evidences,
        verification_does_not_repeat_a_short_repeat_inside_a_long_duplicate,
        verification_blocks_asr_coverage_gaps_and_empty_dialogue_transcripts,
        verification_normalizes_script_and_detects_unambiguous_cues_inside_clauses,
    },
    dropped_source => {
        verification_publishes_dropped_source_and_reuses_existing_answers,
        verification_blocks_gain_audible_silence_claim_next_to_performance_and_oneshot,
        verification_requires_audible_drop_verdict_from_a_supplied_ledger,
        verification_requires_explicit_verdicts_for_non_quiet_wait_and_noise_drops,
        verification_keeps_the_floor_check_when_the_track_contains_digital_silence,
        verification_exposes_audible_and_performance_drops_missing_heard,
        verification_rejects_replaced_source_even_with_heard_for_every_drop,
        verification_accepts_only_the_kind_of_proof_the_build_recorded,
    },
    performance_attribution => {
        verification_surfaces_ledger_performance_attribution_and_marker_warning,
    },
}
