# Changelog

All notable changes to this project are documented in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- Offline WAV inspection, comparison, trimming and loop checks, per-cue SE briefs, isolated draft imports and agent instructions for optional Sound generation.

### Fixed

- `se audition` now finds library assets when a label is named `labels` or a gain is non-finite.
- `se resolve` no longer overwrites a file created concurrently after the output check.
- Reject inline switch values such as `--draft=--final-asr` and `--mp4=--json` instead of interpreting them as additional flags.
- Reject mix pack sections that round to zero frames instead of writing empty audio files.
- Use the sealed final ASR provider identity when checking a published build without live credentials.
- Classify performed dialogue such as laughter as performance or reading in acceptance findings.
- Apply SE gain and pan overrides to the intended cue in and after parallel or unison dialogue.
- Report the same unclosed SE stream on every run when several streams start on the same line.

## [0.2.0] - 2026-12-27

### Added

- **Unified machine configuration (`$OTOHANE_HOME/config.toml`, `otohane.machine.v1`).** Centralizes tool paths (`ffmpeg`, `soundcraft`, `default_se_library`) and ASR provider routing (`openai`, `gemini`, `openai-compatible`).
- **Environment diagnostics and work bootstrapping.** Added `otohane doctor` (capability checks for `align`, `edit`, and `render`) and `otohane init [--work-id ID] [--preset ...] [--example]` (auto-detects `script/` and `recording/` or generates a runnable self-contained sample without overwriting existing `otohane.yaml` or `decisions/`).
- **Explicit runtime installation flags.** `otohane install` downloads `model.onnx` and `model-manifest.json` from the pinned `tokuiten3/otohane` `runtime-beatrice-v4` release (Apache-2.0) and CPU ONNX Runtime v1.26.0 (MIT) directly from the official `microsoft/onnxruntime` `v1.26.0` GitHub Release with SHA-256 verification for every artifact, and also accepts `--onnx-dir DIR` and `--ort-lib FILE` for offline installation.
- **Four-layer configuration with provenance and schema generation.** Added `otohane.work.v1` (`otohane.yaml`), single-level external profiles (`otohane.profile.v1` via `extends:`), four engine-wired presets (`default`, `narration`, `dialogue`, `asmr`), and `otohane config {schema --kind work|profile|machine|se-library|se-labels, show, explain, validate}`.
- **Four-stage hash separation and structured `decisions/<track>.json` (`otohane.decisions.v1`).** Separates `ledger` (`edit_hash`), `se_overrides` (`build_hash`), `script_bindings` (`analysis_hash` / `edit_hash`), and `accepted_findings` / `heard_lines` (excluded from `build_hash`, preventing approval-triggered build invalidation loops).
- **N=1 independent track publication.** Setting `editing.voice.target_lufs` freezes `<output>/.otohane/gain-reference.json` (`otohane.gain-reference.v1`) on first track publication and stops with `gain_reference_unreachable` if a subsequent track would exceed `-1.0 dBFS` rather than silently attenuating.
- **Progressive SE library ecosystem.** Added `otohane.se-library.v1`, `otohane.se-labels.v1` (supporting Level 1 direct WAV `path:` bindings and Level 2 library `asset:`/`patterns:` bindings resolved from library `sounds` via `otohane se resolve`), and `otohane se {index, check, resolve, audition}` with `gain_reference_lufs` precedence, `review_state` (`unheard`/`heard`/`rejected`) warnings and `unheard` reporting in `se check` / `se resolve` alongside build-time SE audition gating via `se audition` + `check --require-se-audition`, and `object`/`target`/`site` conflict detection.
- **Unified Japanese `.txt` script parser and inspection.** Added `otohane script inspect <FILE> [--work WORK | --cast JSON] --json` (`otohane.script-inspect.v1`) and `otohane.script.v1`, supporting `cast`-driven U2/U2M mode selection, discrete Japanese spatial notation `【位置・距離(・発声)(・重複可)】`, parallel/overlay/bed/unison/simultaneous structures, ruby, `[SE: ...]{id=xxx}` placement anchors separate from `#stream` continuous streams, post-recording dialogue fingerprint protection, and stable ID rebinding (`script_rebind_required`).
- **Post-mix ASR coverage in `reconcile`.** `otohane reconcile --post-mix-asr FILE` validates full-frame post-mix ASR coverage against `mix.wav` and reports gaps in `post_mix_asr.uncovered_ranges`.
- **Unified multi-speaker `map` and `propose`.** `propose` auto-discovers `<DIR>/<speaker>/map.json` when given a directory and emits a unified `otohane.edit.v4` keeping unadopted lines as `unreviewed`.

### Changed

- **Breaking:** Machine settings moved from `$OTOHANE_HOME/machine.json` and `perception.json` to `$OTOHANE_HOME/config.toml` (`schema = "otohane.machine.v1"`). `when_unavailable` defaults to `"fail"`, and `"next"` applies only to transient network, 5xx, and 429 failures. Gemini entries call the REST API, require `api_key_file`, and support `thinking_level` (`minimal`, `low`, `medium`, `high`).
- **Breaking:** `otohane.yaml` now requires `schema: otohane.work.v1` with strict unknown-field rejection. Fields were normalized: `track` → `id`, `discontinuous_pause_s` → `editing.pause`, `continuous_se_onset` → `editing.se.continuous_onset`, `se_labels` → `se.labels`, `gemini_prompt` → `analysis.asr_prompt`, `speakers` → `cast`, `vocabulary_gain_db` / `vocabulary_reference_lufs` → `gain_db` + `gain_reference_lufs`, and per-placement SE gain adjustments moved to `decisions/<track>.json` `se_overrides`.
- **Breaking:** Final rendered-voice ASR during `build` moved from `OTOHANE_FINAL_ASR=on` to the explicit CLI flag `build --final-asr`.
- **Breaking:** `audition-se` moved to `otohane se audition` and no longer guesses builds by modification time.
- **Breaking:** `attest --out` and `reconcile --out` publish exclusively and reject paths that match any input (including `--merge-cache`). Rerunning with identical output succeeds. `reconcile` exits with code `2` until `complete` is `true`.
- Built-in presets and defaults are embedded directly in the binary; no default files are unpacked into `/tmp/otohane/defaults/` or `$OTOHANE_HOME/config/`.
- Standard workspace path conventions (`<output>/tracks/<track>/{analysis,map,edit.proposed.json,drops,draft,builds,mix,qc}` and `<output>/.otohane/`) are resolved automatically when optional path flags are omitted.
- `align` and `pack --mp4` enforce a timeout on FFmpeg and `ffprobe`.

### Removed

- **Breaking:** Removed `otohane verify` (post-mix ASR coverage moved to `reconcile --post-mix-asr`; drop review runs via `pack drop` / `attest` / `check` / `build`).
- **Breaking:** Removed `otohane config init` (replaced by `otohane init`), `otohane audition-se` (replaced by `otohane se audition`), and `otohane attest migrate-v1`.
- **Breaking:** Removed legacy flags (`--profile`, `--intake`, `--lane-draft`), legacy presets (`podcast`, `vocal`), legacy configuration files (`machine.json`, `perception.json`, `editing-profile.v1.json`, `profile.schema.json`, `$OTOHANE_HOME/config/vocabulary.toml`), legacy `otohane.yaml` fields (`se_interpretation`, `editing_profile`, `project_profile`, `vocabulary`, `nonverbal_rules`, `se_category_labels`, `spans_performed_sound`, `nonverbal.categories`), and legacy environment variables (`OTOHANE_FINAL_ASR`, `OTOHANE_PERCEPTION_CONFIG`, `OTOHANE_ALIGNMENT_RUNTIME`, `OTOHANE_GEMINI_PROMPT_FILE`).
- Removed the Gemini API CLI transcription route and release-build test environment hooks.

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
- Sustained voice beds (`bed_start` and `bed_stop`) in multi-speaker script timelines.
- Draft builds (`build --draft`) that never replace or promote to a published build.
- Support for macOS on Apple silicon, Linux (glibc) on x86_64 and aarch64, and Windows x64.
- `otohane install` reports all missing prerequisites before the first download, resumes from verified downloads, and lists any remaining transcription setup on completion.
- Local phoneme CTC alignment with `prj-beatrice/japanese-hubert-base-phoneme-ctc-v4` via ONNX Runtime and embedded `jpreprocess`.
- SHA-256 verification of user-supplied ONNX models and ONNX Runtime libraries during `otohane install` before activation. No Python interpreter, PyTorch, or inference service runs during audio commands.
- Deterministic offline listening workflow (`propose`, `pack drop`, `pack mix`, `attest`, and `reconcile`) that emits context-padded drop reels and overlapping mix sections, verifies external execution logs (waveform NCC, full coverage, and `compaction == 0`) or `--owner-confirm`, and reconciles findings against build reports and SE placements without spawning external AI CLIs or Node.js.
- Defensive publication in [docs/architecture.md](docs/architecture.md) documenting the edit ledger, judgment binding, gain-aware verification, CTC realignment, and onset recovery.
- `MIT OR Apache-2.0` licensing, DCO 1.1, [THIRD_PARTY.md](THIRD_PARTY.md), and CI checks for licenses and public hygiene.

FFmpeg is resolved externally from `OTOHANE_FFMPEG`, `$OTOHANE_HOME/config.toml` (`[paths].ffmpeg`), then `PATH`. No FFmpeg binary is bundled.
