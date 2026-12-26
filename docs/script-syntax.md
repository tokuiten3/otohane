English | [日本語](ja/script-syntax.md)

# Japanese `.txt` Script Syntax Reference

`otohane` parses UTF-8 Japanese `.txt` scripts directly for single-speaker (`u2`) and multi-speaker (`u2m`) productions, and also accepts compiled `otohane.script.v1` JSON/YAML files. Run `otohane script inspect` to inspect parsed structure without an alignment model or audio files.

## 1. Mode selection (`u2` vs `u2m`)

The parser determines mode strictly from the `cast` map in `otohane.yaml` (or `--cast` passed to `otohane script inspect`):

| `cast` entries | Mode | Active speaker behavior |
| --- | --- | --- |
| Omitted or 1 speaker | `u2` | Single speaker (`solo`, or the sole `cast` ID). `：` in lines is treated as ordinary dialogue text. |
| 2 or more speakers | `u2m` | Multi-speaker dialogue. Speaker headers (`葵：...`) switch the active speaker. |

`otohane` never guesses speaker IDs from colons in the text. When `otohane script inspect` is run without `--work` or `--cast`, it parses in `u2` mode with speaker `solo`.

```yaml
# otohane.yaml
cast:
  a: { name: "葵", acting: "落ち着いた声" }
  b: { name: "凛" }
```

## 2. Headings, dividers, directions, and acting notes

| Syntax | Mode | Meaning |
| --- | --- | --- |
| `トラック1：駅前` | Both | Track heading (`track: "Tr1"`, `title: "駅前"`). Accepts full-width or ASCII digits and colons. At most one heading before timeline entries. |
| `━━━━━` / `─────` / `=====` | Both | Divider (`rule`). Any line of 2+ repeated characters from `━─═=-＝―～` is ignored. |
| `[トラック1/2]` | `u2` | Section marker (`section`, bracketed `[トラック.../...]` containing `/`). |
| `[ト書き: 少し笑う]` | Both | Stage direction attached to the next utterance's `direction`. |
| `/// 少し笑う` / `（少し笑う）` | `u2` | Stage direction shorthand (`///`, `／／／`, `（...）`, `(...)`). |
| `[演技: 落ち着いた声]` | Both (1 cast) | Sets `cast.<id>.acting` for the sole speaker. |
| `[演技 葵: 落ち着いた声]` | Both | Sets `cast.<id>.acting` for the named speaker (display name or speaker ID). |

## 3. Discrete spatial positioning (`【...】`)

Specify spatial angle, distance, voice style, and overlap permission using full-width brackets `【...】` separated by `・`:

```text
【位置・距離】
【位置・距離・発声】
【位置・距離・重複可】
【位置・距離・発声・重複可】
```

Place `【...】` on its own line (persistent for the active speaker until changed) or as a prefix on a dialogue line.

| Dimension | Japanese keyword | Parsed value |
| --- | --- | --- |
| Position (`angle`) | `正面` | `0` |
| | `やや右` | `20` |
| | `右` | `90` |
| | `やや左` | `340` |
| | `左` | `270` |
| Distance (`distance_m`) | `密着` | `0.1` |
| | `近` | `0.3` |
| | `中` | `0.8` |
| | `遠` | `1.5` |
| Voice (`voice`) | *(omitted)* / `通常発声` | `normal` |
| | `有声音囁き` | `voiced_whisper` |
| | `無声音囁き` | `unvoiced_whisper` |
| Overlap (`overlap_ok`) | *(omitted)* / `重複可` | `false` / `true` |

Example:

```text
【右・密着・有声音囁き】
ねえ、聞こえる？
【正面・近・重複可】おはようございます。
```

## 4. Multi-speaker dialogue structures (`u2m`)

In `u2m` mode (2+ speakers in `cast`), speaker headers control turns, transitions, parallel overlaps, sustained beds, unison, and simultaneous lines.

### Standard turns, transitions, and duration hints

```text
葵：おはようございます。
今日もいい天気ですね。
凛[接続=即]：ほんとだね！
葵[接続=被せ]：あ、待って。
凛[尺=4秒]：ふぅ……
```

- A speaker remains active across subsequent unmarked dialogue lines until another header appears.
- Optional header tags (up to two, in either order):
  - `[接続=即]` → `transition: "tight"`
  - `[接続=被せ]` → `transition: "overlap"`
  - `[尺=N秒]` → `duration_hint_sec: N` (positive integer seconds; ASCII or full-width digits)

### Parallel utterances (`parallel_group`)

Attach a concurrent utterance to the immediately preceding utterance using `＋` (`role: "peer"`) or `＋(裏)` (`role: "overlay"`, attenuated by `editing.voice.overlay_gain_db`):

```text
葵：次の角を[＊1]曲がったら、すぐ駅前だよ。
＋[＊1]凛：了解、急ごう！
＋(裏)[＊1]凛：えっと、こっちだよね。
```

- Place `[＊]` (shorthand for `[＊1]`) or `[＊N]` inside the lead utterance to mark an inline cue (`cue_01`, `cue_02`, ...).
- Reference it with `＋[＊1]話者：` or `＋(裏)[＊1]話者：`. If omitted on the concurrent header, `otohane` anchors to the lead's first `cue_*` if present, or `"start"` otherwise.
- A speaker cannot overlap with themselves in the same parallel group.

### Sustained background beds (`bed_start` / `bed_stop`)

Keep one speaker's sustained performance (such as humming or ambient chatter) running beneath other speakers' lines:

```text
＋(裏・以降)凛[尺=8秒]：ハミング
葵：ねえ、その曲なんだっけ？
葵：さっきラジオで流れてたよね。
＋(裏・切替)凛：少し高いハミング
葵：あ、思い出した！
＋(裏・停止)凛：
```

- `＋(裏・以降)話者：` emits `bed_start` (`role: "bed"`).
- `＋(裏・切替)話者：` emits `bed_stop` followed by a new `bed_start` for that speaker.
- `＋(裏・停止)話者：` emits `bed_stop` (the body after `：` must be empty). The bed fades out over up to `0.35 s`.
- A speaker with an active bed cannot emit regular utterances until stopped, and every started bed must be stopped before end-of-file.

### Unison (`unison`)

When multiple speakers say the exact same line together:

```text
二人：せーの、いただきます！
葵＆凛：ごちそうさまでした！
```

- `二人：` is allowed when `cast` has exactly 2 speakers. `話者A＆話者B：` works for any distinct subset of `cast`.
- Consecutive unmarked lines continue appending to the same `unison` block until a blank line or a new header.

### Simultaneous independent lines (`[同時]` ... `[同時終わり]`)

When two or more speakers deliver different lines in parallel with line-by-line onset sync (`sync: "per_line_speech_onset"`):

```text
[同時 尺=6秒]
葵：こっちの荷物は私が持つよ。
ありがとう。
凛：じゃあ私は地図を見るね。
任せて。
[同時終わり]
```

- Every participating speaker inside `[同時]` ... `[同時終わり]` must have the same number of lines.
- Standalone SE lines, bed headers, parallel headers, and nested `[同時]` blocks are not allowed inside `[同時]`.

## 5. Ruby and escape sequences

- **Explicit base ruby:** `｜明日《あす》` attaches reading `あす` to `明日`.
- **Implicit kanji-run ruby:** `明日《あす》` attaches reading `あす` to the immediately preceding contiguous kanji (`\u3400`–`\u9fff` and `々`) run.
- **Escapes inside dialogue:** write `\:`, `\：`, or `\[` to emit literal `：` or `[` without triggering speaker-header or tag parsing.

## 6. Sound effects (`[SE: ...]`, `#stream`, and `{id=...}`)

SE tags use `[SE: ...]` or `[ＳＥ: ...]`.

### Standalone vs inline placement

| Syntax | `mode` | `at` | Behavior |
| --- | --- | --- | --- |
| `[SE: ドア開け]` (own line) | `concurrent_next` | `start` | Starts with the next utterance (at end of track, automatically becomes `standalone_gap`). |
| `[SE(間): 鐘]` (own line) | `standalone_gap` | `start` | Inserts an explicit standalone gap for the SE (cannot be used inline inside dialogue). |
| `[SE: クリック]おはようございます。` | `inline` | `start` | Anchored to utterance start. |
| `おはようございます。[SE: クリック]` | `inline` | `end` | Anchored to utterance end. |
| `おはよう[SE: クリック]ございます。` | `inline` | `cue:se_cue_1` | Anchored to the inline `codepoint_offset`. |

### Continuous streams (`#stream`) vs placement anchors (`{id=...}`)

`#stream` and `{id=...}` serve distinct purposes and can be combined:

- **Continuous streams (`#stream` or `以降` / `停止` suffixes):**
  - Simple form: `[SE: 雨音、以降]` (`action: "stream_start"`, `stream: "雨音"`) and `[SE: 雨音、停止]` (`action: "stream_stop"`, `stream: "雨音"`).
  - Explicit stream ID: `[SE#bg: 雨音]` or `[SE#bg: 雨音、以降]` starts stream `bg`; `[SE#bg: 停止]` or `[SE#bg: 雨音、停止]` stops stream `bg`.
  - Optional actor owner: `[SE@葵: 足音]` or `[SE@葵#walk: 足音]` attaches `owner: "a"`.
  - Every started stream must be stopped before end-of-file.
- **Stable placement anchors (`{id=...}`):**
  - Append `{id=<anchor>}` immediately after `]` (ASCII alphanumeric, `-`, `_`, `.`; unique per script), for example:
    - `[SE: ドア開け]{id=door-open-1}`
    - `[SE#bg: 雨音、以降]{id=rain-start}`
  - Anchors give each SE placement a stable ID for per-placement gain/pan adjustments in `decisions/<track>.json` (`se_overrides`) even if surrounding SE lines are added or edited.

## 7. Inspecting scripts and `otohane.script.v1`

Run `otohane script inspect` to validate syntax and emit `otohane.script-inspect.v1`:

```sh
# Single-speaker (u2) inspection
otohane script inspect script/Tr1.txt --json

# Multi-speaker (u2m) inspection using work cast from otohane.yaml
otohane script inspect script/Tr1.txt --work . --json

# Multi-speaker inspection with inline --cast JSON
otohane script inspect script/Tr1.txt \
  --cast '{"a":{"name":"葵","acting":"落ち着いた声"},"b":{"name":"凛"}}' \
  --json
```

Top-level fields in `otohane.script-inspect.v1`:

- `schema`: `"otohane.script-inspect.v1"`
- `mode`: `"u2"` or `"u2m"`
- `track`, `title` (when a `トラックN：...` heading is present)
- `cast`: `{ "<id>": { "display_name": "...", "acting": "..." } }`
- `raw_lines`: `[{ "line_no", "kind", "raw" }]`
- `timeline`: ordered blocks (`utterance`, `bed_start`, `bed_stop`, `parallel_group`, `unison`, `se_event`), where each utterance carries `id`, `display_no`, `speaker`, `text`, `binaural`, `transition`, `direction`, `duration_hint_sec`, `ruby_spans`, `cues`, `role`, `anchor`, and `se_events`.

`otohane` also accepts pre-compiled JSON/YAML scripts conforming to `schema: "otohane.script.v1"` (`variant: "recording"`, `cast`, `next_ids`, `timeline`), matching the structure emitted from `.txt` compilation.

### Post-recording dialogue lock and ID rebinding

Once a track's recording dialogue fingerprint is stored in `decisions/<track>.json` (`script_bindings.recording_dialogue_sha256`), `otohane` permits post-recording script edits only to SE cues and gaps. Altering dialogue text, speaker assignment, ruby, binaural metadata, or parallel structure after recording is rejected as a dialogue fingerprint mismatch. When re-compiling `.txt` scripts, line IDs and SE IDs (matched via `{id=...}` anchors first, then context signatures) are preserved automatically; ambiguous changes stop with `script_rebind_required`.
