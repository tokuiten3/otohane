# Subtitle Forced Alignment Workflow (`otohane align`)

Use `otohane align` when you have finished Japanese audio and its Japanese script and need accurate per-line and per-sentence-unit timestamps for subtitle generation (including translated subtitles).

## Why `otohane align` Instead of `otohane transcript`

- `otohane transcript` runs cloud ASR and binds recognized segments back to script lines. Unrecognized or overlapping lines can remain `unpositioned`, and segment ranges may span multiple lines.
- `otohane align` runs **100% locally** using the installed Beatrice v4 FP32 ONNX phoneme CTC model and embedded `jpreprocess` G2P, inserting wildcard (`*`) transitions between sentence units (`。`, `？`, `！`, `?`, `!`). It requires no cloud ASR key and no `otohane.yaml`.

Align finished audio only. If false starts or retake cues remain, a neighbouring line can stretch over them and still be reported as `aligned`.

## Prerequisites

- `otohane install --verify` passes (Beatrice v4 ONNX + CPU ONNX Runtime installed).
- FFmpeg on `PATH` (or `OTOHANE_FFMPEG`) if the input audio is not already 48 kHz mono/stereo WAV or FLAC.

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

- `--audio FILE`: Input audio (WAV/FLAC at 48 kHz mono/stereo is read directly; other formats or sample rates are converted to temporary 48 kHz mono WAV via FFmpeg).
- `--script FILE`: UTF-8 Japanese script text. Empty/whitespace lines are skipped; each non-empty line is aligned in order.
- `--out DIR`: Output directory. Writes `alignment.json` (`otohane.align.v1`). Idempotent on identical bytes; refuses to overwrite differing bytes.
- `--vtt`: Also writes `alignment.vtt` (Japanese WebVTT with monotonic, non-overlapping cues at sentence-unit granularity).
- `--star-logp FLOAT`: Wildcard log-probability between sentence units (default `-1.0`, must be finite and `<= 0.0`). Lower values (e.g., `-2.0`) penalize skipping non-script audio more strongly; higher values (e.g., `-0.5`) allow more silence/SE/ad-libs between units.
- `--json`: Prints the `alignment.json` payload to stdout.

## Output Schema (`otohane.align.v1`)

`alignment.json` contains:
- `source`: `sha256`, `sample_rate`, `channels`, `frames`, `duration_seconds`
- `script`: `sha256`, `line_count`
- `provenance`: `model`, `model_sha256`, `g2p_dictionary_sha256`, `star_logp`, `stride_seconds`
- `lines[]`:
  - `line_number` (1-based index among non-empty lines) and `source_line_number` (1-based line in the input file)
  - `text`, `status` (`"aligned"` or `"unaligned"` for purely non-phonetic lines such as punctuation-only lines)
  - `start_seconds`, `end_seconds`, `frames` (`[start_48k, end_48k]`), `score` (mean CTC frame probability)
  - `units[]`: per-sentence-unit `unit_index`, `text`, `start_seconds`, `end_seconds`, `frames`, `score`
- `summary`: `total_lines`, `aligned_lines`, `unaligned_lines`, `total_units`, `aligned_units`

## Translating into Target-Language Subtitles

`otohane` intentionally performs timing alignment only; translation is performed by the calling AI agent:

1. Run `otohane align --audio ... --script ... --out ... --vtt`.
2. Inspect `summary.unaligned_lines` and any units with unusually low `score` (e.g. `< 0.25`) or suspicious duration.
3. Translate each line/unit into the target language, keeping cue structure aligned with `lines[].units[]` (or merging very short adjacent units within the same line when appropriate for readability).
4. Write the target-language `.vtt` (or `.srt`) using the `start_seconds` / `end_seconds` values and validate:
   - Strictly monotonic, non-overlapping cues (`cue[i].end <= cue[i+1].start`).
   - Minimum/maximum cue duration and reading speed appropriate for the target language.
   - No missing lines compared to `alignment.json`.
