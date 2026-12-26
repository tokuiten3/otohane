English | [日本語](README.ja.md)

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/otohane-wordmark-dark.svg">
    <img src="assets/otohane-wordmark-light.svg" alt="otohane" width="260">
  </picture>
</h1>

[![CI](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml/badge.svg)](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tokuiten3/otohane?label=Latest%20release)](https://github.com/tokuiten3/otohane/releases/latest)
[![Platforms: macOS | Linux | Windows](https://img.shields.io/badge/Platforms-macOS%20%7C%20Linux%20%7C%20Windows-blue)](#install)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-blue)](LICENSE-MIT)

[Pipeline](#pipeline) · [Install](#install) · [Usage](#usage) · [Commands](#commands) · [Privacy](#privacy)

`otohane` is a CLI for Japanese voice production. It covers recording analysis, script-aligned cut editing, synchronized sound effects (SE), quality checks, mixing through [SoundCraft](https://github.com/storytold/soundcraft), and local subtitle timing from finished audio.

Listening and editorial decisions stay outside the CLI (with an AI agent or human editor); `otohane` never launches an external AI and runs phoneme alignment, ledger verification, listening attestation, and rendering deterministically. With the bundled Agent Skill ([`skills/otohane/`](skills/otohane/SKILL.md)) and an audio-capable agent, the workflow runs from recording analysis to review without a cloud ASR API key.

## Pipeline

```mermaid
flowchart LR
  S["Raw recording + script (+ SE)"] --> A["pack asr / analyze<br/>Transcription & phoneme alignment"]
  A --> P["map / propose<br/>Boundaries & edit ledger"]
  P --> G["pack drop / attest / check<br/>Drop review proofs & checks"]
  G --> M["build / mix<br/>SE sync & SoundCraft mix"]
  M --> R["pack mix / reconcile<br/>Mix review & reconciliation"]

  F["Finished audio + script"] --> L["align<br/>Local phoneme alignment"] --> V["alignment.json / .vtt"]
```

- **Recording analysis and gapless edit ledgers.** Splits the full recording into 12–24 s windows without voice activity detection (VAD), transcribes verbatim, and independently verifies frame positions against a local Japanese phoneme CTC model (Beatrice v4) and embedded dictionary (`jpreprocess`). Every source frame is partitioned without gaps into `use`, `drop`, or `unreviewed`, preventing ASR gaps, whispers, and breaths from being treated as silence and deleted. Supports single-speaker tracks as well as multi-speaker dialogue and sustained background beds.
- **Offline drop packs and publication gates.** Dropping audible audio requires a judgment from listening to that audio. `pack drop` exports candidate drops with surrounding context as WAV (or MP4), and `attest` verifies external agent execution logs (waveform correlation, media hashes, full coverage) or owner confirmation. Publishable builds stay blocked until every mandatory segment has valid evidence; `build --draft` renders isolated auditions before evidence is complete.
- **Script-synchronized SE and SoundCraft mixing.** Places sound effects at script anchors with pre-auditioning (`audition-se`), same-source overlap detection, and cross-track level checks. Rendering and finishing run through SoundCraft with built-in processors, AU / CLAP / VST3 plugins, auxiliary buses, sends, sidechain routing, and loudness / true-peak ceilings, producing both `mix.wav` (with SE) and `voice.wav` (voice only through the same master chain).
- **Mix review reconciliation and local subtitle timing.** `pack mix` splits rendered audio into overlapping sections (or diff neighborhoods against a prior build) paired with script excerpts, and `reconcile` aligns multiple listening reports against build reports, SE placements, and timeline positions. For finished audio that only needs subtitle timestamps, `align` runs standalone locally with no configuration file, ASR, or SoundCraft.

Vocabulary rules, editing defaults, and the SE library path live outside the binary under `$OTOHANE_HOME` and per-work `otohane.profile.toml`. Publication gates, bounded parallel execution, and audio-cache invariants are checked by 4 TLA+ specifications under [`formal/`](formal/listening_attestation/ListeningAttestation.tla).

## Install

Supported platforms: macOS 14+ (Apple silicon), Linux (glibc 2.28+, `x86_64` / `aarch64`), and Windows `x64`.

| Workflow | Required tools | Transcription | SoundCraft |
| --- | --- | --- | --- |
| Subtitle timing (`align`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg (initial `install` and non-48 kHz WAV/FLAC inputs) | Not needed | Not needed |
| Analysis, editing & attestation (`analyze`, `map`, `propose`, `pack`, `attest`, `check`, `reconcile`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg | Needed for `analyze` (offline `pack asr`, local compatible server, or cloud API) | Not needed |
| Rendering, mixing & verification (`build`, `mix`, `verify`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg | Optional (`OTOHANE_FINAL_ASR=on` only) | Required |

### 1. Install the binary and external tools

1. Download the matching archive (`aarch64-apple-darwin.tar.gz`, `x86_64-unknown-linux-gnu.tar.gz`, `aarch64-unknown-linux-gnu.tar.gz`, or `x86_64-pc-windows-msvc.zip`) and `SHA256SUMS.txt` from [Releases](https://github.com/tokuiten3/otohane/releases/latest). Verify the SHA-256 checksum, extract, and place `otohane` on `PATH`.
2. Install [FFmpeg](https://ffmpeg.org/) on `PATH` or set `OTOHANE_FFMPEG` (video packs with `--mp4` also require `ffprobe`).
3. For `build` and `mix`, install [SoundCraft](https://github.com/storytold/soundcraft) and put `soundcraft-cli` on `PATH` or set `OTOHANE_SOUNDCRAFT_BINARY`.

<details>
<summary>Build from source</summary>

Requires Git, a C compiler, and [rustup](https://rustup.rs/) with the [pinned toolchain](rust-toolchain.toml).

```sh
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
```

Place `target/release/otohane` (or `target\release\otohane.exe` on Windows) on `PATH`.

</details>

### 2. Register the phoneme alignment runtime (one-time)

Convert Beatrice v4 to ONNX using `scripts/export_beatrice_onnx.py` bundled in the release archive (or repository), then register it together with the CPU [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) shared library via `otohane install`. Conversion requires Python 3.12 and about 2 GB of free disk space; after installation, Python is no longer required and runtime storage needs at least 512 MiB.

macOS and Linux:

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx

# On Linux, point ORT_DYLIB_PATH to libonnxruntime.so.1.26.0
OTOHANE_CTC_ONNX_DIR=/path/to/beatrice-onnx \
ORT_DYLIB_PATH=/path/to/libonnxruntime.1.26.0.dylib \
  otohane install --json

otohane install --verify
```

<details>
<summary>Windows PowerShell setup</summary>

Run `scripts/export_beatrice_onnx.py` with Python 3.12 (`py -3.12`) to create `beatrice-onnx`, then register it with `onnxruntime.dll` from the ONNX Runtime v1.26.0 archive:

```powershell
$env:OTOHANE_CTC_ONNX_DIR = 'C:\path\to\beatrice-onnx'
$env:ORT_DYLIB_PATH = 'C:\path\to\onnxruntime.dll'
otohane.exe install --json
Remove-Item Env:OTOHANE_CTC_ONNX_DIR, Env:ORT_DYLIB_PATH
otohane.exe install --verify
```

</details>

If you host pre-converted artifacts on GitHub Releases or Hugging Face, `otohane install` also supports SHA-256 verified remote downloads (see [Setup and transcription](docs/setup.md)).

## Usage

### 1. Drive with an AI agent

Copy [`skills/otohane/`](skills/otohane/SKILL.md) into your agent's skills directory (such as `.agents/skills/otohane` or `~/.claude/skills/otohane`), or point your agent directly to `skills/otohane/SKILL.md` in the extracted archive.

**Offline analysis and rough edit proposal (no ASR API key):**

```text
Follow skills/otohane/SKILL.md to edit Tr1 in this work directory.
Use pack asr for offline transcription without calling a cloud ASR API, then run analyze --asr-transcript, map, propose, and check. Before running a draft build, list any unadopted_lines or drops that need review.
```

**Local subtitle generation from finished audio:**

```text
Follow skills/otohane/SKILL.md to align finished.wav against script.txt with otohane align and write JSON and WebVTT to align_out. Do not upload audio or overwrite existing files.
```

### 2. Edit, verify, and mix recordings

1. **Prepare a work directory and profile.** Create `otohane.yaml` next to your UTF-8 script and recording, then initialize a per-work profile (`default`, `narration`, `podcast`, or `vocal`). Define `voices:` for multi-speaker tracks or sustained beds, and `se_labels` for synchronized sound effects (inspect all keys with `otohane config schema --json` and `otohane --help`).

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: recording.wav}
```

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
```

2. **Transcribe, align phonemes, and propose an edit ledger.** For offline transcription, export windows with `pack asr` and pass the completed response JSON via `analyze --asr-transcript`. Omit `--asr-transcript` to use a configured cloud API or local OpenAI-compatible server (review [Privacy](#privacy) first).

```sh
# Run pack asr only when using offline transcription to produce transcript.json
otohane pack asr . --track Tr1 --out asr --json

otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json
```

3. **Review the ledger and render a draft audition.** Inspect `edit.proposed.json` (and any `unadopted_lines`), adjust as needed, and save as `edit.json`. With SoundCraft installed, `build --draft` renders an audition copy under `drafts/` before listening proofs are complete.

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

4. **Attest dropped spans, render, mix, and reconcile.** For a publishable build, export audible drops with `pack drop`, attest them via an agent session log (`--log`) or owner confirmation (`--owner-confirm`), render with `build`, finish through SoundCraft with `mix` ([example config](docs/mix.example.json)), and optionally split and reconcile mix reviews with `pack mix` and `reconcile`.

```sh
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack --json
otohane attest --pack drop_pack --log session.jsonl --out drop-facts.json --json
# For direct human review: otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json
otohane mix --build-report build/.../build-report.json --config docs/mix.example.json --out mix_out --json

otohane pack mix --mix-report mix_out/mix-report.json --out mix_pack --json
otohane reconcile --build-report build/.../build-report.json --findings mix-attestation.json --out reconcile.json --json
```

To test the workflow without your own recording, use the bundled synthetic sample ([`recording.flac`](crates/cli/tests/data/retake-cue/recording.flac), [`script.txt`](crates/cli/tests/data/retake-cue/script.txt), [`truth.json`](crates/cli/tests/data/retake-cue/truth.json)).

### 3. Generate subtitles from finished audio (`align`)

Generates line- and sentence-level timings (`alignment.json` and `alignment.vtt`) from finished audio and a UTF-8 script (one utterance per line; blank lines ignored) with no `otohane.yaml`, ASR, or SoundCraft. Run `align` only on clean, edited audio; remaining false starts or retake cues can be absorbed into neighboring lines.

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## Commands

Command help and diagnostics are in Japanese; JSON keys and status codes are in English. Run `otohane <command> --help` for full flags. Exit codes are `0` (`complete`), `2` (`incomplete` — review or gate items remain), `3` (`waiting_for_user` — explicit owner decision needed), and `4` (`not_run` — invalid input, dependency, or proof).

| Group | Command | Purpose |
| --- | --- | --- |
| Setup & config | `install` | Install and verify machine settings, default dictionaries, and the alignment runtime (`--verify`) |
| | `config` | Initialize, validate, and print the JSON schema for per-work `otohane.profile.toml` |
| Analysis & ledger | `analyze` | Transcribe, align phonemes, and recover marker-adjacent onsets (`--intake` for coverage check) |
| | `map` | Generate boundary ID maps, audition WAVs, draft ledgers, and splice-edge/valley hints |
| | `propose` | Select final complete takes, link retakes, and coalesce adjacent runs into `edit.v3` / `edit.v4` |
| | `probe` | Measure 20 ms levels, extract PCM clips, and mint quiet boundary IDs (`--mint`) |
| Listening & proofs | `pack` | Build offline listening packs (`pack asr`: transcription windows, `pack drop`: drop reels, `pack mix`: mix sections) |
| | `attest` | Verify agent logs or `--owner-confirm` verdicts against a pack and store receipts |
| | `reconcile` | Align mix review findings against build reports, SE placements, and timelines with consensus triage |
| Render & QC | `audition-se` | Extract SE placements with stepped gain audition WAVs and record owner verdicts |
| | `check` | Validate work inputs, edit ledgers, SE conflicts, drop receipts, and published build artifacts |
| | `build` | Render gate-checked published builds (or isolated `--draft` auditions) with physical and boundary QC |
| | `mix` | Finish builds in SoundCraft with plugins, buses, and sidechain, emitting `mix.wav` and `voice.wav` |
| | `verify` | Re-evaluate dropped spans under applied gain, check final ASR coverage, and extract required clips |
| | `status` | Reconcile current inputs, latest build attempts, and cross-track SE level divergence |
| Finished audio | `align` | Force-align finished audio to a Japanese script locally via CTC and write JSON / WebVTT |
| | `transcript` | Transcribe finished audio and match segments back to script lines |
| | `excerpt` | Extract clips by script line numbers or selection manifests from source, build, or finished audio |

## Privacy

| Command / condition | Where audio goes |
| --- | --- |
| `align`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `mix`, `probe`, `audition-se`, `verify`, `status` | Local only |
| `analyze`, `transcript`, `excerpt --from final` with `--asr-transcript` | Local only (obtain permission before sharing a pack externally) |
| `analyze`, `transcript`, `excerpt --from final` without `--asr-transcript` | Configured ASR provider (default order: OpenAI → Gemini) |
| `build` | Local by default. Only `OTOHANE_FINAL_ASR=on` sends the rendered voice WAV to the configured ASR provider. |

> **Note (Gemini fallback):** Without `~/.otohane/perception.json`, if `~/.otohane/secrets/openai.key` is missing or not mode `600`/`400`, `otohane` automatically tries the Gemini CLI next. Google may use unpaid Gemini submissions for product improvement and human review. For confidential recordings, lock to OpenAI-only or a local compatible server as shown in [Setup and transcription](docs/setup.md#restrict-to-openai).

## Maintenance

We update otohane as our own productions require. We don’t offer individual support. For new features or bug fixes, submit a pull request with tests (see [CONTRIBUTING.md](.github/CONTRIBUTING.md)).

## Documentation and licensing

- [Setup and transcription](docs/setup.md) (`OTOHANE_HOME`, remote model downloads, OpenAI key setup, provider locking, local compatible servers)
- [Audio editing architecture (technical specification & defensive publication)](docs/architecture.md)
- [Agent Skill](skills/otohane/SKILL.md) ([CLI workflows](skills/otohane/references/cli-workflows.md), [Agent ASR](skills/otohane/references/agent-asr.md), [Subtitle alignment](skills/otohane/references/subtitle-alignment.md), [Configuration and privacy](skills/otohane/references/configuration-and-privacy.md))
- Formal TLA+ specifications: [ListeningAttestation](formal/listening_attestation/ListeningAttestation.tla), [ObservationJobs](formal/observation_jobs/ObservationJobs.tla), [TrackExecution](formal/track_execution/TrackExecution.tla), [VerifiedAudio](formal/verified_audio/VerifiedAudio.tla)
- Project guides: [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](.github/CONTRIBUTING.md), [SECURITY.md](.github/SECURITY.md), [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and [CHANGELOG.md](CHANGELOG.md)

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Review [third-party terms](THIRD_PARTY.md) before redistributing models or external tools.
