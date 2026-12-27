[English](README.md) | 日本語

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/otohane-wordmark-dark.svg">
    <img src="assets/otohane-wordmark-light.svg" alt="otohane" width="260">
  </picture>
</h1>

[![CI](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml/badge.svg)](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tokuiten3/otohane?label=Latest%20release)](https://github.com/tokuiten3/otohane/releases/latest)
[![Platforms: macOS | Linux | Windows](https://img.shields.io/badge/Platforms-macOS%20%7C%20Linux%20%7C%20Windows-blue)](#導入)
[![License: MIT OR Apache-2.0](https://img.shields.io/badge/License-MIT%20OR%20Apache--2.0-blue)](LICENSE-MIT)

[パイプライン](#パイプライン) · [導入](#導入) · [クイックスタート](#クイックスタート) · [コマンド一覧](#コマンド一覧) · [外部送信](#外部送信)

`otohane` は、日本語音声制作のための CLI です。収録音源の解析、台本に沿ったカット編集、効果音（SE）の同期配置、品質検査、[SoundCraft](https://github.com/storytold/soundcraft) によるミックス、完成音からの字幕タイムコード生成までを扱います。

聴取や編集判断は AI エージェントや人が行い、`otohane` は音素整列、区間台帳の検査、聴取証跡の照合、書き出しを担当します。同梱の Agent Skill（[`skills/otohane/`](skills/otohane/SKILL.md)）を音声対応エージェントに読ませれば、エージェント自身の文字起こしと聴取を使って収録解析から検聴まで一貫して進められます。

## 音声素材の準備

`otohane se brief . --json` で不足SEを確認できます。[エージェント用スキル](skills/otohane/references/audio-generation.md) にSoundを使った生成とローカルでの比較・試聴手順をまとめています。CLIからCodexは起動しません。

## パイプライン

```mermaid
flowchart LR
  S["収録音源 + 台本 (+ SE)"] --> A["pack asr / analyze<br/>文字起こし・音素整列"]
  A --> P["map / propose<br/>境界確定・編集台帳"]
  P --> G["pack drop / attest / check<br/>削除区間の聴取証跡・検査"]
  G --> M["build / mix<br/>SE 同期・SoundCraft ミックス"]
  M --> R["pack mix / reconcile<br/>完成音の検聴・完成音ASR突合"]

  F["完成音 + 台本"] --> L["align<br/>ローカル音素整列"] --> V["alignment.json / .vtt"]
```

- **収録解析と隙間のない区間台帳。** 録音全体を 12〜24 秒の連続した窓へ分割して逐語文字起こしし、ローカルの日本語音素 CTC モデル（Beatrice v4）と内蔵辞書（`jpreprocess`）で各発話のフレーム位置を検証します。原音の全フレームを隙間なく `use`・`drop`・`unreviewed` に区分し、認識漏れや小声・吐息も未確定区間として保持します。単一話者（`u2`）のほか、複数話者（`u2m`）の掛け合い・並走・ユニゾン・持続する裏ベッドも扱えます。
- **削除区間の聴取パックと公開ゲート。** 音のある区間を削除するには、その区間を実際に聴いた判定が必要です。`pack drop` が対象区間を前後文脈付きの WAV（または MP4）にまとめ、`attest` が AI エージェントの実行ログ（波形相関・メディアハッシュ・全編網羅）または本人の確認結果を照合します。公開用の書き出し（`build`）は必須区間の証跡がすべて揃った時点で通過し（`editing.voice.target_lufs`＋凍結 `.otohane/gain-reference.json` による N=1 トラック単位独立公開にも対応）、途中の確認には公開版と分離された試聴出力（`build --draft`）を使えます。
- **段階導入できる SE 庫と SoundCraft ミックス。** SE なし（Level 0・設定ゼロ）、`se_labels.yaml` のローカル WAV `path:` 直指定（Level 1、SE 庫・ラベル素材は WAV 必須）、SHA-256 検証付きの再利用可能な SE 庫 `otohane.se-library.v1`＋`se {index, check, resolve, audition}`・物理衝突検査（`object`/`target`/`site`）・トラック間音量差検査（Level 2）まで段階的に拡張できます。書き出しと仕上げは SoundCraft を通じて実行し、内蔵エフェクトおよび AU / CLAP / VST3 プラグイン、バス・センド、サイドチェイン、ラウドネス／トゥルーピーク上限検査に対応し、`mix.wav`（SE 有り）と `voice.wav`（声のみ）を同時出力します。
- **完成音の検聴突合とローカル字幕生成。** 書き出した完成音は `pack mix` で台本抜粋付きのセクション（または前回ビルドとの差分周辺）に分割でき、複数の検聴結果・機械検査・任意の完成音 ASR 被覆（`--post-mix-asr`）を `reconcile` で突合できます。編集済みの完成音と台本から字幕タイムコードを作る用途には、ローカル単体で動作する `align` を使えます。

機器設定は `$OTOHANE_HOME/config.toml`（`otohane.machine.v1`）、作品設定は `otohane.yaml`（`otohane.work.v1`）と任意の 1 段外部プロファイル `extends:`（`otohane.profile.v1`）・実効 4 プリセット（`default` / `narration` / `dialogue` / `asmr`）、人間・QC の判断は 4 段階ハッシュで分離された `decisions/<track>.json` に整理しています。公開ゲート・並行実行・音声キャッシュの不変条件は [`formal/`](formal/listening_attestation/ListeningAttestation.tla) 配下の TLA+ 仕様で検証しています。

## 導入

対応環境は macOS 14 以降（Apple silicon）、Linux（glibc 2.28 以降、`x86_64` / `aarch64`）、Windows `x64` です。

| 用途 | 必須ツール | 文字起こし手段 | SoundCraft |
| --- | --- | --- | --- |
| 字幕タイムコード生成（`align`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg（初回 `install` と 48 kHz WAV/FLAC 以外の入力時） | 不要 | 不要 |
| 解析・編集・証跡照合（`analyze`, `map`, `propose`, `pack`, `attest`, `check`, `reconcile`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg | `analyze` で必要（オフラインの `pack asr`、ローカル互換サーバー、またはクラウド API） | 不要 |
| 書き出し・ミックス（`build`, `mix`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg | 任意（`build --final-asr` 指定時のみ） | 必須 |

### 1. バイナリと外部ツールの配置

1. [Releases](https://github.com/tokuiten3/otohane/releases/latest) から環境に対応するアーカイブ（`aarch64-apple-darwin.tar.gz`、`x86_64-unknown-linux-gnu.tar.gz`、`aarch64-unknown-linux-gnu.tar.gz`、`x86_64-pc-windows-msvc.zip`）と `SHA256SUMS.txt` を取得します。SHA-256 ハッシュを照合してから展開し、`otohane` を `PATH` に通します。
2. [FFmpeg](https://ffmpeg.org/) を導入します（解決優先順位：`OTOHANE_FFMPEG` > `$OTOHANE_HOME/config.toml` の `[paths].ffmpeg` > `PATH`。動画パック `--mp4` を使う場合は `ffprobe` も必要です）。
3. `build` と `mix` を使う場合は [SoundCraft](https://github.com/storytold/soundcraft) を導入します（解決優先順位：`OTOHANE_SOUNDCRAFT_BINARY` > `$OTOHANE_HOME/config.toml` の `[paths].soundcraft` > `PATH`）。

<details>
<summary>ソースからビルドする場合</summary>

Git、C コンパイラ、[rustup](https://rustup.rs/)（[指定ツールチェーン](rust-toolchain.toml)）が必要です。

```sh
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
```

生成された `target/release/otohane`（Windows は `target\release\otohane.exe`）を `PATH` の通ったディレクトリへ配置します。

</details>

### 2. 音素整列ランタイムの導入と `otohane doctor`

`otohane install` は、固定リリース `tokuiten3/otohane` の `runtime-beatrice-v4` から `model.onnx` と `model-manifest.json`（Apache-2.0）を、公式の `microsoft/onnxruntime` `v1.26.0` GitHub Release から CPU 版 [ONNX Runtime v1.26.0](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0)（MIT）を直接取得し、すべての成果物を SHA-256 検証して初回登録します。登録後、`otohane doctor` で用途別（`align` / `edit` / `render`）の準備完了状態を確認します。

```sh
# オンライン導入（Beatrice v4 は runtime-beatrice-v4、ONNX Runtime v1.26.0 は microsoft/onnxruntime から取得）：
otohane install --json

# またはローカルファイルからオフライン導入（macOS: .dylib / Linux: .so.1.26.0 / Windows: onnxruntime.dll）：
otohane install --offline \
  --onnx-dir /path/to/beatrice-onnx \
  --ort-lib /path/to/libonnxruntime.1.26.0.dylib \
  --json

# 用途別（align / edit / render）の実行環境を診断：
otohane doctor --json
```

Windows PowerShell 手順、任意 URL からの SHA-256 検証付き取得、Hugging Face からの自前 ONNX 変換（`scripts/export_beatrice_onnx.py`）は [環境設定・作品設定・SE 庫ガイド](docs/ja/setup.md#2-音素整列ランタイムの導入と診断) を参照してください。

## クイックスタート

### 1. サンプル作品を 30 秒で初期化・検証する

`otohane init --example` は、合成音声と Level 1 SE を含む自己完結型の作品（`otohane.yaml`, `script.txt`, `recording/Tr1.wav`, `se/click.wav`, `se_labels.yaml`）を生成します。

```sh
otohane init demo --example --json
otohane check demo --json
otohane config show demo --json
otohane script inspect demo/script.txt --work demo --json
```

手元の収録フォルダ（`script/*.txt`, `recording/*.wav`）を初期化する場合は `otohane init <DIR> --preset narration` を実行します。既存の `otohane.yaml` を上書きせず、`decisions/` にも一切触れません。

### 2. AI エージェントから使う

[`skills/otohane/`](skills/otohane/SKILL.md) をエージェントのスキルディレクトリ（`.agents/skills/otohane` や `~/.claude/skills/otohane` 等）へ配置するか、`skills/otohane/SKILL.md` を直接読ませて操作します。

**収録音源のオフライン解析・編集案作成：**

```text
skills/otohane/SKILL.md を参照し、この作業ディレクトリの Tr1 を編集してください。
まず otohane doctor を確認し、文字起こしは pack asr と analyze --asr-transcript でオフライン処理し、map、propose、check まで進めて、未採用の台詞や確認が必要な削除区間があれば試聴ビルドの前に一覧で報告してください。
```

**完成音からのローカル字幕生成：**

```text
skills/otohane/SKILL.md を参照し、finished.wav と script.txt から otohane align で JSON と WebVTT 字幕を align_out に出力してください。音声の外部送信と既存ファイルの上書きは行わないでください。
```

### 3. 収録音源から編集・証跡照合・ビルド・ミックスする

1. **作品設定（`otohane.yaml`）を用意する。** プリセット（`default` / `narration` / `dialogue` / `asmr`）を選び、必要に応じて共通プロファイル `extends:`（[profile.example.toml](docs/profile.example.toml)）、複数話者 `cast:`（[script-syntax.md](docs/ja/script-syntax.md)）、SE 設定（[work.example.yaml](docs/work.example.yaml)）を記述します。

```yaml
schema: otohane.work.v1
work_id: demo
output: build
preset: narration
script: script/Tr1.txt
tracks:
  - id: Tr1
    audio:
      edit: recording/Tr1.wav
```

```sh
otohane config validate . --json
otohane check . --json
```

2. **文字起こし・音素整列・編集台帳の生成。** オフラインで文字起こしする場合は `pack asr` で音声窓を書き出し、回答 JSON を `analyze --asr-transcript` へ渡します。`$OTOHANE_HOME/config.toml` に登録したクラウド API やローカル OpenAI 互換サーバーを使う場合は `--asr-transcript` を省略します（事前に[外部送信](#外部送信)を確認してください）。

```sh
# オフライン文字起こしを使う場合のみ pack asr を実行して transcript.json を作成
otohane pack asr . --track Tr1 --out asr --json

otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir --out edit.proposed.json --json
```

3. **台帳の確認と試聴ビルド。** `edit.proposed.json`（未採用行がある場合は `unadopted_lines`）を確認して `edit.json` として保存し、聴取証跡を揃える前に `drafts/` 配下へ試聴版を書き出せます。

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

4. **削除区間の証跡照合・公開ビルド・ミックス・検聴突合。** 公開版を書き出すには、`pack drop` で抽出した削除区間を聴取し、エージェント実行ログ（`--log`）または本人確認（`--owner-confirm`）で証跡を作成します。書き出し後、`mix`（[mix.example.json](docs/mix.example.json)）で仕上げ、必要に応じて `pack mix` と `reconcile`（任意の `--post-mix-asr` 含む）で検聴所見を突合します。

```sh
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack --json
otohane attest --pack drop_pack --log session.jsonl --out drop-facts.json --json
# 本人が直接聴取した場合: otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json
otohane mix --build-report build/.../build-report.json --config docs/mix.example.json --out mix_out --json

otohane pack mix --mix-report mix_out/mix-report.json --out mix_pack --json
otohane attest --pack mix_pack --log mix-session.jsonl --out mix-attestation.json --json
otohane reconcile --mix-report mix_out/mix-report.json --pack mix_pack --findings mix-attestation.json [--post-mix-asr final-asr.json] --out reconcile.json --json
```

動作確認には同梱の合成サンプル（[`retake-cue`](crates/cli/tests/data/retake-cue/truth.json)・[`dialogue-duet`](crates/cli/tests/data/dialogue-duet/truth.json)）も使えます。

### 4. 完成音から字幕を作る（`align`）

編集済みの完成音と UTF-8 台本（1 行 1 セリフ、空行はスキップ）から、行・文単位の時刻を `alignment.json` と `alignment.vtt` に直接出力します。カット済みの音源に対して実行してください。

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## コマンド一覧

ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。各コマンドのオプションは `otohane <command> --help` で確認できます。終了コードは `0`（`complete`: 完了）、`2`（`incomplete`: 未完了・要確認）、`3`（`waiting_for_user`: 本人判断待ち）、`4`（`not_run`: 入力・依存・証跡不備による拒否）です。

| 区分 | コマンド | 役割 |
| --- | --- | --- |
| 環境・設定 | `install` | 音素整列ランタイムの導入と整合性検証（`--offline --onnx-dir --ort-lib`, `--verify`） |
| | `doctor` | `config.toml`・ONNX ランタイム・FFmpeg/ffprobe・SoundCraft・ASR・既定 SE 庫を用途別に診断 |
| | `init` | 収録・台本の自動検出または `--example` で `otohane.yaml`（`otohane.work.v1`）を初期化 |
| | `config` | JSON Schema 出力（`schema --kind ...`）・実効値（`show`）・由来追跡（`explain`）・検証（`validate`） |
| 台本・SE | `script` | `.txt`（`u2` / `u2m`）および `otohane.script.v1` の構文検証と構造 JSON 出力（`script inspect`） |
| | `se` | 音声フォルダ索引化（`se index`）・SE 庫検証（`se check`）・台本解決（`se resolve`）・段階ゲイン試聴（`se audition`） |
| 解析・台帳 | `analyze` | 収録音源の文字起こし・音素整列・カバレッジ計測・マーカー近傍の語頭回復 |
| | `map` | 境界 ID マップ・試聴 WAV・下書き台帳・語中切断および静音谷ヒントの生成 |
| | `propose` | 最終完読テイクの採用・リテイク紐付け・統合 `edit.v3` / `edit.v4` 提案（複数話者ディレクトリ自動探索対応） |
| | `probe` | 指定フレーム区間の 20 ms レベル測定・PCM 切り出し・静音窓からの新規境界 ID 発行（`--mint`） |
| 聴取・証跡 | `pack` | オフライン聴取パックの生成（`pack asr`: 文字起こし窓、`pack drop`: 削除区間リール、`pack mix`: 完成音セクション） |
| | `attest` | エージェント実行ログまたは本人確認（`--owner-confirm`）と聴取パックの照合・受領記録の発行 |
| | `reconcile` | 完成音への検聴指摘および任意の `--post-mix-asr` 被覆検査をビルドレポート・SE 配置・タイムラインと突合 |
| 書き出し・QC | `check` | 作品入力・編集台帳・SE 衝突・聴取証跡・公開ビルド成果物の検証 |
| | `build` | 公開ゲート検査を通過した編集版（または `--draft` 試聴版、`--final-asr` で完成音 ASR）のレンダリングと QC |
| | `mix` | SoundCraft によるプラグイン・バス・サイドチェイン仕上げと `mix.wav` / `voice.wav` 同時出力 |
| | `status` | 作品全体の入力・直近のビルド試行・トラック間 SE レベル差の照合 |
| 完成音・抜粋 | `align` | ローカル音素 CTC による完成音と台本の強制整列・WebVTT 字幕出力 |
| | `transcript` | 完成音の文字起こしと台本行への対応付け |
| | `excerpt` | 台本行番号または選択定義に基づく原音・ビルド音・完成音からのクリップ切り出し |

## 外部送信

| コマンド・条件 | 音声の送信先 |
| --- | --- |
| `align`、`install`、`doctor`、`init`、`config`、`script`、`se`、`map`、`propose`、`pack`、`attest`、`reconcile`、`check`、`mix`、`probe`、`status` | ローカルのみ |
| `analyze`、`transcript`、`excerpt --from final`（`--asr-transcript` 指定時） | ローカルのみ（作成したパックを別途外部へ共有する場合は要許可） |
| `analyze`、`transcript`、`excerpt --from final`（`--asr-transcript` 省略時） | `$OTOHANE_HOME/config.toml` に登録した ASR プロバイダ。`when_unavailable = "next"` を指定すると一時障害時のみ次の登録先へ送信 |
| `build` | 既定はローカルのみ。明示フラグ `build --final-asr` 指定時のみ完成した声 WAV を設定済み ASR へ送信 |

外部 API やローカル互換サーバーを登録する手順は [環境設定・作品設定・SE 庫ガイド](docs/ja/setup.md#3-機器設定otohane_homeconfigtoml) を参照してください。Gemini API の無償枠では送信データが製品改善や人手確認に利用される場合があるため、守秘義務のある録音では有償プラン・OpenAI API・ローカル互換サーバー、またはオフラインの `pack asr` を使用してください。

## 保守方針

自社の音声制作で必要な機能と修正を随時反映しています。個別のサポートや要望対応は行いません。機能追加や不具合修正はテスト付きのプルリクエストとして送ってください（[CONTRIBUTING.md](.github/CONTRIBUTING.md)）。

## ドキュメントとライセンス

- [環境設定・作品設定・SE 庫ガイド](docs/ja/setup.md)（`config.toml`、ランタイム導入、`doctor`、プリセット・全パラメータ表、4 段階ハッシュ、N=1 独立公開、Level 0/1/2 SE 庫）
- [日本語 `.txt` 台本記法リファレンス](docs/ja/script-syntax.md)（`u2` / `u2m`、離散定位 `【...】`、並走・裏ベッド・ユニゾン・同時、`[SE: ...]{id=xxx}` と `#stream`、`script inspect`）
- 設定サンプル：[work.example.yaml](docs/work.example.yaml)・[profile.example.toml](docs/profile.example.toml)・[se-library.example.yaml](docs/se-library.example.yaml)・[se-labels.example.yaml](docs/se-labels.example.yaml)・[mix.example.json](docs/mix.example.json)
- [音声編集アーキテクチャ（技術仕様・防衛公開）](docs/ja/architecture.md)
- [Agent Skill](skills/otohane/SKILL.md)（英語: [CLI workflows](skills/otohane/references/cli-workflows.md)・[Agent ASR](skills/otohane/references/agent-asr.md)・[Subtitle alignment](skills/otohane/references/subtitle-alignment.md)・[Configuration and privacy](skills/otohane/references/configuration-and-privacy.md)）
- TLA+ 形式仕様: [ListeningAttestation](formal/listening_attestation/ListeningAttestation.tla)・[ObservationJobs](formal/observation_jobs/ObservationJobs.tla)・[TrackExecution](formal/track_execution/TrackExecution.tla)・[TrackPublication](formal/track_publication/TrackPublication.tla)・[VerifiedAudio](formal/verified_audio/VerifiedAudio.tla)
- プロジェクト文書: [AGENTS.md](AGENTS.md)・[CONTRIBUTING.md](.github/CONTRIBUTING.md)・[SECURITY.md](.github/SECURITY.md)・[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)・[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) から選択できます。外部モデルや依存ソフトウェアの再配布条件については [THIRD_PARTY.md](THIRD_PARTY.md) を確認してください。
