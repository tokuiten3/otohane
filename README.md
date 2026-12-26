# otohane

Audio analysis, Japanese script-to-audio alignment, rough editing, verification, and headless DAW CLI/JSON hub.

`otohane` is a standalone Rust CLI. It uses OpenAI, Gemini or OpenAI-compatible ASR, short-lived CPU ONNX Runtime workers for Beatrice v4 FP32 phoneme CTC and embedded jpreprocess Japanese readings. No Python interpreter, PyTorch or local inference service runs during audio commands.

Command help, diagnostics and several documents are in Japanese; JSON keys and status codes are in English.

## Features

- **Script-to-audio alignment & cutcheck**: aligns Japanese scripts against recorded takes using cloud or OpenAI-compatible ASR + local phoneme CTC + boundary checks.
- **Local forced alignment for subtitles (`otohane align`)**: aligns a Japanese script directly against finished audio using only local Beatrice v4 ONNX CTC + embedded jpreprocess (no cloud ASR required), emitting per-line and per-sentence-unit timestamps (`alignment.json`, optional `--vtt` WebVTT) ready for downstream subtitle translation.
- **Deterministic rough editing & verification**: separates edit plans (`edit.json`), build outputs, physical audio QC (loudness, seams, local voice-vs-SE balance), and verification receipts.
- **Headless rendering & mixing**: drives an externally installed SoundCraft via `otohane build` and `otohane mix`.
- **Speaker-aware editing**: `audio` uses `otohane.edit.v3`; `voices` uses v4 for one or more speakers. `build --draft` produces an audition, not a publishable build.
- **Deterministic listening packs, attestation & reconciliation (`pack` / `attest` / `reconcile` / `propose`)**: `otohane` never spawns external AI CLIs or Node.js. `propose` drafts a coalesced edit ledger selecting each verified line's last complete take (keeping CTC coordinates as annotations and setting `replaced_by` on retakes) and leaves partial or out-of-order readings for you; `pack drop` / `pack mix` emit context-padded reels and overlapping sections (with `--diff-from` support and range-keyed caching); `attest` independently verifies execution logs (full-rate waveform or media hash and delivery checks, 100% coverage, `compaction == 0`, and the log's own final answer) or `--owner-confirm`, and stores receipts that `check` / `build` re-verify; `reconcile` joins findings with `build-report.json`, `se-placements.json`, and `timeline.json`.
- **Bring your own assets**: recordings, sound-effect libraries, and profiles remain user-managed outside this repository.

## Requirements

| Need | For |
| --- | --- |
| macOS 14+ (arm64), Linux glibc 2.28+ (x86_64 or aarch64), or Windows x64 | `otohane install`, and therefore phoneme alignment and everything built on it (`analyze`, `build`, `verify`, …). Alignment runs on the CPU. |
| 512 MiB free minimum; allow extra space for downloads | `otohane install` (alignment runtime and phoneme CTC) |
| git and a C compiler (macOS: `xcode-select --install`; Debian/Ubuntu: `git build-essential`) | building the CLI |
| Rust through [rustup](https://rustup.rs/); [rust-toolchain.toml](rust-toolchain.toml) selects the version | building the CLI |
| [FFmpeg](https://ffmpeg.org/) | all audio commands; resolved from `OTOHANE_FFMPEG`, then `PATH`. |
| An OpenAI or Gemini API key, or an OpenAI-compatible transcription server | speech recognition ([setup](docs/perception-cloud.md)) |
| [SoundCraft](https://github.com/storytold/soundcraft) | `otohane build` and `otohane mix`; analysis works without it. `soundcraft-cli` is resolved from `OTOHANE_SOUNDCRAFT_BINARY`, then `PATH`. Plug-in state, external side-chains, bounce tails and the insert cache need a SoundCraft build that has them; otohane asks the binary and stops with the missing feature's name |

End-to-end runs have been validated on macOS arm64, Linux x86_64 and aarch64, and Windows x64. WAV/FLAC I/O is native Rust; no libsndfile is required. Windows speaker directories escape `:` as `%3A` (e.g. `demo_Tr1%3Avoice%3Aa`); JSON IDs still use `:`.

**Bring your own transcript**: [Agent ASR](skills/otohane/references/agent-asr.md) uses `otohane pack asr . --track Tr1 --out asr` and `otohane analyze . --track Tr1 --out analysis --asr-transcript transcript.json`. Add `--mp4` for video delivery. For finished audio, use `otohane pack asr --audio finished.wav --out final-asr`, then pass `--audio finished.wav --asr-transcript final-response.json` to `transcript` or `excerpt --from final`. These commands stay offline. No API key or perception configuration is needed; local alignment still requires the installed model and FFmpeg.

**What leaves your machine**: by default, transcription sends audio to the provider you configure (OpenAI by default, then Gemini). `otohane` does not spawn Codex CLI, Node.js, or any external AI listener. By default build QC runs locally: jpreprocess readings, source CTC boundary checks and waveform alignment do not independently transcribe the output. `voice.cutcheck.script-match` is reported as `out_of_scope` (opt-in OFF), not passed. Set `OTOHANE_FINAL_ASR=on` only when authorized to send the rendered voice WAV to the configured ASR provider, when building; acceptance rechecks validate the saved response without uploading audio again. The elected check then gates completion; mismatches require review. The report contains provider/model, transcript response, WAV and PCM identities. Window timestamps are not word alignments. Re-analyze older archives with CTC before making source cuts. If both an OpenAI key and the Gemini CLI are set up, audio goes to Gemini whenever OpenAI is unavailable. Google may use content sent to its [unpaid services](https://ai.google.dev/gemini-api/terms#unpaid-services) to improve products, with human review, so do not use an unpaid key for confidential recordings; [docs/perception-cloud.md](docs/perception-cloud.md) shows how to allow a single provider.

**What stays on your machine**: otohane keeps cloud transcripts in `~/.otohane/perception-state/replay/cloud-asr-responses` and reuses them for the same audio and request, so updating otohane does not send that audio again. Alignment data is stored in `derived` in the same directory and is recalculated on your machine after an update. Rendered voice audio and audio measurements are cached in `build-cache` and `cache` under `$TMPDIR/otohane` (`~/.cache/otohane` on Linux when `TMPDIR` is not set), or directly under `OTOHANE_TEMP_ROOT` if you set it; set `OTOHANE_BUILD_CACHE=off` to disable the build cache. To remove everything, delete `~/.otohane/perception-state`, both cache directories and the output directories in your work folder. Do not delete the `OTOHANE_TEMP_ROOT` directory itself if it holds other files.

## Quick Start

### Build and install the standalone binary

Build `otohane` from source and place the binary alongside FFmpeg on your `PATH`. A source checkout is not required at runtime:

```sh
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
mkdir -p ~/.local/bin
install -m 755 target/release/otohane ~/.local/bin/otohane
```

On Windows PowerShell:

```powershell
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
Copy-Item target\release\otohane.exe "$env:LOCALAPPDATA\otohane\otohane.exe"
```

Supply a trusted Beatrice v4 FP32 directory (`model.onnx` and `model-manifest.json`) and CPU ONNX Runtime library for your platform. Neither is bundled, and no converted model is published. See [local files and pinned downloads](docs/perception-cloud.md) and [license terms](THIRD_PARTY.md).

Convert the model once from a source checkout (requires Python 3.12 and ~2 GB of free space; PyTorch is used only for this one-time conversion):

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

For ONNX Runtime, extract the CPU archive for your platform from the [v1.26.0 release](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) and use the versioned shared library in its `lib` directory. Then install both:

```sh
export OTOHANE_CTC_ONNX_DIR=/absolute/path/to/beatrice-onnx
export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.dylib  # .so on Linux
otohane install --json
unset OTOHANE_CTC_ONNX_DIR ORT_DYLIB_PATH
otohane install --verify
```

Windows PowerShell:

```powershell
$env:OTOHANE_CTC_ONNX_DIR = 'C:\models\beatrice-onnx'
$env:ORT_DYLIB_PATH = 'C:\ort\onnxruntime.dll'
otohane.exe install --json
Remove-Item Env:OTOHANE_CTC_ONNX_DIR, Env:ORT_DYLIB_PATH
otohane.exe install --verify
```

`OTOHANE_HOME` defaults to `~/.otohane` or `%LOCALAPPDATA%\otohane` on Windows. Use an absolute path to override it. Install creates `machine.json`, `config/vocabulary.toml`, `config/editing-profile.v1.json` and a private `secrets/` directory. Reinstall fills gaps without overwriting edits, even with a valid runtime. Invalid files must be corrected manually. `--verify` checks all three files and the runtime without writing.

### Transcription and first work

For an API-key-free workflow, stop setup here and use [Agent ASR](skills/otohane/references/agent-asr.md) for source and final transcription. After analysis, map and propose edits, review drop packs, check and build, then review mix packs and reconcile. For Antigravity (Gemini), read one WAV window per turn and run `otohane attest --log transcript_full.jsonl --pack drop_pack --out drop-facts.json --json`. This checks the pack WAV hash prefix (`media_sha256_prefix128`) and token evidence, not waveform similarity. See [CLI workflows](skills/otohane/references/cli-workflows.md).

For cloud transcription instead, register an API key, for example OpenAI:

```sh
machine=${OTOHANE_HOME:-$HOME/.otohane}
read -rs OPENAI_KEY
[ -n "$OPENAI_KEY" ] && (umask 077; cd "$machine/secrets" && printf %s "$OPENAI_KEY" > openai.key.new && mv -f openai.key.new openai.key); unset OPENAI_KEY
```

Windows PowerShell:

```powershell
$machine = if ($env:OTOHANE_HOME) { $env:OTOHANE_HOME } else { Join-Path $env:LOCALAPPDATA 'otohane' }
$key = Read-Host -MaskInput 'OpenAI API key'
if ($key) { [System.IO.File]::WriteAllText((Join-Path $machine 'secrets\openai.key'), $key, (New-Object System.Text.UTF8Encoding($false))) }
Remove-Variable key
```

`read` waits for you to paste the key and press Return; nothing is echoed. An existing key is replaced only when you enter a new one. [docs/perception-cloud.md](docs/perception-cloud.md) covers Gemini and OpenAI-compatible servers.

A work directory holds one `otohane.yaml`, a UTF-8 script and the recording:

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

Run these in that directory. `config init` creates the work-local `otohane.profile.toml`, separate from the machine defaults:

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
otohane analyze . --out analysis --json
```

`otohane --help` describes the remaining steps: `map`, `build`, `check --build-report`, `verify` and `mix`. For detailed step-by-step workflows and AI-agent usage, see the bundled user skill at [skills/otohane/SKILL.md](skills/otohane/SKILL.md).

### Forced alignment for subtitles (local, no cloud ASR)

To generate per-line and per-sentence timestamps from finished audio and a UTF-8 Japanese script without cloud ASR or `otohane.yaml`:

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

This writes `alignment.json` (`otohane.align.v1`) and `alignment.vtt` locally using Beatrice v4 ONNX CTC and embedded jpreprocess. See [skills/otohane/references/subtitle-alignment.md](skills/otohane/references/subtitle-alignment.md) for schema details and translation-subtitle workflow guidance. To build the CLI for development instead, see [AGENTS.md](AGENTS.md).

## Repository Layout

| Path | Contents |
| --- | --- |
| `crates/` | Rust workspace members: the CLI, embedded default resources, and all audio processing |
| `scripts/` | developer checks, public hygiene scanner, model conversion, formal checks, and SoundCraft test runner |
| `formal/` | TLA+ models checked by `scripts/formal-check` |
| `tests/` | script/hygiene unit tests (Python stdlib `unittest`); Rust tests live in each crate |
| `docs/`, `skills/` | reference documents and the user skill for AI agents |

## Documentation & Governance

- User skill & detailed CLI workflows: [skills/otohane/SKILL.md](skills/otohane/SKILL.md)
- Architecture & published method (Japanese with English terms): [docs/architecture.md](docs/architecture.md)
- Development & workflow guide: [AGENTS.md](AGENTS.md)
- Speech recognition and ONNX setup: [docs/perception-cloud.md](docs/perception-cloud.md)
- Third-party dependencies & external model weights: [THIRD_PARTY.md](THIRD_PARTY.md)
- Contributing & DCO 1.1: [CONTRIBUTING.md](.github/CONTRIBUTING.md)
- Security policy: [SECURITY.md](.github/SECURITY.md)
- Code of conduct: [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)
- Changelog: [CHANGELOG.md](CHANGELOG.md)

## License

Dual-licensed under either:
- [MIT License](LICENSE-MIT)
- [Apache License, Version 2.0](LICENSE-APACHE)

at your option. Externally downloaded model weights and external tools are subject to their respective licenses; see [THIRD_PARTY.md](THIRD_PARTY.md) before redistributing bundles.
