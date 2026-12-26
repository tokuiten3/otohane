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

[Install](#install) · [Subtitles](#subtitles) · [Editing](#editing) · [AI agent](#use-with-an-ai-agent) · [Privacy](#privacy)

`otohane` is a Rust CLI for Japanese voice-recording editors, narration and audio-drama producers, and subtitle creators. It aligns Japanese scripts to audio locally for subtitles, builds rough edits that drop retakes without mistaking ASR gaps or quiet acting for silence, verifies cuts deterministically, and renders or mixes through [SoundCraft](https://github.com/storytold/soundcraft) (a headless audio mixer CLI). Command help and diagnostics use Japanese; JSON keys and status codes use English.

In the bundled synthetic sample ([`recording.flac`](crates/cli/tests/data/retake-cue/recording.flac), [`script.txt`](crates/cli/tests/data/retake-cue/script.txt), [`truth.json`](crates/cli/tests/data/retake-cue/truth.json)), the speaker starts to say “cold tea,” then corrects it to “hot tea.” The rough edit keeps only the complete lines:

| Recorded speech | Edit |
| --- | --- |
| おかえりなさい。今日も一日、お疲れさま。 | Keep |
| 冷たい紅茶を…… | Drop |
| あ、ごめんなさい、もう一回いきます。 | Drop |
| 温かい紅茶を淹れたから、少しゆっくりしていってね。 | Keep |

```mermaid
flowchart LR
  A["Finished audio + script"] --> B[align] --> C["alignment.json + alignment.vtt"]
  D["Raw recording + script"] --> E[analyze] --> F[map] --> G[propose] --> H["Review & check"] --> I["build (--draft) / mix"]
```

## Install

### Requirements by workflow

| Workflow | `otohane` CLI | FFmpeg | Beatrice v4 + ONNX Runtime | ASR (Cloud / Local / Agent) | SoundCraft |
| --- | --- | --- | --- | --- | --- |
| Subtitles (`align`) | Required | Required for `install` and non-48 kHz WAV/FLAC | Required | Not needed | Not needed |
| Rough edit (`analyze` → `propose` → `check`) | Required | Required | Required | Required (default: OpenAI → Gemini, or offline Agent ASR) | Not needed |
| Audition / Mix (`build`, `mix`) | Required | Required | Required | Optional (`OTOHANE_FINAL_ASR=on` only) | Required |

Supported platforms: macOS 14+ (Apple silicon), Linux with glibc 2.28+ (`x86_64` or `aarch64`), and Windows `x64`.

### 1. Get the `otohane` binary

Download the matching archive and `SHA256SUMS.txt` from [Releases](https://github.com/tokuiten3/otohane/releases/latest). Match the filename suffix after the version:

| OS | CPU | Archive suffix |
| --- | --- | --- |
| macOS 14+ | Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Linux (glibc 2.28+) | x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux (glibc 2.28+) | arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| Windows | x64 | `x86_64-pc-windows-msvc.zip` |

Verify the hash against `SHA256SUMS.txt` before extracting, then put `otohane` on `PATH`:

```sh
# macOS
shasum -a 256 otohane-*.tar.gz
# Linux
sha256sum otohane-*.tar.gz
```

```powershell
Get-FileHash otohane-*.zip -Algorithm SHA256
```

If macOS Gatekeeper or Windows SmartScreen warns you, re-verify the download source and hash before continuing. Check the installation with `otohane --version`.

<details>
<summary>Optional: build from source instead</summary>

Requires Git, a C compiler, and [rustup](https://rustup.rs/) with the [pinned toolchain](rust-toolchain.toml).

macOS and Linux:

```sh
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
mkdir -p ~/.local/bin
install -m 755 target/release/otohane ~/.local/bin/otohane
```

Windows PowerShell:

```powershell
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\otohane"
Copy-Item target\release\otohane.exe "$env:LOCALAPPDATA\otohane\otohane.exe"
```

</details>

### 2. Install FFmpeg (and optional SoundCraft)

- **FFmpeg (required).** Put [FFmpeg](https://ffmpeg.org/) on `PATH` or set `OTOHANE_FFMPEG`. Video export (`--mp4`) also requires `ffprobe`.
- **SoundCraft (only for `build` and `mix`).** Install [SoundCraft](https://github.com/storytold/soundcraft), then put `soundcraft-cli` on `PATH` or set `OTOHANE_SOUNDCRAFT_BINARY`. See [mix.example.json](docs/mix.example.json).

### 3. Install Beatrice v4 ONNX and ONNX Runtime (required for `align` and `analyze`)

Local phoneme alignment uses the Beatrice v4 Japanese CTC model and CPU ONNX Runtime. Run this one-time conversion from the extracted release archive (or repository root), which includes `scripts/export_beatrice_onnx.py`. Conversion needs Python 3.12 and about 2 GB of free disk space; after `otohane install`, Python is no longer required and runtime storage needs at least 512 MiB.

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

On Windows, use `py -3.12` and replace `bin` with `Scripts`.

Next, extract the [ONNX Runtime v1.26.0 CPU archive](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0), point `ORT_DYLIB_PATH` to the versioned library under `lib`, and run `otohane install`:

macOS and Linux:

```sh
export OTOHANE_CTC_ONNX_DIR=/absolute/path/to/beatrice-onnx
export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.1.26.0.dylib
# Linux: export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.so.1.26.0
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

If you already host a verified ONNX model and ONNX Runtime archive on GitHub Releases or Hugging Face, `otohane install` also supports verified remote downloads via `OTOHANE_CTC_ONNX_URL` / `_SHA256` (see [docs/perception-cloud.md](docs/perception-cloud.md#verified-remote-downloads)).

## Subtitles

`otohane align` runs 100% locally with Beatrice v4 and embedded `jpreprocess` to write per-line and per-sentence timestamps (`alignment.json` and `alignment.vtt`). It requires neither ASR, `otohane.yaml`, nor SoundCraft.

> **Finished audio only.** Use `align` on clean, retake-free audio. If false starts or retake cues remain (as in `retake-cue/recording.flac`), a neighboring line can stretch across them and still report `aligned`.

Prepare a UTF-8 `script.txt` (one line per utterance; blank lines are skipped):

```text
おかえりなさい。今日も一日、お疲れさま。
温かい紅茶を淹れたから、少しゆっくりしていってね。
```

Run `align`:

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

Example `align_out/alignment.vtt` output:

```vtt
WEBVTT

00:00:00.400 --> 00:00:02.120
おかえりなさい。

00:00:02.120 --> 00:00:04.160
今日も一日、お疲れさま。
```

See [subtitle-alignment.md](skills/otohane/references/subtitle-alignment.md) for the `alignment.json` schema, `--star-logp`, and subtitle translation workflow.

## Editing

Rough editing turns a raw recording and UTF-8 script into a reviewed edit ledger (`otohane.edit.v3` for single-speaker `audio:`, `otohane.edit.v4` for multi-speaker `voices:`), renders an audition with `build --draft`, verifies dropped segments offline (`pack` / `attest` / `reconcile`), and optionally mixes through SoundCraft.

1. **Create a work directory.** Place `otohane.yaml` next to your UTF-8 `script.txt` and recording (you can test with the bundled [`retake-cue/recording.flac`](crates/cli/tests/data/retake-cue/recording.flac) and [`retake-cue/script.txt`](crates/cli/tests/data/retake-cue/script.txt) by setting `audio: {edit: recording.flac}`):

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

2. **Choose how `analyze` transcribes audio before running it:**
   - **Cloud ASR (default):** Without `~/.otohane/perception.json`, `analyze` tries **OpenAI first and falls back to Gemini** if OpenAI is missing or unreadable. Register an OpenAI key under [Privacy](#privacy), and restrict to OpenAI-only in [docs/perception-cloud.md](docs/perception-cloud.md#restrict-to-openai) if you handle confidential recordings (do not send confidential audio to an unpaid Gemini tier).
   - **Offline / zero upload:** Run [Agent ASR](skills/otohane/references/agent-asr.md) (`otohane pack asr` + `--asr-transcript FILE`) or configure a [local OpenAI-compatible server](docs/perception-cloud.md#use-a-local-openai-compatible-server).

3. **Run the pipeline through a draft audition:**

```sh
# Creates otohane.profile.toml (presets: default, narration, podcast, vocal)
otohane config init --preset narration
otohane config validate . --json
otohane check . --json

# Transcribe, build a boundary map, and propose retake cuts
otohane analyze . --out analysis --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json

# Inspect edit.proposed.json (and any unadopted_lines), adjust if needed, then save as edit.json
cp edit.proposed.json edit.json

# Validate the edit plan and render an audition copy under drafts/ (build requires SoundCraft)
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

To verify dropped segments offline (`pack drop` → `attest`), publish a final `build`, or run `mix`, see [cli-workflows.md](skills/otohane/references/cli-workflows.md).

## Use with an AI agent

The repository and release archives bundle a ready-to-use Agent Skill under [`skills/otohane/`](skills/otohane/SKILL.md).

- **Skill-compatible agents (Claude Code, Codex, Cursor, etc.):** Copy `skills/otohane/` into your agent's skills directory (for example `.agents/skills/otohane` or `~/.claude/skills/otohane`), or point your agent directly to `skills/otohane/SKILL.md` in the extracted archive.
- **Without copying the archive:** Reference the raw URL directly in your prompt.

**Example 1 — Local subtitle alignment (zero uploads):**

```text
Read skills/otohane/SKILL.md (or https://raw.githubusercontent.com/tokuiten3/otohane/main/skills/otohane/SKILL.md).
Verify the installation, then align finished.wav to script.txt locally and write JSON and WebVTT to align_out. Do not upload audio or overwrite existing files.
```

**Example 2 — Offline rough edit with Agent ASR:**

```text
Read skills/otohane/SKILL.md and skills/otohane/references/agent-asr.md.
Run pack asr on Tr1 in this work directory, transcribe the windows offline without uploading to a cloud ASR API, then run analyze --asr-transcript, map, propose, and check. Stop before build and show me any unadopted_lines.
```

## Privacy

| Command | Where audio goes |
| --- | --- |
| `align` | Local only |
| `pack asr`, `--asr-transcript FILE` | Local only unless you share the pack |
| `analyze`, `transcript`, `excerpt --from final` without `--asr-transcript` | Configured ASR provider (default: OpenAI, falling back to Gemini if OpenAI is unavailable) |
| `build` | Local by default. Only `OTOHANE_FINAL_ASR=on` sends the rendered voice WAV to ASR. |

> **Important (Gemini fallback):** Without `~/.otohane/perception.json`, if `~/.otohane/secrets/openai.key` is missing or not mode `600`/`400`, `otohane` automatically tries the Gemini CLI next. Google may use unpaid Gemini submissions for product improvement and human review. Do not send confidential recordings to an unpaid Gemini tier; lock to OpenAI-only or a local server in [docs/perception-cloud.md](docs/perception-cloud.md#restrict-to-openai).

- **Offline transcription with Agent ASR.** Export a track or finished WAV with `pack asr`, have an authorized human or audio-capable AI listener transcribe the windows, and pass the result via `--asr-transcript`. See [Agent ASR](skills/otohane/references/agent-asr.md). Obtain permission before sharing audio with any external listener.

<details>
<summary>Register an OpenAI API key</summary>

Run the following commands and enter the key at the prompt (creates `$OTOHANE_HOME/secrets` if it does not exist yet):

macOS and Linux:

```sh
machine=${OTOHANE_HOME:-$HOME/.otohane}
mkdir -p "$machine/secrets" && chmod 700 "$machine" "$machine/secrets"
read -rs OPENAI_KEY
[ -n "$OPENAI_KEY" ] && (umask 077; cd "$machine/secrets" && printf %s "$OPENAI_KEY" > openai.key.new && mv -f openai.key.new openai.key); unset OPENAI_KEY
```

Windows PowerShell:

```powershell
$machine = if ($env:OTOHANE_HOME) { $env:OTOHANE_HOME } else { Join-Path $env:LOCALAPPDATA 'otohane' }
$secrets = Join-Path $machine 'secrets'
New-Item -ItemType Directory -Force -Path $secrets | Out-Null
$key = Read-Host -MaskInput 'OpenAI API key'
if ($key) { [System.IO.File]::WriteAllText((Join-Path $secrets 'openai.key'), $key, (New-Object System.Text.UTF8Encoding($false))) }
Remove-Variable key
```

</details>

## Maintenance

We update otohane as our own productions require. We don’t offer individual support. For new features, submit a pull request with tests. See [CONTRIBUTING.md](.github/CONTRIBUTING.md).

## Documentation and licensing

- [Transcription and local alignment setup](docs/perception-cloud.md)
- [Agent Skill and CLI overview](skills/otohane/SKILL.md) ([CLI workflows](skills/otohane/references/cli-workflows.md), [Subtitle alignment](skills/otohane/references/subtitle-alignment.md), [Agent ASR](skills/otohane/references/agent-asr.md), [Privacy and caches](skills/otohane/references/configuration-and-privacy.md))
- [Architecture (technical specification & defensive publication)](docs/architecture.md)
- Project guides: [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](.github/CONTRIBUTING.md), [SECURITY.md](.github/SECURITY.md), [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and [CHANGELOG.md](CHANGELOG.md)

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Review [third-party terms](THIRD_PARTY.md) before redistributing models or external tools.
