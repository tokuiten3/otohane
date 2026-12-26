English | [日本語](ja/setup.md)

# Setup and transcription

This guide covers machine home layout (`OTOHANE_HOME`), phoneme alignment runtime options, and optional transcription API configuration. You can skip Section 3 when running `otohane align` or offline [Agent ASR](../skills/otohane/references/agent-asr.md) (`pack asr` + `--asr-transcript`).

## 1. Machine home (`OTOHANE_HOME`) and configuration precedence

`OTOHANE_HOME` defaults to `~/.otohane` on Unix and `%LOCALAPPDATA%\otohane` on Windows. When set explicitly, it must be an absolute path.

`otohane install` creates and verifies the following paths under `OTOHANE_HOME` (exclusive creation preserves existing edits, and invalid files fail rather than falling back):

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
- Re-running `otohane install` fills missing files without overwriting invalid ones. Run `otohane install` once to initialize machine settings even when pointing environment variables directly to model and runtime paths.
- After installation, unset temporary override variables and run `otohane install --verify` for a read-only check of machine settings, configuration files, and runtime integrity.

## 3. Configure transcription (optional)

For cloud or local-server transcription (`--asr-transcript` omitted), `otohane` tries these providers by default when `~/.otohane/perception.json` is absent:

| Order | Provider | Model | Credentials |
| --- | --- | --- | --- |
| 1 | OpenAI API | `gpt-transcribe` | Store only the API key in `~/.otohane/secrets/openai.key` with mode `600`. |
| 2 | Gemini API | `gemini-4-carbon` | Install the [Gemini API CLI](https://github.com/google-gemini/gemini-api-cli) at `~/.local/bin/gemini-api` and run `gemini-api configure` to store the key in the keyring. |

On Windows, replace `~/.otohane` with `%LOCALAPPDATA%\otohane`. When `OTOHANE_HOME` is set, use that absolute path instead and update key paths inside JSON files to match. Each transcription request sends up to 24 seconds of 16 kHz mono WAV audio.

### Register an OpenAI API key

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

### Restrict to OpenAI

Google may use [unpaid service](https://ai.google.dev/gemini-api/terms#unpaid-services) submissions for product improvement and human review. Do not send confidential recordings to an unpaid Gemini tier. To allow only OpenAI, save the following file as `~/.otohane/perception.json`:

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["openai"],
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

### Use a local OpenAI-compatible server

For local transcription, run your own OpenAI-compatible server and register its URL in `~/.otohane/perception.json`. Entries in `order` are tried sequentially. The example below prefers a local server and falls back to OpenAI if it is unavailable:

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["whisper", "openai"],
  "when_unavailable": "next",
  "servers": {
    "whisper": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai-compatible",
        "asr_model": "whisper-1",
        "base_url": "http://127.0.0.1:8000/v1"
      }
    },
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

### Provider overrides

- Set `OTOHANE_PERCEPTION_SERVER` to a registered server name to restrict requests to that destination.
- Set `api_key_file` on a Gemini server entry to call the Gemini REST API directly.
- Set `OTOHANE_FINAL_ASR=on` only when you have permission to send rendered voice audio during `build`.
