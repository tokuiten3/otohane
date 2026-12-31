English | [日本語](ja/setup.md)

# Setup, configuration, and SE libraries

This guide covers everything needed to set up `otohane` from scratch: machine home (`$OTOHANE_HOME/config.toml`), phoneme alignment runtime installation, `otohane doctor`, work configuration (`otohane.yaml`, external profiles, presets, and all effective parameters), four-stage hashes and `decisions/`, N=1 independent track publication, and progressive SE library adoption.

You can skip Section 3's ASR provider setup when running `otohane align` or offline [Agent ASR](../skills/otohane/references/agent-asr.md) (`pack asr` + `--asr-transcript`).

## Preparing audio takes

No credentials or alignment model are needed for `audio inspect`, `audio compare`, `audio loop-check`, `audio trim`, `se brief` or `se import`. Use mono or stereo WAV, 8–384 kHz, up to 32 million interleaved samples. Trim accepts seconds, rounds ties to even and writes a new PCM24 file. Linear fades must be zero or at least two frames and cannot overlap.

## 1. Machine home (`OTOHANE_HOME`) and configuration hierarchy

`OTOHANE_HOME` defaults to `~/.otohane` on macOS/Linux and `%LOCALAPPDATA%\otohane` on Windows. When set explicitly, it must be an absolute path.

`otohane install` creates and verifies the machine home layout without overwriting existing user edits:

- `config.toml` (`schema = "otohane.machine.v1"`): tool paths (`ffmpeg`, `soundcraft`, `default_se_library`) and ASR provider routing.
- `secrets/`: private API key files (for example `openai.key`, mode `600` or `400` on Unix).
- `runtime/`: SHA-256 verified Beatrice v4 FP32 ONNX model (`model.onnx`, `model-manifest.json`) and CPU ONNX Runtime shared library.

Across a machine and a work directory, `otohane` keeps configuration and decisions in four clean layers:

1. **`$OTOHANE_HOME/config.toml` (`otohane.machine.v1`)** — machine tools, default SE library path, and ASR providers.
2. **`WORK/otohane.yaml` (`otohane.work.v1`)** — work inputs, cast, tracks, SE config, preset, optional single-level `extends:` external profile (`otohane.profile.v1`), and work-level overrides.
3. **`WORK/se_labels.yaml` (`otohane.se-labels.v1`)** — per-work SE label bindings (`path:` direct WAV files or `asset:`/`patterns:` library references; `otohane se resolve` resolves library `sounds` into `asset:`/`patterns:` bindings in `se_labels.yaml`).
4. **`WORK/decisions/<track>.json` (`otohane.decisions.v1`)** — human/QC editorial state (`ledger`, `se_overrides`, `script_bindings`, `accepted_findings`, `heard_lines`). Never overwritten by `otohane init` or re-imports.

## 2. Install and verify the phoneme alignment runtime

All alignment commands (`analyze`, `align`, `transcript`, `excerpt --from final`, `build`) use a local CPU Beatrice v4 FP32 ONNX phoneme CTC model and embedded `jpreprocess` dictionary. No Python interpreter or PyTorch runs during audio commands.

### Pinned runtime release (online)

`otohane install` downloads `model.onnx` and `model-manifest.json` (Apache-2.0) from the pinned `tokuiten3/otohane` `runtime-beatrice-v4` release and CPU [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) (MIT) directly from the official `microsoft/onnxruntime` `v1.26.0` GitHub Release, verifying SHA-256 checksums for every artifact:

```sh
otohane install --json
otohane doctor --json
```

`otohane install` verifies SHA-256 checksums before activating a new generation under `$OTOHANE_HOME/runtime/` (if verification fails, the previous generation remains active). Re-running `otohane install` fills in missing files without clobbering existing configuration.

### Offline installation (`--onnx-dir` and `--ort-lib`)

To install from local files without network access, pass `--onnx-dir` (a directory containing `model.onnx` and `model-manifest.json`) and `--ort-lib` (CPU [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) shared library or archive):

macOS and Linux:

```sh
# macOS: libonnxruntime.1.26.0.dylib | Linux: libonnxruntime.so.1.26.0
otohane install --offline \
  --onnx-dir /path/to/beatrice-onnx \
  --ort-lib /path/to/libonnxruntime.1.26.0.dylib \
  --json

otohane install --verify --json
```

Windows PowerShell:

```powershell
otohane.exe install --offline `
  --onnx-dir C:\tools\beatrice-onnx `
  --ort-lib C:\tools\onnxruntime\lib\onnxruntime.dll `
  --json

otohane.exe install --verify --json
```

`otohane install` copies the verified files into `$OTOHANE_HOME/runtime/`, and all other commands read from that registered copy. (`OTOHANE_CTC_ONNX_DIR` and `ORT_DYLIB_PATH` are also accepted by `install` if you prefer environment variables; unset them after installation.)

### Custom verified remote downloads

To fetch artifacts from your own GitHub Releases or Hugging Face mirror, set both `_URL` and `_SHA256` (64-character lowercase hex digest) for each of `OTOHANE_CTC_ONNX`, `OTOHANE_CTC_MANIFEST`, and `OTOHANE_ORT`. Only allowed GitHub Releases and Hugging Face HTTPS hosts are accepted. Local `--onnx-dir` / `--ort-lib` flags take precedence over URLs and can be paired with `_SHA256` digests.

### Self-conversion from Hugging Face (developers / offline builders)

If you want to export `model.onnx` and `model-manifest.json` yourself from the [pinned upstream revision](../THIRD_PARTY.md), run `scripts/export_beatrice_onnx.py` once in a disposable Python 3.12 environment (requires ~2 GB temporary space; the runtime needs ~512 MiB once registered):

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 \
  config.json model.safetensors preprocessor_config.json vocab.json \
  --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 \
  --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

Then register `../beatrice-onnx` together with CPU ONNX Runtime v1.26.0 using the offline `otohane install --offline --onnx-dir ... --ort-lib ...` command above. The Python environment can be deleted afterwards.

### Check readiness with `otohane doctor`

Run `otohane doctor` at any time to check every dependency (`config_toml`, `onnx_runtime`, `ffmpeg`, `ffprobe`, `soundcraft`, `asr`, `default_se_library`) grouped by capability (`align`, `edit`, `render`):

```sh
otohane doctor --json
```

- `align`: requires `onnx_runtime` (and `ffmpeg` for non-48 kHz WAV/FLAC inputs).
- `edit`: adds `ffmpeg` (plus `ffprobe` for `--mp4` packs) and either configured `asr` or offline `pack asr` + `--asr-transcript`.
- `render`: adds `soundcraft` (`soundcraft-cli`) for `build` and `mix`.

## 3. Machine configuration (`$OTOHANE_HOME/config.toml`)

`$OTOHANE_HOME/config.toml` uses `schema = "otohane.machine.v1"` (inspect the full schema with `otohane config schema --kind machine --json`). Unknown keys are rejected immediately.

```toml
schema = "otohane.machine.v1"

[paths]
# All entries are optional; relative paths resolve from $OTOHANE_HOME and `~` is expanded.
ffmpeg = "/opt/homebrew/bin/ffmpeg"
soundcraft = "/usr/local/bin/soundcraft-cli"
default_se_library = "se/library.yaml"

[asr]
# Order of provider names tried when `--asr-transcript` is omitted.
order = ["openai"]
# "fail" (default): stop on error.
# "next": fall through only on transient network, 5xx, or 429 errors.
# Key, authentication, quota, and safety errors stop under either setting.
when_unavailable = "fail"

[asr.providers.openai]
provider = "openai"              # "openai" | "gemini" | "openai-compatible"
model = "gpt-transcribe"
api_key_file = "secrets/openai.key"

# [asr.providers.gemini]
# provider = "gemini"
# model = "gemini-4-carbon"
# api_key_file = "secrets/gemini.key"
# thinking_level = "low"         # gemini only: "minimal" | "low" | "medium" | "high"

# [asr.providers.local_whisper]
# provider = "openai-compatible"
# model = "whisper-1"
# base_url = "http://127.0.0.1:8000/v1"   # openai-compatible only (api_key_file optional)
```

### Register an API key

OpenAI and Gemini entries call their REST APIs directly with the key stored in `api_key_file` (mode `600` or `400` on Unix; Windows supports UTF-8 with or without BOM and CRLF). Each request sends at most 24 seconds of 16 kHz mono WAV audio.

macOS and Linux (for Gemini, save as `gemini.key`):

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

> **Privacy note for Gemini:** Google may use [unpaid service](https://ai.google.dev/gemini-api/terms#unpaid-services) submissions for product improvement and human review. For confidential recordings, use a paid tier, OpenAI, a local OpenAI-compatible server, or offline `pack asr` + `--asr-transcript`.

### Configure OpenAI, Gemini, or a local OpenAI-compatible server

- **OpenAI:** set `provider = "openai"`, `model`, and `api_key_file`. Do not set `base_url` or `thinking_level`.
- **Gemini:** set `provider = "gemini"`, `model`, `api_key_file`, and optional `thinking_level` (`"minimal"`, `"low"`, `"medium"`, or `"high"`). Do not set `base_url`.
- **Local OpenAI-compatible server:** run your own server (for example on `http://127.0.0.1:8000/v1`), set `provider = "openai-compatible"`, `model`, and `base_url` (`api_key_file` is optional). When only a local server is listed in `asr.order`, audio never leaves the machine.

### Environment variables

Formal runtime environment variables:

- `OTOHANE_HOME`: absolute path to machine home (defaults to `~/.otohane` on Unix, `%LOCALAPPDATA%\otohane` on Windows).
- `OTOHANE_TEMP_ROOT`: absolute path for temporary scratch files and build caches (defaults to `$TMPDIR/otohane`, or `~/.cache/otohane` on Linux when `TMPDIR` is unset). Never stores editorial state or published outputs.
- `OTOHANE_BUILD_CACHE=off`: disables rendered voice and measurement caching.

Optional command-time overrides:

- Tool binaries resolve in order: `OTOHANE_FFMPEG` / `OTOHANE_SOUNDCRAFT_BINARY`, then `$OTOHANE_HOME/config.toml` `[paths].*`, then `PATH`.
- `OTOHANE_PERCEPTION_SERVER`: restricts ASR requests to a single named entry under `[asr.providers]` in `config.toml`.
- Final rendered-voice ASR during `build` is controlled strictly by the explicit CLI flag `otohane build ... --final-asr` (never by an environment variable).

## 4. Work configuration (`otohane.yaml`), presets, and effective parameters

See the full annotated sample files: [work.example.yaml](work.example.yaml) (`otohane.work.v1`) and [profile.example.toml](profile.example.toml) (`otohane.profile.v1`).

### Quick bootstrap with `otohane init`

```sh
# 1. Create a self-contained runnable example work (with synthetic WAVs + Level 1 SE)
otohane init demo --example --json
otohane check demo --json

# 2. Or initialize an existing directory containing script/*.txt and recording/*.wav
otohane init my_work --work-id my_work --preset narration --json
otohane config show my_work --json
otohane config validate my_work --json
```

`otohane init` refuses to overwrite an existing `otohane.yaml` and never touches `decisions/`.

### Resolution order and merge rules

Effective work settings resolve in strictly one direction (highest precedence first):

1. Explicit fields in `WORK/otohane.yaml` (`schema: otohane.work.v1`)
2. External shared profile referenced by `extends:` (`schema = "otohane.profile.v1"`, single-level inheritance only; allowed sections: `[analysis]`, `[editing]`, `[qc]`; relative paths resolve from the file declaring them)
3. Built-in `preset:` (`default`, `narration`, `dialogue`, `asmr`)
4. Binary built-in defaults (compiled in memory; no default files are unpacked into `/tmp` or `$OTOHANE_HOME/config/`)

Merge rules:

- **Maps** (`analysis.reading_aliases`): merged per key (higher precedence overrides matching keys).
- **Arrays** (`analysis.retake_markers`, `analysis.nonverbal.*`): explicit specification replaces the entire array.
- **Validation:** unknown keys, type mismatches, and non-finite numbers fail immediately (`deny_unknown_fields`).

Use `config` subcommands to inspect schemas, resolved values, and exact provenance:

```sh
otohane config schema --kind work --json        # work | profile | machine | se-library | se-labels
otohane config show . --json                    # resolved effective settings + config_sha256
otohane config explain . editing.fade --json    # trace exact origin (default/preset/profile/work)
otohane config validate . --json                # validate schema and settings
```

### Effective presets

Every preset parameter is wired directly into the engine and verified by output-difference tests:

| Preset | Differences from `default` | Notes |
| --- | --- | --- |
| `default` | Baseline defaults (see table below) | No pause clamping; `long_wait_s: 5.0` |
| `narration` | `analysis.long_wait_s: 3.0`, `editing.pause: { min_s: 0.35, max_s: 0.80 }`, `editing.fade.quiet_crossfade_ms: 80.0` | Tighter narration pacing and slightly shorter quiet crossfade |
| `dialogue` | `analysis.long_wait_s: 3.0`, `editing.pause: { min_s: 0.20, max_s: 0.65 }`, `editing.fade.cut_in_ms: 35.0`, `editing.fade.cut_out_ms: 50.0` | Brisker conversational turn-taking and sharper cut fades |
| `asmr` | `editing.fade.nondialogue_crossfade_ms: 200.0` (protection radius `100.0 ms`) | Sole difference from `default` is the longer non-dialogue crossfade |

### Full effective parameter reference

| Key | Unit | Default | Valid range / values | Hash stage | Effect |
| --- | --- | --- | --- | --- | --- |
| `analysis.long_wait_s` | s | `5.0` | `[0.5, 600.0]` | `analysis` | Long silence/wait gap threshold (`round(long_wait_s * sample_rate)` frames) |
| `analysis.asr_prompt` | string | `null` | non-empty or `null` | `analysis` | Shared verbatim ASR prompt passed to any configured ASR provider |
| `analysis.retake_markers` | string[] | built-in Japanese markers | non-empty unique strings | `analysis` | Spoken retake cue phrases recognized during analysis |
| `analysis.reading_aliases` | map | `{}` | `{ surface: { kana: replacement } }` | `analysis` | Custom pronunciation overrides for phoneme alignment |
| `analysis.nonverbal.labels` | string[] | `[]` | non-empty strings | `analysis` | Script labels classified as non-lexical performance |
| `analysis.nonverbal.cues` | string[] | `[]` | non-empty strings | `analysis` | Stage/performance cue strings for non-lexical sounds |
| `analysis.nonverbal.tokens` | string[] | `[]` | non-empty strings | `analysis` | Transcript tokens treated as non-lexical vocalizations |
| `analysis.nonverbal.patterns` | regex[] | `[]` | valid anchored regexes | `analysis` | Regex patterns matched against non-lexical tokens |
| `editing.pause.min_s` | s | `null` | `>= 0.0` (paired with `max_s`) | `build` | Minimum pause clamp on discontinuous edits (`null` = disabled) |
| `editing.pause.max_s` | s | `null` | `>= min_s` (paired with `min_s`) | `build` | Maximum pause clamp on discontinuous edits (`null` = disabled) |
| `editing.fade.cut_in_ms` | ms | `48.0` | `[0.0, 5000.0]` | `build` | Fade-in duration at hard cut starts |
| `editing.fade.cut_out_ms` | ms | `68.0` | `[0.0, 5000.0]` | `build` | Fade-out duration at hard cut ends |
| `editing.fade.quiet_crossfade_ms` | ms | `96.0` | `[0.0, 5000.0]` | `build` | Crossfade length at quiet seams |
| `editing.fade.nondialogue_crossfade_ms` | ms | `181.0` | `[0.0, 5000.0]` | `build` | Crossfade length for non-dialogue seams; protection radius scales as `ceil(value / 2.0)` ms (fixed `3.0 ms` declick) |
| `editing.fade.sounding_crossfade_ms` | ms | `7.0` | `[0.0, 5000.0]` | `build` | Short crossfade length when audio is sounding across a seam |
| `editing.voice.target_lufs` | LUFS | `null` | `[-60.0, -6.0]` or `null` | `build` | Absolute output loudness target for N=1 independent publication (`null` = cross-track `GainPlan`) |
| `editing.voice.overlay_gain_db` | dB | `0.0` | `[-144.0, 0.0]` | `build` | Attenuation for `role=overlay` and sustained voice beds (overridable per track via `tracks[].overlay_gain_db`) |
| `editing.se.continuous_onset` | enum | `allow_unmasked` | `allow_unmasked`, `require_voice_overlap` | `build` | Whether continuous SE start/switch/stop requires overlapping speech or performance |
| `qc.local_voice_diff_lu` | LU | `6.0` | `[-60.0, 60.0]` | `qc` | Local loudness difference threshold inside a track |
| `qc.cross_track_diff_lu` | LU | `6.0` | `[0.0, 60.0]` | `qc` | Cross-track loudness difference threshold |

### Four-stage hashes and `decisions/<track>.json`

`otohane` computes four staged hashes so downstream changes never invalidate unrelated upstream work:

| Stage hash | Covered inputs |
| --- | --- |
| `analysis_hash` | `work_id`, `cast`, track `script` + recording dialogue fingerprint, `audio.{edit,marker}`, `recording.marker_detection`, `analysis.*`, active ASR identity |
| `edit_hash` | `analysis_hash` + `decisions.ledger` + `decisions.script_bindings` |
| `build_hash` | `edit_hash` + `audio.{processed,delivery,reference_lufs,recording_session}` + `recording.mute` + `editing.*` + `se.labels` + resolved SE library asset SHAs + `decisions.se_overrides` + frozen `gain-reference.json` |
| `qc_hash` | `build_hash` + `qc.*` |

`WORK/decisions/<track>.json` (`schema: "otohane.decisions.v1"`) separates editorial state into four isolated sections:

- `ledger`: edit ledger (`segments`, `allocations`, speaker lanes) → affects `edit_hash`.
- `se_overrides`: per-placement SE gain/pan adjustments (keyed by `{id=...}` anchor or stable placement key with label and context fingerprint) → affects `build_hash` only.
- `script_bindings`: `recording_dialogue_sha256` (recording-time dialogue fingerprint) + `line_ids` / `se_ids` ID maps (`se_ids` resolves `se_overrides` targets) → affects `analysis_hash` / `edit_hash`.
- `accepted_findings` / `heard_lines`: review finding acceptances (`finding_id`, `fingerprint`, `reason`) and heard-line attributions → **excluded from `build_hash`** so approving a review finding never invalidates the build.

`references` and unused entries in `$OTOHANE_HOME/config.toml` are also excluded from all stage hashes.

### N=1 independent track publication (`target_lufs` and `gain-reference.json`)

- **When `editing.voice.target_lufs` is set (for example `-23.0`):** tracks can be analyzed, edited, and published independently one track at a time (N=1). On the first published track, `otohane` freezes `<output>/.otohane/gain-reference.json` (`otohane.gain-reference.v1`) with `{ voice_median_lufs, output_lufs, peak_ceiling_dbfs: -1.0 }`. Every subsequent track renders to the frozen `output_lufs`. If applying `output_lufs - track_lufs` would push the track peak above `peak_ceiling_dbfs`, `build` stops with `gain_reference_unreachable` instead of silently attenuating and drifting loudness across tracks. Changing the frozen reference requires explicitly rebuilding all published tracks.
- **When `editing.voice.target_lufs` is `null`:** `otohane` uses the standard multi-track `GainPlan` across all tracks together.
- **Single-speaker `audio:` sugar:** tracks configured with `audio:` are normalized internally to `voices: { solo: ... }` while preserving single-speaker track-median loudness measurement. Multi-speaker `voices:` tracks normalize per `recording_session` normal-speech reference (or explicit `reference_lufs`).

## 5. Progressive SE library guide

Adopt sound effects incrementally—only add structure when your production needs it.

### Level 0: No SE (zero configuration)

If your script has no `[SE: ...]` cues, omit the `se:` section in `otohane.yaml`. No `se_labels.yaml` or SE library is needed.

### Level 1: Direct file paths in `se_labels.yaml`

For works with a handful of WAV sound effects, map script labels directly to local WAV files using `path:` in `se_labels.yaml` (`schema: otohane.se-labels.v1`, see [se-labels.example.yaml](se-labels.example.yaml)). SE library and label assets (`se index`, `se check`, and Level 1 `path:`) require WAV files:

```yaml
# otohane.yaml
se:
  labels: se_labels.yaml
```

```yaml
# se_labels.yaml
schema: otohane.se-labels.v1
labels:
  クリック:
    path: se/click.wav
    gain_db: -6.0
    spatial_role: center
```

`otohane init --example` creates a ready-to-run Level 1 work automatically. Each binding also accepts `range_s: [start, end]` (or `source_start_s` / `source_end_s`), `patterns`, `gain_reference_lufs`, timing gap controls (`after_voice_gap_s`, `after_se_gap_s`, `end_post_roll_s`, `default_length_s`, `repeat_gap_s`), `allow_nonverbal_overlap`, and physical conflict keys (`target`, `site`, `object`).

### Level 2: Reusable SE library (`otohane.se-library.v1`)

To share hundreds of sound effects across multiple works with SHA-256 verification and automatic script resolution:

1. **Index an audio directory into a library manifest and `assets.yaml`:**

```sh
otohane se index ./se_packs --out ./se_lib/library.yaml --json
```

Re-running `se index` updates changed files while preserving existing asset IDs and `category` tags.

2. **Add `sounds.yaml` (required for automatic `se resolve`) and optional `categories` / `loudness_reference_lufs`:**

`otohane se index` only creates `assets.yaml`; automatic label resolution with `otohane se resolve` requires `sounds:` mappings in `sounds.yaml` (or inline in `library.yaml`). Edit `library.yaml` (see [se-library.example.yaml](se-library.example.yaml)) to define human-readable `categories:` (the sole source of truth for category display labels), optional library-wide `loudness_reference_lufs`, and `sounds: sounds.yaml` mapping Japanese cue `names` to assets/ranges/patterns and `review_state`.

3. **Validate the library (paths, audio headers, SHA-256 digests, sound definitions):**

```sh
otohane se check ./se_lib/library.yaml --json
```

4. **Point your work (or machine default) to the library and resolve script cues into a draft file:**

Reference `se.libraries: [../se_lib/library.yaml]` in `otohane.yaml` (or set `paths.default_se_library` in `$OTOHANE_HOME/config.toml`), then write resolved `asset:`/`patterns:` bindings to a separate draft file (such as `se_labels.resolved.yaml`) rather than overwriting an existing `se_labels.yaml`:

```sh
otohane se resolve . --out se_labels.resolved.yaml --json
```

`otohane se resolve --out` refuses to overwrite an existing file unless `--force` is passed. Inspect `resolved_count`, `unresolved`, `unheard`, and `warnings` (for example, if loaded libraries have 0 `sounds` entries), diff `se_labels.resolved.yaml` against any existing manual `se_labels.yaml`, and merge or adopt changes intentionally.

5. **Audition SE placements at stepped gain offsets and record verdicts:**

```sh
otohane se audition . --out audition_out --steps -6,0,6 --json
# After listening, record owner verdicts into a cache file:
otohane se audition . --out audition_out --steps -6,0,6 \
  --cache se-audition-cache.json --record-verdict verdict.json --json
```

### Loudness reference precedence, review states, and physical conflicts

- **`gain_reference_lufs` precedence (highest first):**
  1. `se_labels.yaml` binding `gain_reference_lufs`
  2. `sounds.yaml` entry `gain_reference_lufs`
  3. `library.yaml` manifest `loudness_reference_lufs`
  4. None (apply `gain_db` directly without reference-LUFS compensation)
- **`review_state` (`unheard` / `heard` / `rejected`):**
  - `unheard` (the default for new library sounds): produces warnings in `otohane se check` and is listed under `unheard` in `otohane se resolve` output until reviewed and updated to `heard`. Build-time SE audition gating is enforced separately via `otohane se audition` + `otohane check --require-se-audition`.
  - `heard`: reviewed library sound (cleared of `se check` / `se resolve` unheard warnings).
  - `rejected`: skipped by `otohane se resolve`.
- **Physical conflict detection (`target`, `site`, `object`):**
  Declare `object` (and optionally `target` / `site`) on related continuous and one-shot sounds. `check` and `build` detect overlapping cues that share the same physical `object`, `target`/`site`, or identical asset SHA-256 and raise `se_stream_conflict`.
