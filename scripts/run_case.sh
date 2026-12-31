#!/bin/sh
set -eu

usage() {
  echo "使い方: sh scripts/run_case.sh {alignment|marker|non-asr|seam|attenuation|dialogue-gap|se|workflow|soundcraft-all}" >&2
  exit 2
}

[ "$#" -eq 1 ] || usage
root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

if [ -z "${OTOHANE_BUILD_CACHE_DIR:-}" ]; then
  cache_root=$(mktemp -d "${TMPDIR:-/tmp}/otohane-cache.XXXXXX")
  trap 'rm -rf "$cache_root"' EXIT
  export OTOHANE_BUILD_CACHE_DIR="$cache_root"
fi
trap 'exit 129' HUP
trap 'exit 130' INT
trap 'exit 143' TERM

cargo_test() {
  cargo test --locked --offline --manifest-path "$root/Cargo.toml" "$@"
}

run_matching() (
  package=$1
  target=$2
  test=$3
  shift 3
  if [ "$target" = '--lib' ]; then
    set -- --lib "$test" -- "$@"
  else
    set -- --test "$target" "$test" -- "$@"
  fi
  listed=$(cargo_test -p "$package" "$@" --list)
  if ! printf '%s\n' "$listed" | grep -q ': test$'; then
    echo "テストが見つかりません: $package $target $test" >&2
    exit 1
  fi
  cargo_test -p "$package" "$@" --nocapture
)

run() {
  run_matching "$@" --exact
}

require_soundcraft() {
  if [ ! -x "${SOUNDCRAFT_TEST_BINARY:-}" ]; then
    echo "SOUNDCRAFT_TEST_BINARY に headless SoundCraft CLI の実行ファイルを指定してください。" >&2
    exit 2
  fi
}

soundcraft() {
  require_soundcraft
  run "$@" --ignored --test-threads=1
}

case "$1" in
  alignment)
    run otohane-perception observations ctc::native_alignment_preserves_emission_coordinates_across_acquisitions
    run otohane-plan restart restart_split_uses_the_same_ctc_and_acoustic_bounds_for_all_acquisitions
    ;;
  marker)
    run otohane-cli pass analysis::verified_wav_analysis_derives_envelope_and_stereo_marker_pulses
    run otohane-plan observation marker_absence_is_unrequested_and_present_pulses_are_evidence_not_cuts
    ;;
  non-asr)
    run otohane-plan gap_discovery a_long_gap_stays_eligible_when_breath_splits_it_into_short_parts
    run otohane-plan gap_discovery normal_breaths_and_exactly_five_seconds_do_not_create_groups
    ;;
  seam)
    soundcraft otohane-render session_projection cutcheck::cutcheck_finds_a_real_click_at_the_rendered_ir_join
    run otohane-plan cal10 confirmed_clean_and_protection_choose_exact_lengths_without_moving_the_bodies
    ;;
  attenuation)
    soundcraft otohane-render session_projection prepared_work::prepared_work_and_file_edit_reach_the_render_and_pcm_qc
    ;;
  dialogue-gap)
    run otohane-render dialogue_qc twelve_second_gap_uses_vocal_coverage_and_real_quiet_windows
    ;;
  se)
    soundcraft otohane-render session_projection se_projection::finite_effects_reach_soundcraft_and_verify_against_the_ir
    ;;
  workflow)
    soundcraft otohane-cli pass workflow::synthetic_recorded_work_completes_one_workflow_pass
    ;;
  soundcraft-all)
    require_soundcraft
    run_matching otohane-cli pass "" --ignored --test-threads=1
    run_matching otohane-cli --lib 'pass::work_gain::pause_bounds_soundcraft::' --ignored --test-threads=1
    run_matching otohane-render session_projection "" --ignored --test-threads=1
    soundcraft otohane-render --lib soundcraft::native::render::isolated_se::tests::separate_speaker_stems_sum_to_the_voice_bus_with_only_active_regions
    soundcraft otohane-render --lib soundcraft::native::render::isolated_se::tests::soundcraft_producer_isolates_loop_regions_and_all_fade_segments
    ;;
  *) usage ;;
esac
