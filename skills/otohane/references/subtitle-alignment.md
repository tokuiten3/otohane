# Align subtitles locally with `otohane align`

Use `otohane align` when you have finished Japanese audio and its Japanese script and need per-line and per-sentence-unit timestamps for subtitles, including translated subtitles.

## Choosing between `otohane align` and `otohane transcript`

- `otohane transcript` uses configured ASR or a local `--asr-transcript` response and matches recognized segments back to script lines. Unrecognized or overlapping lines can remain `unpositioned`, and segment ranges may span multiple lines.
- `otohane align` takes `--audio` and `--script` directly and force-aligns locally with the installed Beatrice v4 FP32 ONNX phoneme CTC model and embedded `jpreprocess` G2P, inserting wildcard (`*`) transitions between sentence units (`。`, `？`, `！`, `?`, `!`).

Align finished audio only. If false starts or retake cues remain, a neighboring line can stretch across them and still report `aligned`.

## Prerequisites

- `otohane doctor` reports `capabilities.align.ready: true` (Beatrice v4 ONNX and CPU ONNX Runtime installed and verified via `otohane install --verify`).
- FFmpeg is required during initial `otohane install` preflight; once installed, `otohane align` reads 48 kHz mono or stereo WAV and FLAC directly and invokes FFmpeg (`$OTOHANE_HOME/config.toml` `[paths].ffmpeg`, `OTOHANE_FFMPEG`, or `PATH`) only for other formats or sample rates.

## Command

```sh
otohane align \
  --audio finished_track.wav \
  --script script_ja.txt \
  --out align_out \
  --vtt \
  --json
```

### Options

- `--audio FILE` sets the input audio. 48 kHz mono or stereo WAV and FLAC files are read directly. Other formats or sample rates are converted to a temporary 48 kHz mono WAV through FFmpeg.
- `--script FILE` sets the UTF-8 Japanese script text. Empty and whitespace-only lines are skipped, and each remaining line is aligned in order.
- `--out DIR` sets the output directory and writes `alignment.json` (`otohane.align.v1`). Re-running is idempotent on identical bytes and refuses to overwrite differing bytes.
- `--vtt` also writes `alignment.vtt` as Japanese WebVTT with monotonic, non-overlapping cues at sentence-unit granularity.
- `--star-logp FLOAT` sets the wildcard log-probability between sentence units (default `-1.0`, must be finite and `<= 0.0`). Lower values (for example `-2.0`) penalize skipping non-script audio more strongly. Higher values (for example `-0.5`) allow more silence, sound effects, or ad-libs between units.
- `--json` prints the `alignment.json` payload to stdout.

## Output schema (`otohane.align.v1`)

`alignment.json` contains these top-level fields:

- `source`: `sha256`, `sample_rate`, `channels`, `frames`, `duration_seconds`
- `script`: `sha256`, `line_count`
- `provenance`: `model`, `model_sha256`, `g2p_dictionary_sha256`, `star_logp`, `stride_seconds`
- `lines[]`:
  - `line_number` (1-based index among non-empty lines) and `source_line_number` (1-based line in the input file)
  - `text` and `status` (`"aligned"`, or `"unaligned"` for purely non-phonetic lines such as punctuation-only lines)
  - `start_seconds`, `end_seconds`, `frames` (`[start_48k, end_48k]`), and `score` (mean CTC frame probability)
  - `units[]` containing per-sentence-unit `unit_index`, `text`, `start_seconds`, `end_seconds`, `frames`, and `score`
- `summary`: `total_lines`, `aligned_lines`, `unaligned_lines`, `total_units`, `aligned_units`

## Translate into target-language subtitles

`otohane` performs timing alignment only. The calling agent handles translation:

1. Run `otohane align --audio ... --script ... --out ... --vtt`.
2. Inspect `summary.unaligned_lines` and any units with an unusually low `score` (for example `< 0.25`) or suspicious duration.
3. Translate each line or unit into the target language, keeping cue structure aligned with `lines[].units[]` (or merging very short adjacent units within the same line when needed for readability).
4. Write the target-language `.vtt` or `.srt` file using the `start_seconds` and `end_seconds` values and verify three conditions:
   - Cues are strictly monotonic and non-overlapping (`cue[i].end <= cue[i+1].start`).
   - Minimum and maximum cue durations and reading speed fit the target language.
   - No lines are missing compared to `alignment.json`.
