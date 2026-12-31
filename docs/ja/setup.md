[English](../setup.md) | 日本語

# 環境設定・作品設定・SE 庫ガイド

本書では、`otohane` を最初から迷わず導入・運用するための全設定を解説します。機器設定（`$OTOHANE_HOME/config.toml`）、音素整列ランタイムの導入、`otohane doctor`、作品設定（`otohane.yaml`・外部プロファイル・実効プリセット・全パラメータ）、4 段階ハッシュと `decisions/`、N=1 独立公開、SE 庫の段階導入を網羅します。

`otohane align` またはオフラインの [Agent ASR](../../skills/otohane/references/agent-asr.md)（`pack asr` + `--asr-transcript`）のみで運用する場合、3 章の ASR プロバイダ登録は省略できます。

## 音声素材の準備

`audio inspect`、`audio compare`、`audio loop-check`、`audio trim`、`se brief`、`se import` に認証情報やアライメントモデルは不要です。単体素材には8〜384 kHz、全チャンネル合計3200万サンプル以下のモノまたはステレオWAVを使います。trimは秒指定を偶数丸めでフレームに変換し、新規PCM24に書き出します。線形フェードは0または2フレーム以上で、重複は不可です。

## 1. 機器ホーム（`OTOHANE_HOME`）と設定の 4 階層

`OTOHANE_HOME` の既定値は macOS / Linux が `~/.otohane`、Windows が `%LOCALAPPDATA%\otohane` です。明示指定する場合は絶対パスである必要があります。

`otohane install` は `OTOHANE_HOME` 配下に次の構成を作成・検証します（既存の手動編集は上書きしません）。

- `config.toml`（`schema = "otohane.machine.v1"`）：ツールパス（`ffmpeg`, `soundcraft`, `default_se_library`）と ASR 接続先。
- `secrets/`：API キー保管先（例：`openai.key`、Unix では権限 `600` または `400`）。
- `runtime/`：SHA-256 検証済みの Beatrice v4 FP32 ONNX モデル（`model.onnx`, `model-manifest.json`）と CPU 版 ONNX Runtime 共有ライブラリ。

`otohane` の設定・判断データは 4 階層に整理されています。

1. **`$OTOHANE_HOME/config.toml`（`otohane.machine.v1`）** — 機器ツールパス、既定 SE 庫、ASR プロバイダ。
2. **`WORK/otohane.yaml`（`otohane.work.v1`）** — 作品入力、話者 `cast`、トラック、SE 指定、`preset`、任意の 1 段継承 `extends:`（`otohane.profile.v1`）、作品上書き値。
3. **`WORK/se_labels.yaml`（`otohane.se-labels.v1`）** — 作品の SE ラベル割当（`path:` 直指定 WAV、またはライブラリの `asset:` / `patterns:` 参照。`otohane se resolve` がライブラリの `sounds` 定義を `se_labels.yaml` の `asset:` / `patterns:` 割当へ解決します）。
4. **`WORK/decisions/<track>.json`（`otohane.decisions.v1`）** — 人間・QC の個別判断（`ledger`, `se_overrides`, `script_bindings`, `accepted_findings`, `heard_lines`）。`otohane init` や再取込で上書きされません。

## 2. 音素整列ランタイムの導入と診断

整列系コマンド（`analyze`, `align`, `transcript`, `excerpt --from final`, `build`）はローカル CPU の Beatrice v4 FP32 ONNX 音素 CTC モデルと内蔵 `jpreprocess` 辞書で動作します。音声処理中に Python や PyTorch は実行されません。

### 固定リリースからの導入（オンライン）

`otohane install` は、固定リリース `tokuiten3/otohane` の `runtime-beatrice-v4` から `model.onnx` と `model-manifest.json`（Apache-2.0）を、公式の `microsoft/onnxruntime` `v1.26.0` GitHub Release から CPU 版 [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0)（MIT）を直接取得し、すべての成果物を SHA-256 検証してから登録します。

```sh
otohane install --json
otohane doctor --json
```

`otohane install` は SHA-256 を検証してから `$OTOHANE_HOME/runtime/` の新世代を有効化します（検証失敗時は現世代を維持）。再実行すると欠落ファイルだけを補い、既存設定は維持します。

### オフライン導入（`--onnx-dir` と `--ort-lib`）

ローカルに配置したモデルディレクトリ（`model.onnx` と `model-manifest.json` を含む）と CPU 版 [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) の共有ライブラリ（またはアーカイブ）を明示フラグで登録します。

macOS・Linux：

```sh
# macOS: libonnxruntime.1.26.0.dylib | Linux: libonnxruntime.so.1.26.0
otohane install --offline \
  --onnx-dir /path/to/beatrice-onnx \
  --ort-lib /path/to/libonnxruntime.1.26.0.dylib \
  --json

otohane install --verify --json
```

Windows PowerShell：

```powershell
otohane.exe install --offline `
  --onnx-dir C:\tools\beatrice-onnx `
  --ort-lib C:\tools\onnxruntime\lib\onnxruntime.dll `
  --json

otohane.exe install --verify --json
```

`otohane install` がファイルを `$OTOHANE_HOME/runtime/` へ取り込み、以降の全コマンドは取り込み済みのランタイムを使用します（環境変数 `OTOHANE_CTC_ONNX_DIR` / `ORT_DYLIB_PATH` も `install` 時に限り受理されます。導入後は解除してください）。

### 任意の配布 URL から検証付き取得する

自前の GitHub Releases や Hugging Face ミラーから取得する場合は、`OTOHANE_CTC_ONNX`・`OTOHANE_CTC_MANIFEST`・`OTOHANE_ORT` の各接頭辞に `_URL` と `_SHA256`（64 桁小文字 16 進ダイジェスト）を設定します。許可された GitHub Releases / Hugging Face の HTTPS ホストのみ受理されます。ローカル指定（`--onnx-dir` / `--ort-lib`）は URL より優先され、`_SHA256` と併用できます。

### Hugging Face からの自前 ONNX 変換（開発者・オフライン構築向け）

[THIRD_PARTY.md](../../THIRD_PARTY.md) に固定された上流リビジョンから `model.onnx` と `model-manifest.json` を自前生成する場合は、使い捨ての Python 3.12 環境で一度だけ `scripts/export_beatrice_onnx.py` を実行します（変換時に約 2 GB の空き容量を使用、登録後の実行環境は約 512 MiB）。

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 \
  config.json model.safetensors preprocessor_config.json vocab.json \
  --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 \
  --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

生成した `../beatrice-onnx` と CPU 版 ONNX Runtime v1.26.0 を上記の `otohane install --offline --onnx-dir ... --ort-lib ...` で登録すれば、Python 環境は削除できます。

### `otohane doctor` による用途別診断

`otohane doctor` は各依存（`config_toml`, `onnx_runtime`, `ffmpeg`, `ffprobe`, `soundcraft`, `asr`, `default_se_library`）を検査し、用途別（`align` / `edit` / `render`）の準備完了状態を返します。

```sh
otohane doctor --json
```

- `align`：`onnx_runtime`（および 48 kHz WAV/FLAC 以外の入力では `ffmpeg`）が必要。
- `edit`：`ffmpeg`（`--mp4` パックでは `ffprobe`）と、設定済み `asr` またはオフラインの `pack asr` + `--asr-transcript` が必要。
- `render`：`build` / `mix` 実行用に `soundcraft`（`soundcraft-cli`）が必要。

## 3. 機器設定（`$OTOHANE_HOME/config.toml`）

`$OTOHANE_HOME/config.toml` は `schema = "otohane.machine.v1"` を使用します（完全なスキーマは `otohane config schema --kind machine --json`）。未知キーは即時エラーになります。

```toml
schema = "otohane.machine.v1"

[paths]
# すべて任意。相対パスは $OTOHANE_HOME 基準、`~` を展開します。
ffmpeg = "/opt/homebrew/bin/ffmpeg"
soundcraft = "/usr/local/bin/soundcraft-cli"
default_se_library = "se/library.yaml"

[asr]
# --asr-transcript 省略時に試行するプロバイダ名の順序
order = ["openai"]
# "fail"（既定）: エラーで即停止
# "next": 一時的なネットワーク障害・5xx・429 のみ次の登録先へフォールバック
# キー不備・認証・利用枠・安全性エラーはどちらの設定でも即停止します
when_unavailable = "fail"

[asr.providers.openai]
provider = "openai"              # "openai" | "gemini" | "openai-compatible"
model = "gpt-transcribe"
api_key_file = "secrets/openai.key"

# [asr.providers.gemini]
# provider = "gemini"
# model = "gemini-4-carbon"
# api_key_file = "secrets/gemini.key"
# thinking_level = "low"         # gemini 専用: "minimal" | "low" | "medium" | "high"

# [asr.providers.local_whisper]
# provider = "openai-compatible"
# model = "whisper-1"
# base_url = "http://127.0.0.1:8000/v1"   # openai-compatible 専用（api_key_file は任意）
```

### API キーを登録する

OpenAI と Gemini は `api_key_file`（Unix では権限 `600` または `400`、Windows では BOM・CRLF 対応）のキーで REST API を直接呼び出します。1 リクエストあたりの送信音声は最長 24 秒の 16 kHz モノラル WAV です。

macOS・Linux（Gemini の場合はファイル名を `gemini.key` に読み替え）：

```sh
machine=${OTOHANE_HOME:-$HOME/.otohane}
mkdir -p "$machine/secrets" && chmod 700 "$machine" "$machine/secrets"
read -rs OPENAI_KEY
[ -n "$OPENAI_KEY" ] && (umask 077; cd "$machine/secrets" && printf %s "$OPENAI_KEY" > openai.key.new && mv -f openai.key.new openai.key); unset OPENAI_KEY
```

Windows PowerShell：

```powershell
$machine = if ($env:OTOHANE_HOME) { $env:OTOHANE_HOME } else { Join-Path $env:LOCALAPPDATA 'otohane' }
$secrets = Join-Path $machine 'secrets'
New-Item -ItemType Directory -Force -Path $secrets | Out-Null
$key = Read-Host -MaskInput 'OpenAI API key'
if ($key) { [System.IO.File]::WriteAllText((Join-Path $secrets 'openai.key'), $key, (New-Object System.Text.UTF8Encoding($false))) }
Remove-Variable key
```

> **Gemini の利用規約に関する注意：** Gemini API の[無償サービス](https://ai.google.dev/gemini-api/terms#unpaid-services)では送信データが製品改善や人手確認に使われる場合があります。守秘義務のある録音には有償プラン・OpenAI・ローカル互換サーバー、またはオフラインの `pack asr` + `--asr-transcript` を使用してください。

### OpenAI / Gemini / ローカル OpenAI 互換サーバーの設定要点

- **OpenAI：** `provider = "openai"`, `model`, `api_key_file` を指定（`base_url` と `thinking_level` は不可）。
- **Gemini：** `provider = "gemini"`, `model`, `api_key_file` と任意の `thinking_level`（`"minimal"` / `"low"` / `"medium"` / `"high"`）を指定（`base_url` は不可）。
- **ローカル OpenAI 互換サーバー：** 任意の互換サーバー（例：`http://127.0.0.1:8000/v1`）を起動し、`provider = "openai-compatible"`, `model`, `base_url` を指定（`api_key_file` は任意）。`asr.order` にローカルサーバーだけを書けば音声は端末外へ送信されません。

### 環境変数

正式仕様の実行環境変数は次の 3 つのみです。

- `OTOHANE_HOME`：機器ホームの絶対パス（既定は Unix `~/.otohane`、Windows `%LOCALAPPDATA%\otohane`）。
- `OTOHANE_TEMP_ROOT`：一時作業・ビルドキャッシュの絶対パス（既定は `$TMPDIR/otohane`、Linux で `TMPDIR` 未設定時は `~/.cache/otohane`）。編集状態や公開物は保存しません。
- `OTOHANE_BUILD_CACHE=off`：音声レンダリング・計測キャッシュの無効化。

任意のコマンド実行時上書き：

- 外部ツールは `OTOHANE_FFMPEG` / `OTOHANE_SOUNDCRAFT_BINARY` → `$OTOHANE_HOME/config.toml` の `[paths].*` → `PATH` の順で解決します。
- `OTOHANE_PERCEPTION_SERVER`：`config.toml` の `[asr.providers]` 登録先から 1 つへ送信先を固定します。
- `build` 時の完成音 ASR は環境変数ではなく、CLI 明示フラグ `otohane build ... --final-asr` のみで有効化します。

## 4. 作品設定（`otohane.yaml`）・プリセット・実効パラメータ

注釈付きのサンプル設定は [work.example.yaml](../work.example.yaml)（`otohane.work.v1`）と [profile.example.toml](../profile.example.toml)（`otohane.profile.v1`）を参照してください。

### `otohane init` による作品初期化

```sh
# 1. 合成音声と Level 1 SE を含む自己完結サンプルを生成して即検証
otohane init demo --example --json
otohane check demo --json

# 2. 既存の script/*.txt と recording/*.wav を自動検出して初期化
otohane init my_work --work-id my_work --preset narration --json
otohane config show my_work --json
otohane config validate my_work --json
```

`otohane init` は既存の `otohane.yaml` を上書きせず、`decisions/` ディレクトリにも一切触れません。

### 解決優先順位とマージ規則

実効パラメータは次の優先順位（高い順）で 1 本道に解決されます。

1. 作品 `WORK/otohane.yaml` の明示値（`schema: otohane.work.v1`）
2. `extends:` で参照する外部共有プロファイル（`schema = "otohane.profile.v1"`、1 段継承のみ、許可セクションは `[analysis]` / `[editing]` / `[qc]` のみ、相対パス基準は宣言したファイルの親ディレクトリ）
3. 組み込み `preset:`（`default` / `narration` / `dialogue` / `asmr`）
4. バイナリ内蔵既定値（メモリ定数のみ。`/tmp` や `$OTOHANE_HOME/config/` へ既定ファイルを展開しません）

マージ規則：

- **マップ**（`analysis.reading_aliases`）：キー単位で上書き結合。
- **配列**（`analysis.retake_markers`, `analysis.nonverbal.*`）：明示指定時は配列全体を置換。
- **厳格検証**：未知キー・型不一致・非有限数値は読込時に即時エラー（`deny_unknown_fields`）。

スキーマ・実効値・由来の確認コマンド：

```sh
otohane config schema --kind work --json        # work | profile | machine | se-library | se-labels
otohane config show . --json                    # 解決済み実効設定と config_sha256
otohane config explain . editing.fade --json    # 各キーの値と由来（default/preset/profile/work）
otohane config validate . --json                # スキーマと設定値の検証
```

### 実効 4 プリセット

全プリセットの差分はエンジンへ直接結線されており、出力差テストで検証されています。

| プリセット | `default` との差分 | 特徴 |
| --- | --- | --- |
| `default` | すべて既定値（下表参照） | 間の上下限クランプなし、`long_wait_s: 5.0` |
| `narration` | `analysis.long_wait_s: 3.0`, `editing.pause: { min_s: 0.35, max_s: 0.80 }`, `editing.fade.quiet_crossfade_ms: 80.0` | ナレーション向けに間を整え静音クロスフェードをやや短縮 |
| `dialogue` | `analysis.long_wait_s: 3.0`, `editing.pause: { min_s: 0.20, max_s: 0.65 }`, `editing.fade.cut_in_ms: 35.0`, `editing.fade.cut_out_ms: 50.0` | 会話・掛け合い向けにテンポよくカットフェードを短縮 |
| `asmr` | `editing.fade.nondialogue_crossfade_ms: 200.0`（保護半径 `100.0 ms`） | `default` との差は非対話クロスフェード長のみ |

### 全実効パラメータ一覧

| キー | 単位 | 既定値 | 許容範囲・値 | ハッシュ段階 | 効果 |
| --- | --- | --- | --- | --- | --- |
| `analysis.long_wait_s` | s | `5.0` | `[0.5, 600.0]` | `analysis` | 長い待機・無音のしきい値（`round(long_wait_s * sample_rate)` フレーム） |
| `analysis.asr_prompt` | string | `null` | 非空文字列または `null` | `analysis` | 全 ASR プロバイダ共通の逐語文字起こしプロンプト |
| `analysis.retake_markers` | string[] | 内蔵日本語語句 | 非空・重複なしの配列 | `analysis` | 解析時に認識するリテイク合図語句 |
| `analysis.reading_aliases` | map | `{}` | `{ 表記: { 読み: 置換読み } }` | `analysis` | 音素整列用の読み替え辞書 |
| `analysis.nonverbal.labels` | string[] | `[]` | 非空文字列配列 | `analysis` | 非語彙演技として扱う台本ラベル |
| `analysis.nonverbal.cues` | string[] | `[]` | 非空文字列配列 | `analysis` | 非語彙演技のキュー表現 |
| `analysis.nonverbal.tokens` | string[] | `[]` | 非空文字列配列 | `analysis` | 非語彙発声として扱う認識トークン |
| `analysis.nonverbal.patterns` | regex[] | `[]` | 有効な正規表現配列 | `analysis` | 非語彙トークンに一致させる正規表現 |
| `editing.pause.min_s` | s | `null` | `>= 0.0`（`max_s` と対指定） | `build` | 不連続編集点の間（ポーズ）下限（`null` で無効） |
| `editing.pause.max_s` | s | `null` | `>= min_s`（`min_s` と対指定） | `build` | 不連続編集点の間（ポーズ）上限（`null` で無効） |
| `editing.fade.cut_in_ms` | ms | `48.0` | `[0.0, 5000.0]` | `build` | カット始端のフェードイン長 |
| `editing.fade.cut_out_ms` | ms | `68.0` | `[0.0, 5000.0]` | `build` | カット終端のフェードアウト長 |
| `editing.fade.quiet_crossfade_ms` | ms | `96.0` | `[0.0, 5000.0]` | `build` | 静音継ぎ目のクロスフェード長 |
| `editing.fade.nondialogue_crossfade_ms` | ms | `181.0` | `[0.0, 5000.0]` | `build` | 非対話継ぎ目のクロスフェード長。保護半径は `ceil(値 / 2.0)` ms に連動（declick は `3.0 ms` 固定） |
| `editing.fade.sounding_crossfade_ms` | ms | `7.0` | `[0.0, 5000.0]` | `build` | 有音継ぎ目の短クロスフェード長 |
| `editing.voice.target_lufs` | LUFS | `null` | `[-60.0, -6.0]` または `null` | `build` | N=1 独立公開時の絶対出力ラウドネス目標（`null` 時は全トラック一括 `GainPlan`） |
| `editing.voice.overlay_gain_db` | dB | `0.0` | `[-144.0, 0.0]` | `build` | `role=overlay` と裏ベッドの減衰量（`tracks[].overlay_gain_db` でトラック別上書き可） |
| `editing.se.continuous_onset` | enum | `allow_unmasked` | `allow_unmasked`, `require_voice_overlap` | `build` | 継続 SE の開始・切替・終了時に台詞や演技の重なりを要求するか |
| `qc.local_voice_diff_lu` | LU | `6.0` | `[-60.0, 60.0]` | `qc` | トラック内の局所音量差の判定しきい値 |
| `qc.cross_track_diff_lu` | LU | `6.0` | `[0.0, 60.0]` | `qc` | トラック間音量差の判定しきい値 |

### 4 段階ハッシュと `decisions/<track>.json` の 4 区分分離

`otohane` はハッシュを 4 段階に分離し、下流の調整で上流の解析やビルドが無駄に失効するのを防ぎます。

| 段階ハッシュ | 対象入力 |
| --- | --- |
| `analysis_hash` | `work_id`, `cast`, トラック `script`＋録音時台詞指紋, `audio.{edit,marker}`, `recording.marker_detection`, `analysis.*`, 使用した ASR 識別子 |
| `edit_hash` | `analysis_hash` + `decisions.ledger` + `decisions.script_bindings` |
| `build_hash` | `edit_hash` + `audio.{processed,delivery,reference_lufs,recording_session}` + `recording.mute` + `editing.*` + `se.labels` + 解決済み SE 庫素材 SHA + `decisions.se_overrides` + 凍結 `gain-reference.json` |
| `qc_hash` | `build_hash` + `qc.*` |

`WORK/decisions/<track>.json`（`schema: "otohane.decisions.v1"`）は 4 区分に分離されています。

- `ledger`：編集台帳（`segments`, `allocations`, 話者別レーン）→ `edit_hash` に帰属。
- `se_overrides`：個別配置 SE のゲイン・パン上書き（`{id=...}` アンカーまたは安定配置キー＋ラベル・前後文脈指紋）→ `build_hash` のみに帰属。
- `script_bindings`：`recording_dialogue_sha256`（録音時台詞指紋）と `line_ids` / `se_ids` の ID 対応表（`se_ids` は `se_overrides` の対象を解決）→ `analysis_hash` / `edit_hash` に帰属。
- `accepted_findings` / `heard_lines`：所見受領（`finding_id`, `fingerprint`, `reason`）と聴取帰属 → **`build_hash` には含めない**ため、所見の受領でビルドが再失効する循環が起きません。

`references` および `$OTOHANE_HOME/config.toml` の未使用項目もハッシュ非対象です。

### N=1 独立公開（`target_lufs` と `gain-reference.json` 凍結）

- **`editing.voice.target_lufs` を指定した場合（例：`-23.0`）：** トラック単位で 1 本ずつ（N=1）独立して解析・編集・公開ビルドできます。最初のトラック公開時に作品共通の `<output>/.otohane/gain-reference.json`（`otohane.gain-reference.v1`）へ `{ voice_median_lufs, output_lufs, peak_ceiling_dbfs: -1.0 }` を凍結します。後続トラックは凍結された `output_lufs` に従って描画し、`track_peak_dbfs + (output_lufs - track_lufs) > peak_ceiling_dbfs` となる場合は自動減衰せず **`gain_reference_unreachable`** で停止して作品内の音量ズレを防ぎます。凍結基準の変更は全公開トラックの明示再ビルドでのみ行います。
- **`editing.voice.target_lufs` が `null` の場合：** 従来通り全トラック一括の `GainPlan` で音量計画を計算します。
- **単一話者 `audio:` の正規化：** `audio:` 指定は内部で `voices: { solo: ... }` へ正規化され、単一話者のトラック全体中央値計測を維持します。複数話者 `voices:` は `recording_session` 別の通常発声基準（または明示 `reference_lufs`）で計測します。

## 5. SE 庫の段階導入ガイド

効果音は作品の規模に合わせて 3 段階で導入できます。

### Level 0：SE なし（設定ゼロ）

台本に `[SE: ...]` がない作品では、`otohane.yaml` の `se:` セクション自体を省略します。`se_labels.yaml` も SE 庫も不要です。

### Level 1：`se_labels.yaml` の `path:` 直指定

数本の WAV 効果音を手軽に紐付けたい場合は、`se_labels.yaml`（`schema: otohane.se-labels.v1`、全例は [se-labels.example.yaml](../se-labels.example.yaml)）へローカル WAV の相対パスを直接書きます（SE 庫・ラベル素材である `se index` / `se check` / Level 1 `path:` は WAV 形式が必要です）。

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

`otohane init --example` はこの Level 1 構成の動作サンプルを自動生成します。各項目には `range_s: [開始, 終了]`（または `source_start_s` / `source_end_s`）、`patterns`、`gain_reference_lufs`、間・尺調整（`after_voice_gap_s`, `after_se_gap_s`, `end_post_roll_s`, `default_length_s`, `repeat_gap_s`）、`allow_nonverbal_overlap`、物理衝突キー（`target`, `site`, `object`）も指定できます。

### Level 2：再利用可能な SE 庫（`otohane.se-library.v1`）

複数作品で大量の SE 素材を SHA-256 検証付きで共有・自動解決する手順です。

1. **音声フォルダから `library.yaml` と `assets.yaml` を自動索引化：**

```sh
otohane se index ./se_packs --out ./se_lib/library.yaml --json
```

再実行すると変更ファイルだけを更新し、既存の素材 ID と `category` 分類を維持します。

2. **`sounds.yaml`（`se resolve` 自動解決に必須）および任意の `categories`・`loudness_reference_lufs` を定義：**

`otohane se index` が生成するのは `assets.yaml` のみであり、`otohane se resolve` による自動ラベル解決には `sounds.yaml`（または `library.yaml` 内のインライン `sounds:`）の定義が必要です。`library.yaml`（[se-library.example.yaml](../se-library.example.yaml) 参照）にカテゴリ表示名の正本 `categories:`、ライブラリ共通基準 `loudness_reference_lufs`、日本語ラベル名と素材・パターン・`review_state` を結ぶ `sounds: sounds.yaml` を追加します。

3. **ライブラリ全体の整合性・SHA-256 検証：**

```sh
otohane se check ./se_lib/library.yaml --json
```

4. **作品（または機器既定）から参照し、台本の SE ラベルを別ファイルへ解決・差分確認：**

`otohane.yaml` の `se.libraries: [../se_lib/library.yaml]`（または `$OTOHANE_HOME/config.toml` の `paths.default_se_library`）を設定し、既存の `se_labels.yaml` を直接上書きせず、別の下書きファイル（例：`se_labels.resolved.yaml`）へ解決結果を書き出します。

```sh
otohane se resolve . --out se_labels.resolved.yaml --json
```

`otohane se resolve --out` は `--force` なしでは既存ファイルの上書きを拒否します。結果 JSON の `resolved_count`・未解決の `unresolved`・未試聴の `unheard`・`warnings`（読み込んだライブラリに `sounds:` が 0 件の場合など）を確認し、既存の手動 `se_labels.yaml` と差分を照合したうえで意図的に採用してください。

5. **配置箇所の段階ゲイン試聴と本人判定の記録：**

```sh
otohane se audition . --out audition_out --steps -6,0,6 --json
# 試聴後に判定 JSON をキャッシュへ記録する場合：
otohane se audition . --out audition_out --steps -6,0,6 \
  --cache se-audition-cache.json --record-verdict verdict.json --json
```

### 基準音量の優先順位・試聴状態・物理衝突検査

- **`gain_reference_lufs` の優先順位（高い順）：**
  1. `se_labels.yaml` 側の `gain_reference_lufs`
  2. `sounds.yaml` 側の `gain_reference_lufs`
  3. `library.yaml` 側の `loudness_reference_lufs`
  4. 未指定（基準 LUFS 補正なしで `gain_db` を直接適用）
- **`review_state`（`unheard` / `heard` / `rejected`）：**
  - `unheard`（新規音の既定）：`otohane se check` で警告を出し、`otohane se resolve` の結果 JSON の `unheard` 一覧に報告されます（実聴のうえ `review_state: heard` へ更新します）。ビルド時の SE 試聴ゲート自体は `otohane se audition` と `otohane check --require-se-audition` で強制します。
  - `heard`：試聴済みライブラリ音（`se check` / `se resolve` の未試聴警告なし）。
  - `rejected`：`otohane se resolve` の候補から除外されます。
- **物理衝突検査（`target` / `site` / `object`）：**
  関連する継続 SE と単発 SE に `object`（および必要に応じて `target` / `site`）を設定しておくと、同一の物理音源・対象・部位、または同一素材 SHA-256 が重複した際に `check` / `build` が `se_stream_conflict` で検出します。
