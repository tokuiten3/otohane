English | [日本語](ja/perception-cloud.md)

# Transcription and local alignment

You can skip API setup when running `otohane align` or when passing an [ASR pack response](../skills/otohane/references/agent-asr.md) with `--asr-transcript`. Local phoneme CTC alignment and reading analysis run through a short-lived Rust CPU ONNX Runtime worker and the embedded `jpreprocess` dictionary.

`otohane` does not download transcription models or start transcription servers.

## Configure transcription

Without a configuration file, `otohane` tries these providers in order:

| Order | Provider | Model | Credentials |
| --- | --- | --- | --- |
| 1 | OpenAI API | `gpt-transcribe` | Store only the API key in `~/.otohane/secrets/openai.key` with mode `600`. |
| 2 | Gemini API | `gemini-4-carbon` | Install the [Gemini API CLI](https://github.com/google-gemini/gemini-api-cli) at `~/.local/bin/gemini-api` and run `gemini-api configure` to store the key in the keyring. |

On Windows, replace `~/.otohane` with `%LOCALAPPDATA%\otohane`. When `OTOHANE_HOME` is set, use that absolute path instead and update any key paths inside JSON files to match. Each transcription request sends up to 24 seconds of WAV audio.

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

For local transcription, install and run your own OpenAI-compatible server, then register its URL in `~/.otohane/perception.json`. Entries in `order` are tried sequentially. The example below prefers a local server and falls back to OpenAI if it is unavailable:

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
- Set `api_key_file` on a Gemini server entry to call the Gemini REST API instead of the `gemini-api` CLI.
- Set `OTOHANE_FINAL_ASR=on` only when you have permission to send rendered voice audio during `build`.

## Install the alignment runtime

Neither the Beatrice v4 FP32 weights nor ONNX Runtime ships with `otohane`. Convert the [pinned revision](../THIRD_PARTY.md) in a separate Python environment with `scripts/export_beatrice_onnx.py` by following the [build and conversion steps](../README.md).

### Local paths

- Set `OTOHANE_CTC_ONNX_DIR` to a trusted directory containing `model.onnx` and `model-manifest.json`.
- Set `ORT_DYLIB_PATH` to the CPU shared library (`onnxruntime.dll` on Windows x64).

### Verified remote downloads

To fetch artifacts from an allowed host, append both `_URL` and `_SHA256` to each of `OTOHANE_CTC_ONNX`, `OTOHANE_CTC_MANIFEST`, and `OTOHANE_ORT`.

- Only allowed GitHub Releases or Hugging Face HTTPS hosts are accepted.
- Provide independently verified 64-character lowercase hex SHA-256 digests.
- Local paths take precedence over download URLs and can also be paired with external SHA-256 digests.

### Activation and verification

- `otohane install` validates artifacts before activating a new generation. If validation fails, the current generation remains active.
- Installation creates `machine.json`, `config/vocabulary.toml`, `config/editing-profile.v1.json`, and `secrets/` under the machine home. Setting direct model and runtime paths does not initialize machine settings.
- Re-running `otohane install` fills missing files without replacing invalid ones.
- After installation, unset the override environment variables and run `otohane install --verify` for a read-only check of both machine settings and the alignment runtime.
