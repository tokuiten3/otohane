# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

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
