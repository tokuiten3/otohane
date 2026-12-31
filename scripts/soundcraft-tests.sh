#!/bin/sh
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
export CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-$root/target}"

if [ ! -x "${SOUNDCRAFT_TEST_BINARY:-}" ]; then
  echo "SOUNDCRAFT_TEST_BINARY に headless SoundCraft CLI の実行ファイルを指定してください。" >&2
  exit 2
fi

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

run() {
  listed=$(cargo_test "$@" -- --ignored --list)
  if ! printf '%s\n' "$listed" | grep -q ': test$'; then
    echo "テストが見つかりません: $*" >&2
    exit 1
  fi
  cargo_test "$@" -- --ignored --test-threads=1 --nocapture
}

run -p otohane-cli --test pass
run -p otohane-cli --lib
run -p otohane-render --test session_projection
run -p otohane-render --lib
