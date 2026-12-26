# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Changed

- **Breaking:** Transcription requires a provider registered in `perception.json`. `when_unavailable` now defaults to `"fail"`, and `"next"` applies only to transient network, 5xx, and 429 failures.
- **Breaking:** Gemini entries call the REST API and require `api_key_file`. `asr_model` accepts any valid model name, and `thinking_level` applies to Gemini 3 and later.
- **Breaking:** `attest --out` and `reconcile --out` publish exclusively and reject paths that match an input, including `--merge-cache`. Rerunning with identical output succeeds.
- **Breaking:** `reconcile` exits with code `2` until `complete` is `true`, and unreadable SE evidence keeps it incomplete.
- `OTOHANE_CTC_ONNX_DIR` and `ORT_DYLIB_PATH` select files for `otohane install`; other commands use the registered runtime.
- An explicit `OTOHANE_SOUNDCRAFT_BINARY` is always the binary used by `build` and `mix`.
- `verify` blocks multi-speaker builds whose dropped clips are unmeasured.
- `align` and `pack --mp4` stop FFmpeg and `ffprobe` after a time limit.

### Removed

- The Gemini API CLI transcription route and `OTOHANE_GEMINI_PROMPT_FILE` (set `gemini_prompt` in `otohane.profile.toml`).
- `attest migrate-v1`. Recreate `otohane.drop-heard.v1` records with `pack drop` and `attest`.
- Recording and timing environment variables for tests from release builds.

### Fixed

- `mix` accepts negative values such as `--max-lufs -14`.
- `align` escapes WebVTT markup and skips decorative symbols in scripts.
- Windows reads API key files with CRLF line endings or a UTF-8 byte order mark.

### Security

- Temporary directories, listening receipts, and build caches are private to the current user, and publication staging and build caches reject symlinked directories.
- Download errors omit URL credentials and query strings.

## [0.1.1] - 2026-12-26

### Added

- Release archives include both READMEs and the `skills/otohane` agent instructions.
- `pack asr` exports offline transcription windows, and `analyze --asr-transcript` validates the response and aligns it locally (`a44629e`).
- `pack asr --mp4` adds MP4 delivery, standalone `--audio WAV` packing, and `--asr-transcript` support for `transcript` and `excerpt --from final`. `attest --log` also verifies Antigravity media hashes and delivery evidence (`759fbfc`).

## [0.1.0] - 2026-12-25

### Added

- Rust CLI and workspace (`crates/`) for Japanese script-to-audio alignment, rough editing, verification, and headless mixing through an externally installed SoundCraft.
- Transcription through the OpenAI and Gemini APIs by default, or through any OpenAI-compatible endpoint (`base_url`, model, and optional API key). `otohane` does not download a transcription model or start a transcription server.
- `otohane align` for local forced alignment of finished audio against a Japanese script, with JSON and optional WebVTT output.
- Sustained voice beds (`bed_start` and `bed_stop`) in `voice.script.v1` timelines.
- Draft builds (`build --draft`) that never replace or promote to a published build.
- Support for macOS on Apple silicon, Linux (glibc) on x86_64 and aarch64, and Windows x64.
- `otohane install` reports all missing prerequisites before the first download, resumes from verified downloads, and lists any remaining transcription setup on completion.
- Local phoneme CTC alignment with `prj-beatrice/japanese-hubert-base-phoneme-ctc-v4` via ONNX Runtime and embedded `jpreprocess`.
- SHA-256 verification of user-supplied ONNX models and ONNX Runtime libraries during `otohane install` before activation. No Python interpreter, PyTorch, or inference service runs during audio commands.
- Deterministic offline listening workflow (`propose`, `pack drop`, `pack mix`, `attest`, and `reconcile`) that emits context-padded drop reels and overlapping mix sections, verifies external execution logs (waveform NCC, full coverage, and `compaction == 0`) or `--owner-confirm`, and reconciles findings against build reports and SE placements without spawning external AI CLIs or Node.js.
- Defensive publication in [docs/architecture.md](docs/architecture.md) documenting the edit ledger, judgment binding, gain-aware verification, CTC realignment, and onset recovery.
- `MIT OR Apache-2.0` licensing, DCO 1.1, [THIRD_PARTY.md](THIRD_PARTY.md), and CI checks for licenses and public hygiene.

FFmpeg is resolved externally from `OTOHANE_FFMPEG`, then `PATH`. No FFmpeg binary is bundled.
