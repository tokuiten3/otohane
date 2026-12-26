English | [日本語](README.ja.md)

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/otohane-wordmark-dark.svg">
    <img src="assets/otohane-wordmark-light.svg" alt="otohane" width="260">
  </picture>
</h1>

[![CI](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml/badge.svg)](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tokuiten3/otohane?label=Latest%20release)](https://github.com/tokuiten3/otohane/releases/latest)
[![Platforms](https://img.shields.io/github/actions/workflow/status/tokuiten3/otohane/release.yml?label=Platforms%3A%20macOS%20%7C%20Linux%20%7C%20Windows)](https://github.com/tokuiten3/otohane/actions/workflows/release.yml)
[![License](https://img.shields.io/github/license/tokuiten3/otohane?label=License%3A%20MIT%20OR)](LICENSE-MIT)

[Install](#install) · [Subtitles](#subtitles) · [Editing](#editing) · [AI agent](#use-with-an-ai-agent) · [Privacy](#privacy)

`otohane` is a Rust CLI that matches Japanese scripts to recordings, prepares rough edits, verifies cuts, and mixes audio with SoundCraft. Command help and diagnostics use Japanese. JSON keys and status codes use English.

In this [test recording](crates/cli/tests/data/retake-cue/truth.json), the speaker starts to say “cold tea,” then corrects it to “hot tea.” The expected edit keeps only the complete lines.

| Recorded speech | Edit |
| --- | --- |
| おかえりなさい。今日も一日、お疲れさま。 | Keep |
| 冷たい紅茶を…… | Drop |
| あ、ごめんなさい、もう一回いきます。 | Drop |
| 温かい紅茶を淹れたから、少しゆっくりしていってね。 | Keep |

```mermaid
flowchart LR
  A["Script + audio"] --> B[align] --> C[JSON + WebVTT]
  A --> D[analyze] --> E[propose] --> F["Review cuts"] --> G["build / mix"]
```

## Install

Download the matching archive and `SHA256SUMS.txt` from [Releases](https://github.com/tokuiten3/otohane/releases/latest). Match the filename suffix after the version.

| OS | CPU | Archive suffix |
| --- | --- | --- |
| macOS 14+ | Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Linux (glibc 2.28+) | x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux (glibc 2.28+) | arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| Windows | x64 | `x86_64-pc-windows-msvc.zip` |

Compare the hash with the matching entry in `SHA256SUMS.txt`. Extract only if they match, then put the executable on `PATH`.

```sh
# macOS
shasum -a 256 otohane-*.tar.gz
# Linux
sha256sum otohane-*.tar.gz
```

```powershell
Get-FileHash otohane-*.zip -Algorithm SHA256
```

If macOS Gatekeeper or Windows SmartScreen warns you, check the download source and hash before continuing.

- **Operating system.** macOS 14 or later (arm64), Linux with glibc 2.28 or later (x86_64 or aarch64), or Windows x64. Reserve at least 512 MiB of free disk space plus downloads for CPU alignment.
- **Audio and video.** [FFmpeg](https://ffmpeg.org/) on `PATH` or configured through `OTOHANE_FFMPEG`. Video export (`--mp4`) also requires `ffprobe`.
- **Mixing.** [SoundCraft](https://github.com/storytold/soundcraft) for `build` and `mix` only. Set `OTOHANE_SOUNDCRAFT_BINARY` or place `soundcraft-cli` on `PATH`. See the [mix example](docs/mix.example.json).

<details>
<summary>Build the CLI</summary>

- **Build tools.** Git, a C compiler, and [rustup](https://rustup.rs/) with the [pinned toolchain](rust-toolchain.toml).

Install the compiled binary on `PATH`. After installation, audio commands require neither this repository nor Python.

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

Alignment also requires Beatrice v4 and ONNX Runtime. For the conversion script, [download the source](https://github.com/tokuiten3/otohane/releases/latest) and open its root directory.

<details>
<summary>Convert Beatrice v4 to ONNX / Install the alignment runtime</summary>

Run this conversion once from the repository root. It requires Python 3.12 and about 2 GB of free disk space. Only this conversion step uses PyTorch.

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

On Windows, use `py -3.12` and replace `bin` with `Scripts`.

Extract the [ONNX Runtime CPU archive](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) and point `ORT_DYLIB_PATH` to the versioned library under `lib`.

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

</details>

## Subtitles

`otohane align` uses Beatrice v4 and embedded `jpreprocess` to write line and sentence timings to `alignment.json` and `alignment.vtt`. It requires neither ASR, `otohane.yaml`, nor SoundCraft.

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## Editing

- `propose` selects the last complete take for each line and flags uncertain readings for review.
- `pack`, `attest`, and `reconcile` verify dropped segments and the finished mix offline.
- `voices` supports one or more speakers with `otohane.edit.v4`, while legacy `audio` uses `otohane.edit.v3`.
- `build --draft` renders an audition copy without publishing.

Save `otohane.yaml` next to your UTF-8 script and recording:

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

Run these commands in that directory. The final command uses the configured ASR provider unless you add `--asr-transcript FILE`.

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
otohane analyze . --out analysis --json
```

## Use with an AI agent

```text
Read
https://raw.githubusercontent.com/tokuiten3/otohane/main/skills/otohane/SKILL.md
Check the installation, then align finished.wav to script.txt locally. Write JSON and WebVTT to align_out. Do not upload audio or overwrite existing files.
```

## Privacy

| Command | Where audio goes |
| --- | --- |
| `align` | Local only |
| `pack asr`, `--asr-transcript FILE` | Local only unless you share the pack |
| `analyze`, `transcript`, `excerpt --from final` without `--asr-transcript` | Configured ASR provider (default: OpenAI, then Gemini) |
| `build` | Local by default. Only `OTOHANE_FINAL_ASR=on` sends the rendered voice WAV to ASR. |

- **Transcribe offline with Agent ASR.** Export a track or finished WAV with `pack asr` and pass the response through `--asr-transcript`. Follow [Agent ASR](skills/otohane/references/agent-asr.md). Obtain permission before sharing audio with a listener.

<details>
<summary>Register an OpenAI API key</summary>

To register an OpenAI API key, run the following commands and enter the key at the prompt.

macOS and Linux:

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

</details>

## Maintenance

We update otohane as our own productions require. We don’t offer individual support. For new features, submit a pull request with tests. See [CONTRIBUTING.md](.github/CONTRIBUTING.md).

## Documentation and licensing

- [Architecture](docs/architecture.md)
- [Transcription and local alignment](docs/perception-cloud.md)
- [CLI workflows](skills/otohane/SKILL.md)
- [Privacy and caches](skills/otohane/references/configuration-and-privacy.md)
- Project guides: [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](.github/CONTRIBUTING.md), [SECURITY.md](.github/SECURITY.md), [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and [CHANGELOG.md](CHANGELOG.md)

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Review [third-party terms](THIRD_PARTY.md) before redistributing models or external tools.
