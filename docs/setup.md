English | [日本語](ja/setup.md)

# Setup and transcription

This guide covers machine home layout (`OTOHANE_HOME`), phoneme alignment runtime options, and optional transcription API configuration. You can skip Section 3 when running `otohane align` or offline [Agent ASR](../skills/otohane/references/agent-asr.md) (`pack asr` + `--asr-transcript`).

## 1. Machine home (`OTOHANE_HOME`) and configuration precedence

`OTOHANE_HOME` defaults to `~/.otohane` on Unix and `%LOCALAPPDATA%\otohane` on Windows. When set explicitly, it must be an absolute path.

`otohane install` creates and verifies the following paths under `OTOHANE_HOME` (existing files keep your edits, and an invalid file is reported as an error):

- `machine.json`: machine-level settings, including `work.se_catalog` for the sound-effect library path.
- `config/vocabulary.toml`: vocabulary and reading rules.
- `config/editing-profile.v1.json`: default editing profile values.
- `secrets/`: private ASR API keys (such as `openai.key`, mode `600` on Unix).
- `runtime/`: SHA-256 verified Beatrice v4 FP32 ONNX model and CPU ONNX Runtime shared library.

Configuration resolves in this order (highest precedence first):

1. Per-work overrides in `otohane.profile.toml` (created by `otohane config init --preset default|narration|podcast|vocal`; inspect keys with `otohane config schema --json`)
2. Machine overrides under `$OTOHANE_HOME/config/`
3. Embedded defaults compiled into the binary (`crates/foundation/resources/`)

## 2. Install the alignment runtime

Register the Beatrice v4 FP32 model and ONNX Runtime during installation. Convert the [pinned revision](../THIRD_PARTY.md) in a Python 3.12 environment with `scripts/export_beatrice_onnx.py` by following the [README install steps](../README.md#install), or fetch pre-built artifacts from an allowed URL below.

### Local paths

- Set `OTOHANE_CTC_ONNX_DIR` to a trusted directory containing `model.onnx` and `model-manifest.json`.
- Set `ORT_DYLIB_PATH` to the CPU shared library (`libonnxruntime.1.26.0.dylib` on macOS, `libonnxruntime.so.1.26.0` on Linux, `onnxruntime.dll` on Windows x64).

### Verified remote downloads

To fetch artifacts from an allowed host, append both `_URL` and `_SHA256` to each of `OTOHANE_CTC_ONNX`, `OTOHANE_CTC_MANIFEST`, and `OTOHANE_ORT`:

- Only allowed GitHub Releases or Hugging Face HTTPS hosts are accepted.
- Provide independently verified 64-character lowercase hex SHA-256 digests.
- Local paths take precedence over download URLs and can also be paired with external SHA-256 digests.

### Activation and verification

- `otohane install` validates artifacts before activating a new generation. If validation fails, the current generation remains active.
- Re-running `otohane install` fills in missing files and leaves existing files unchanged.
- `otohane install` copies the files named by `OTOHANE_CTC_ONNX_DIR` and `ORT_DYLIB_PATH` into `runtime/`, and every other command uses that registered copy. Unset both variables after installation.
- Run `otohane install --verify` for a read-only check of machine settings, configuration files, and runtime integrity.

## 3. Configure transcription (optional)

To transcribe with a cloud API or a local OpenAI-compatible server (`--asr-transcript` omitted), first register the destination in `~/.otohane/perception.json`.

- `when_unavailable` controls transient network, 5xx, and 429 failures. `"fail"` (the default) stops with the error, and `"next"` tries the next server in `order`. Key, authentication, quota, and safety errors stop the command under either setting.
- OpenAI and Gemini entries call their REST APIs with the key in `api_key_file` (mode `600` or `400` on Unix). Each request sends up to 24 seconds of 16 kHz mono WAV audio.
- On Windows, or when `OTOHANE_HOME` is set, save `perception.json` in that machine home and replace `~/.otohane` in each `api_key_file` with its absolute path (escape backslashes as `\\` in JSON).

### Register an API key

OpenAI example (for Gemini, save as `gemini.key`):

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

### Configure OpenAI

Save `~/.otohane/perception.json`:

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["openai"],
  "when_unavailable": "fail",
  "servers": {
    "openai": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai",
        "asr_model": "gpt-transcribe",
        "api_key_file": "~/.otohane/secrets/openai.key"
      }
    }
  }
}
```

### Configure Gemini

Google may use [unpaid service](https://ai.google.dev/gemini-api/terms#unpaid-services) submissions for product improvement and human review. Use a paid tier or another provider for confidential recordings.

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["gemini"],
  "when_unavailable": "fail",
  "servers": {
    "gemini": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "gemini",
        "asr_model": "gemini-4-carbon",
        "api_key_file": "~/.otohane/secrets/gemini.key"
      }
    }
  }
}
```

Gemini 3 and later also accept `thinking_level` (`minimal`, `low`, `medium`, or `high`; default `low`).

### Use a local OpenAI-compatible server

For local transcription, run your own OpenAI-compatible server and register its URL in `~/.otohane/perception.json`. With only this server registered, audio goes to that URL alone:

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["whisper"],
  "when_unavailable": "fail",
  "servers": {
    "whisper": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai-compatible",
        "asr_model": "whisper-1",
        "base_url": "http://127.0.0.1:8000/v1"
      }
    }
  }
}
```

### Provider overrides

- Set `OTOHANE_PERCEPTION_SERVER` to a registered server name to restrict requests to that destination.
- Set `OTOHANE_FINAL_ASR=on` only when you have permission to send rendered voice audio during `build`.
