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

[Pipeline](#pipeline) · [Install](#install) · [Quickstart](#quickstart) · [Commands](#commands) · [Privacy](#privacy)

`otohane` is a CLI for Japanese voice production. It covers recording analysis, script-aligned cut editing, synchronized sound effects (SE), quality checks, mixing through [SoundCraft](https://github.com/storytold/soundcraft), and local subtitle timing from finished audio.

An AI agent or human editor handles listening and editorial decisions, while `otohane` performs phoneme alignment, ledger verification, listening attestation, and rendering. With the bundled Agent Skill ([`skills/otohane/`](skills/otohane/SKILL.md)), an audio-capable agent can handle transcription and listening checks directly across the entire workflow.

## Preparing audio takes

Use `otohane se brief . --json` to find missing cues. The [agent skill](skills/otohane/references/audio-generation.md) covers optional Sound generation, local comparison and audition. The CLI never launches Codex.

## Pipeline

```mermaid
flowchart LR
  S["Raw recording + script (+ SE)"] --> A["pack asr / analyze<br/>Transcription & phoneme alignment"]
  A --> P["map / propose<br/>Boundaries & edit ledger"]
  P --> G["pack drop / attest / check<br/>Drop review proofs & checks"]
  G --> M["build / mix<br/>SE sync & SoundCraft mix"]
  M --> R["pack mix / reconcile<br/>Mix review & post-mix ASR"]

  F["Finished audio + script"] --> L["align<br/>Local phoneme alignment"] --> V["alignment.json / .vtt"]
```

- **Recording analysis and gapless edit ledgers.** Splits the entire recording into contiguous 12–24 s windows for verbatim transcription, and verifies each utterance's frame positions with a local Japanese phoneme CTC model (Beatrice v4) and embedded dictionary (`jpreprocess`). Every source frame is partitioned without gaps into `use`, `drop`, or `unreviewed`, keeping ASR misses, whispers, and breaths in the ledger for review. Supports single-speaker (`u2`) tracks as well as multi-speaker (`u2m`) dialogue, parallel overlaps, unison, and sustained background beds.
- **Offline drop packs and publication gates.** Dropping audible audio requires a judgment from listening to that audio. `pack drop` exports candidate drops with surrounding context as WAV (or MP4), and `attest` verifies external agent execution logs (waveform correlation, media hashes, full coverage) or owner confirmation. Publishable `build` runs require valid evidence for every mandatory segment (and support N=1 independent per-track publication via `editing.voice.target_lufs` + frozen `.otohane/gain-reference.json`), while `build --draft` renders isolated auditions during editing.
- **Progressive SE libraries and SoundCraft mixing.** Start with zero SE configuration (Level 0), bind local WAV paths directly in `se_labels.yaml` (Level 1; WAV is required for SE library and label assets), or scale to SHA-256 verified reusable libraries (`otohane.se-library.v1`) with `se {index, check, resolve, audition}`, physical `object`/`target`/`site` overlap detection, and cross-track level checks (Level 2). Rendering and finishing run through SoundCraft with built-in processors, AU / CLAP / VST3 plugins, auxiliary buses, sends, sidechain routing, and loudness / true-peak ceilings, producing both `mix.wav` (with SE) and `voice.wav` (voice only through the same master chain).
- **Mix review reconciliation and local subtitle timing.** `pack mix` splits rendered audio into overlapping sections (or diff neighborhoods against a prior build) paired with script excerpts, and `reconcile` aligns listening reports against build reports, SE placements, timelines, and optional `--post-mix-asr` full-frame coverage. To generate subtitle timestamps from finished audio and a script, `align` runs standalone on the local machine.

Machine settings live in `$OTOHANE_HOME/config.toml` (`otohane.machine.v1`), work settings in `otohane.yaml` (`otohane.work.v1`) with optional single-level `extends:` profiles (`otohane.profile.v1`) and 4 engine-wired presets (`default`, `narration`, `dialogue`, `asmr`), and editorial decisions in `decisions/<track>.json` separated across 4 stage hashes. Critical invariants are checked by TLA+ specifications under [`formal/`](formal/listening_attestation/ListeningAttestation.tla).

## Install

Supported platforms: macOS 14+ (Apple silicon), Linux (glibc 2.28+, `x86_64` / `aarch64`), and Windows `x64`.

| Workflow | Required tools | Transcription | SoundCraft |
| --- | --- | --- | --- |
| Subtitle timing (`align`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg (initial `install` and non-48 kHz WAV/FLAC inputs) | Not needed | Not needed |
| Analysis, editing & attestation (`analyze`, `map`, `propose`, `pack`, `attest`, `check`, `reconcile`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg | Needed for `analyze` (offline `pack asr`, local compatible server, or cloud API) | Not needed |
| Rendering & mixing (`build`, `mix`) | `otohane`, Beatrice v4 + ONNX Runtime, FFmpeg | Optional (`build --final-asr` only) | Required |

### 1. Install the binary and external tools

1. Download the matching archive (`aarch64-apple-darwin.tar.gz`, `x86_64-unknown-linux-gnu.tar.gz`, `aarch64-unknown-linux-gnu.tar.gz`, or `x86_64-pc-windows-msvc.zip`) and `SHA256SUMS.txt` from [Releases](https://github.com/tokuiten3/otohane/releases/latest). Verify the SHA-256 checksum, extract, and place `otohane` on `PATH`.
2. Install [FFmpeg](https://ffmpeg.org/) on `PATH` (resolved in order: `OTOHANE_FFMPEG` > `$OTOHANE_HOME/config.toml` `[paths].ffmpeg` > `PATH`; video packs with `--mp4` also require `ffprobe`).
3. For `build` and `mix`, install [SoundCraft](https://github.com/storytold/soundcraft) and make `soundcraft-cli` available (resolved in order: `OTOHANE_SOUNDCRAFT_BINARY` > `$OTOHANE_HOME/config.toml` `[paths].soundcraft` > `PATH`).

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

### 2. Install the alignment runtime and run `otohane doctor`

`otohane install` downloads `model.onnx` and `model-manifest.json` (Apache-2.0) from the pinned `tokuiten3/otohane` `runtime-beatrice-v4` release and CPU [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) (MIT) directly from the official `microsoft/onnxruntime` `v1.26.0` GitHub Release, verifying SHA-256 for every artifact. Then verify capability readiness (`align` / `edit` / `render`) with `otohane doctor`:

```sh
# Online install (downloads Beatrice v4 from runtime-beatrice-v4 + ONNX Runtime v1.26.0 from microsoft/onnxruntime):
otohane install --json

# Or offline install from local files (macOS: .dylib, Linux: .so.1.26.0, Windows: onnxruntime.dll):
otohane install --offline \
  --onnx-dir /path/to/beatrice-onnx \
  --ort-lib /path/to/libonnxruntime.1.26.0.dylib \
  --json

# Verify machine readiness per workflow (align / edit / render):
otohane doctor --json
```

See [Setup, configuration, and SE libraries](docs/setup.md#2-install-and-verify-the-phoneme-alignment-runtime) for Windows PowerShell commands, custom SHA-256 remote URLs, and self-converting Beatrice v4 from Hugging Face with `scripts/export_beatrice_onnx.py`.

## Quickstart

### 1. Initialize and verify an example work in 30 seconds

`otohane init --example` creates a complete, self-contained work (`otohane.yaml`, `script.txt`, synthetic `recording/Tr1.wav`, `se/click.wav`, and Level 1 `se_labels.yaml`) that you can validate immediately:

```sh
otohane init demo --example --json
otohane check demo --json
otohane config show demo --json
otohane script inspect demo/script.txt --work demo --json
```

For your own recordings (`script/*.txt` and `recording/*.wav`), run `otohane init <DIR> --preset narration` to auto-detect tracks and generate `otohane.yaml` (`otohane.work.v1`). `init` never overwrites an existing `otohane.yaml` or touches `decisions/`.

### 2. Drive with an AI agent

Copy [`skills/otohane/`](skills/otohane/SKILL.md) into your agent's skills directory (such as `.agents/skills/otohane` or `~/.claude/skills/otohane`), or point your agent directly to `skills/otohane/SKILL.md`.

**Offline analysis and edit proposal:**

```text
Follow skills/otohane/SKILL.md to edit Tr1 in this work directory.
Run otohane doctor first, transcribe offline with pack asr and analyze --asr-transcript, then run map, propose, and check. Before running a draft build, list any unadopted_lines or drops that need review.
```

**Local subtitle generation from finished audio:**

```text
Follow skills/otohane/SKILL.md to align finished.wav against script.txt with otohane align and write JSON and WebVTT to align_out. Do not upload audio or overwrite existing files.
```

### 3. Edit, attest, build, mix, and reconcile

1. **Configure a work (`otohane.yaml`).** Pick a preset (`default`, `narration`, `dialogue`, or `asmr`), optionally inherit studio defaults via `extends:` ([profile.example.toml](docs/profile.example.toml)), add `cast:` for multi-speaker (`u2m`) scripts ([script-syntax.md](docs/script-syntax.md)), and optionally configure SE ([work.example.yaml](docs/work.example.yaml)).

```yaml
schema: otohane.work.v1
work_id: demo
output: build
preset: narration
script: script/Tr1.txt
tracks:
  - id: Tr1
    audio:
      edit: recording/Tr1.wav
```

```sh
otohane config validate . --json
otohane check . --json
```

2. **Transcribe, align phonemes, and propose an edit ledger.** For offline transcription, export windows with `pack asr` and pass the completed response JSON via `analyze --asr-transcript`. Omit `--asr-transcript` to use a provider configured in `$OTOHANE_HOME/config.toml` (review [Privacy](#privacy) first).

```sh
# Run pack asr only when using offline transcription to produce transcript.json
otohane pack asr . --track Tr1 --out asr --json

otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir --out edit.proposed.json --json
```

3. **Review the ledger and render a draft audition.** Inspect `edit.proposed.json` (and any `unadopted_lines`), save as `edit.json`, check, and audition under `drafts/` before drop proofs are complete.

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

4. **Attest dropped spans, publish, mix, and reconcile.** Export audible drops with `pack drop`, attest them via an agent session log (`--log`) or owner confirmation (`--owner-confirm`), publish with `build`, finish through SoundCraft with `mix` ([mix.example.json](docs/mix.example.json)), and reconcile mix reviews (plus optional `--post-mix-asr`) with `pack mix` and `reconcile`.

```sh
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack --json
otohane attest --pack drop_pack --log session.jsonl --out drop-facts.json --json
# For direct human review: otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json
otohane mix --build-report build/.../build-report.json --config docs/mix.example.json --out mix_out --json

otohane pack mix --mix-report mix_out/mix-report.json --out mix_pack --json
otohane attest --pack mix_pack --log mix-session.jsonl --out mix-attestation.json --json
otohane reconcile --mix-report mix_out/mix-report.json --pack mix_pack --findings mix-attestation.json [--post-mix-asr final-asr.json] --out reconcile.json --json
```

You can also test on the bundled synthetic samples ([`retake-cue`](crates/cli/tests/data/retake-cue/truth.json) and [`dialogue-duet`](crates/cli/tests/data/dialogue-duet/truth.json)).

### 4. Generate subtitles from finished audio (`align`)

Generates line- and sentence-level timings (`alignment.json` and `alignment.vtt`) directly from finished audio and a UTF-8 script (one utterance per line; blank lines skipped). Run `align` only on clean, edited audio.

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## Commands

Command help and diagnostics are in Japanese; JSON keys and status codes are in English. Run `otohane <command> --help` for full flags. Exit codes are `0` (`complete`), `2` (`incomplete` — review or gate items remain), `3` (`waiting_for_user` — explicit owner decision needed), and `4` (`not_run` — invalid input, dependency, or proof).

| Group | Command | Purpose |
| --- | --- | --- |
| Setup & config | `install` | Install and verify the phoneme alignment runtime (`--offline --onnx-dir --ort-lib`, `--verify`) |
| | `doctor` | Diagnose `config.toml`, ONNX runtime, FFmpeg/ffprobe, SoundCraft, ASR, and default SE library per capability |
| | `init` | Bootstrap `otohane.yaml` (`otohane.work.v1`) by auto-detecting tracks or creating `--example` |
| | `config` | Print JSON Schemas (`schema --kind ...`), resolved settings (`show`), provenance (`explain`), and `validate` |
| Script & SE | `script` | Parse and inspect `.txt` (`u2` / `u2m`) or `otohane.script.v1` scripts (`script inspect`) |
| | `se` | Index audio dirs (`se index`), validate libraries (`se check`), resolve cues (`se resolve`), and audition (`se audition`) |
| Analysis & ledger | `analyze` | Transcribe, align phonemes, measure coverage, and recover marker-adjacent onsets |
| | `map` | Generate boundary ID maps, audition WAVs, draft ledgers, and splice-edge/valley hints |
| | `propose` | Select final complete takes, link retakes, and emit unified `edit.v3` / `edit.v4` (auto-discovers multi-speaker map dirs) |
| | `probe` | Measure 20 ms levels, extract PCM clips, and mint quiet boundary IDs (`--mint`) |
| Listening & proofs | `pack` | Build offline listening packs (`pack asr`: transcription windows, `pack drop`: drop reels, `pack mix`: mix sections) |
| | `attest` | Verify agent logs or `--owner-confirm` verdicts against a pack and store receipts |
| | `reconcile` | Align mix review findings (and optional `--post-mix-asr` coverage) against build reports, SE placements, and timelines |
| Render & QC | `check` | Validate work inputs, edit ledgers, SE conflicts, drop receipts, and published build artifacts |
| | `build` | Render gate-checked published builds (or isolated `--draft` auditions; `--final-asr` for rendered-voice ASR) |
| | `mix` | Finish builds in SoundCraft with plugins, buses, and sidechain, emitting `mix.wav` and `voice.wav` |
| | `status` | Reconcile current inputs, latest build attempts, and cross-track SE level divergence |
| Finished audio | `align` | Force-align finished audio to a Japanese script locally via CTC and write JSON / WebVTT |
| | `transcript` | Transcribe finished audio and match segments back to script lines |
| | `excerpt` | Extract clips by script line numbers or selection manifests from source, build, or finished audio |

## Privacy

| Command / condition | Where audio goes |
| --- | --- |
| `align`, `install`, `doctor`, `init`, `config`, `script`, `se`, `map`, `propose`, `pack`, `attest`, `reconcile`, `check`, `mix`, `probe`, `status` | Local only |
| `analyze`, `transcript`, `excerpt --from final` with `--asr-transcript` | Local only (obtain permission before sharing a pack externally) |
| `analyze`, `transcript`, `excerpt --from final` without `--asr-transcript` | The ASR provider registered in `$OTOHANE_HOME/config.toml`. With `when_unavailable = "next"`, transient outages move to the next registered provider. |
| `build` | Local by default. Only explicit `build --final-asr` sends the rendered voice WAV to the configured ASR provider. |

See [Setup, configuration, and SE libraries](docs/setup.md#3-machine-configuration-otohane_homeconfigtoml) to register a cloud API or local OpenAI-compatible server. Google may use unpaid Gemini submissions for product improvement and human review; for confidential recordings, use a paid tier, OpenAI, a local compatible server, or offline `pack asr`.

## Maintenance

We update otohane as our own productions require. We don’t offer individual support. For new features or bug fixes, submit a pull request with tests (see [CONTRIBUTING.md](.github/CONTRIBUTING.md)).

## Documentation and licensing

- [Setup, configuration, and SE libraries](docs/setup.md) (`config.toml`, runtime install, `doctor`, presets, full parameter table, 4-stage hashes, N=1 publication, Level 0/1/2 SE)
- [Japanese `.txt` script syntax reference](docs/script-syntax.md) (`u2` / `u2m`, `【...】` spatial notation, parallel/bed/unison/simultaneous, `[SE: ...]{id=xxx}` vs `#stream`, `script inspect`)
- Sample configs: [work.example.yaml](docs/work.example.yaml), [profile.example.toml](docs/profile.example.toml), [se-library.example.yaml](docs/se-library.example.yaml), [se-labels.example.yaml](docs/se-labels.example.yaml), [mix.example.json](docs/mix.example.json)
- [Audio editing architecture (technical specification & defensive publication)](docs/architecture.md)
- [Agent Skill](skills/otohane/SKILL.md) ([CLI workflows](skills/otohane/references/cli-workflows.md), [Agent ASR](skills/otohane/references/agent-asr.md), [Subtitle alignment](skills/otohane/references/subtitle-alignment.md), [Configuration and privacy](skills/otohane/references/configuration-and-privacy.md))
- Formal TLA+ specifications: [ListeningAttestation](formal/listening_attestation/ListeningAttestation.tla), [ObservationJobs](formal/observation_jobs/ObservationJobs.tla), [TrackExecution](formal/track_execution/TrackExecution.tla), [TrackPublication](formal/track_publication/TrackPublication.tla), [VerifiedAudio](formal/verified_audio/VerifiedAudio.tla)
- Project guides: [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](.github/CONTRIBUTING.md), [SECURITY.md](.github/SECURITY.md), [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and [CHANGELOG.md](CHANGELOG.md)

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Review [third-party terms](THIRD_PARTY.md) before redistributing models or external tools.
