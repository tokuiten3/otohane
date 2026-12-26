English | [日本語](README.ja.md)

# otohane

`otohane` is a Rust CLI that matches Japanese scripts to recordings, prepares rough edits, verifies cuts, and mixes audio with SoundCraft. Command help and diagnostics use Japanese. JSON keys and status codes use English.

- `propose` selects the last complete take for each line and flags uncertain readings for review.
- `pack`, `attest`, and `reconcile` verify dropped segments and the finished mix offline.
- `voices` supports one or more speakers with `otohane.edit.v4`, while legacy `audio` uses `otohane.edit.v3`.
- `build --draft` renders an audition copy without publishing.

## Requirements

- **Operating system.** macOS 14 or later (arm64), Linux with glibc 2.28 or later (x86_64 or aarch64), or Windows x64. Reserve at least 512 MiB of free disk space plus downloads for CPU alignment.
- **Build tools.** Git, a C compiler, and [rustup](https://rustup.rs/) with the [pinned toolchain](rust-toolchain.toml).
- **Audio and video.** [FFmpeg](https://ffmpeg.org/) on `PATH` or configured through `OTOHANE_FFMPEG`. Video export (`--mp4`) also requires `ffprobe`.
- **Mixing.** [SoundCraft](https://github.com/storytold/soundcraft) for `build` and `mix` only. Set `OTOHANE_SOUNDCRAFT_BINARY` or place `soundcraft-cli` on `PATH`. See the [mix example](docs/mix.example.json).

## Build and install

### 1. Build the CLI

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

### 2. Convert Beatrice v4 to ONNX

Run this conversion once from the repository root. It requires Python 3.12 and about 2 GB of free disk space. Only this conversion step uses PyTorch.

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

### 3. Install the alignment runtime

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

## Choose how to transcribe

- **Transcribe offline with Agent ASR.** Export a track or finished WAV with `pack asr` and pass the response through `--asr-transcript`. Follow [Agent ASR](skills/otohane/references/agent-asr.md). Obtain permission before sharing audio with a listener.
- **Use cloud APIs by default.** Without `--asr-transcript`, `otohane` sends audio to OpenAI and falls back to Gemini if OpenAI is unavailable. Review [transcription and local alignment](docs/perception-cloud.md) before processing confidential recordings.
- **Keep build checks local.** By default, `build` sends no audio and reports `out_of_scope` for script matching, which is not a pass. Set `OTOHANE_FINAL_ASR=on` only when you have permission to send the rendered voice WAV and want script matching to gate the build.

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

## Analyze a recording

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

## Align subtitles locally

`otohane align` uses Beatrice v4 and embedded `jpreprocess` to write line and sentence timings to `alignment.json` and `alignment.vtt`. It requires neither ASR nor `otohane.yaml`.

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## Documentation and licensing

- [Architecture](docs/architecture.md)
- [Transcription and local alignment](docs/perception-cloud.md)
- [CLI workflows](skills/otohane/SKILL.md)
- [Privacy and caches](skills/otohane/references/configuration-and-privacy.md)
- Project guides: [AGENTS.md](AGENTS.md), [CONTRIBUTING.md](.github/CONTRIBUTING.md), [SECURITY.md](.github/SECURITY.md), [CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md), and [CHANGELOG.md](CHANGELOG.md)

Choose [MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE). Review [third-party terms](THIRD_PARTY.md) before redistributing models or external tools.
