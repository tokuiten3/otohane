# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.1.0] - 2026-12-25

### Added
- Rust CLI/workspace (`crates/`) for Japanese script-to-audio alignment, rough editing, verification, and headless mixing through an externally installed SoundCraft.
- Transcription through the OpenAI and Gemini APIs by default, or through any OpenAI-compatible endpoint (`base_url`, model, and optional API key). otohane does not download a transcription model or start a transcription server.
- `otohane align`: local forced alignment of finished audio against a Japanese script, with JSON and optional WebVTT output.
- Sustained voice beds (`bed_start` / `bed_stop`) in `voice.script.v1` timelines.
- Draft builds (`build --draft`) that never replace or promote to a published build.
- macOS on Apple silicon, Linux (glibc) on x86_64 and aarch64, and Windows x64.
- `otohane install` reports every missing prerequisite before the first download, resumes from verified downloads, and names the remaining transcription setup when it finishes.
- Phoneme CTC alignment on the local machine with `prj-beatrice/japanese-hubert-base-phoneme-ctc-v4` via ONNX Runtime and embedded `jpreprocess`.
- `otohane install` verifies a user-supplied ONNX model and ONNX Runtime library by SHA-256 before switching to them. No Python interpreter, PyTorch or inference service runs during audio commands.
- Deterministic offline listening workflow (`propose`, `pack drop`, `pack mix`, `attest`, `reconcile`): emits context-padded drop reels and overlapping mix sections, independently verifies external execution logs (waveform NCC, full coverage, `compaction == 0`) or `--owner-confirm`, and reconciles findings against build reports and SE placements without spawning external AI CLIs or Node.js.
- [docs/architecture.md](docs/architecture.md): published description of the edit ledger, judgment binding, gain-aware verification, CTC realignment, and onset recovery.
- `MIT OR Apache-2.0` licensing, DCO 1.1, [THIRD_PARTY.md](THIRD_PARTY.md), and CI checks for licenses and public hygiene.

FFmpeg is an external program resolved from `OTOHANE_FFMPEG`, then `PATH`; no binary is bundled.
