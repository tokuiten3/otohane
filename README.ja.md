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

[パイプライン](#パイプライン) · [導入](#導入) · [使い方](#使い方) · [コマンド一覧](#コマンド一覧) · [外部送信](#外部送信)

`otohane` は、日本語音声制作のための CLI です。収録音源の解析、台本に沿ったカット編集、効果音（SE）の同期配置、品質検査、[SoundCraft](https://github.com/storytold/soundcraft) によるミックス、完成音からの字幕タイムコード生成までを扱います。

音声の聴取と編集判断は CLI の外にいる AI エージェントや人が担い、`otohane` 自体は外部 AI を起動せず、音素整列・区間台帳の検査・聴取証跡の照合・書き出しを決定論的に実行します。同梱の Agent Skill（[`skills/otohane/`](skills/otohane/SKILL.md)）を音声対応エージェントに読ませれば、クラウド音声認識（ASR）の API キーがなくても収録解析から検聴まで一通り動かせます。

## パイプライン

```mermaid
flowchart LR
  S["収録音源 + 台本 (+ SE)"] --> A["pack asr / analyze<br/>文字起こし・音素整列"]
  A --> P["map / propose<br/>境界確定・編集台帳"]
  P --> G["pack drop / attest / check<br/>削除区間の聴取証跡・検査"]
  G --> M["build / mix<br/>SE 同期・SoundCraft ミックス"]
  M --> R["pack mix / reconcile<br/>完成音の検聴・突合"]

  F["完成音 + 台本"] --> L["align<br/>ローカル音素整列"] --> V["alignment.json / .vtt"]
```

- **収録解析と隙間ゼロの区間台帳。** VAD（音声区間検出）を使わずに録音全体を 12〜24 秒の窓へ分割して逐語文字起こしし、ローカルの日本語音素 CTC モデル（Beatrice v4）と内蔵辞書（`jpreprocess`）で各発話のフレーム位置を独立に検証します。原音の全フレームを隙間なく「採用・不採用・未確定」に区分するため、認識漏れや小声・吐息が無音とみなされて消えることはありません。単一話者のほか、複数話者の掛け合いや他話者の裏で持続する演技（ベッド）も扱えます。
- **削除区間の聴取パックと公開ゲート。** 音のある区間を削除するには、その区間を実際に聴いた判定が必要です。`pack drop` が対象区間を前後文脈付きの WAV（または MP4）にまとめ、`attest` が AI エージェントの実行ログ（波形相関・メディアハッシュ・全編網羅）または本人の確認結果を照合します。必須区間の証跡が揃うまで公開用の書き出しは完了しません。証跡を揃える前の確認には、公開版と分離された試聴出力（`build --draft`）を使えます。
- **台本同期 SE と SoundCraft ミックス。** 台本上の指定位置に沿って効果音を配置し、事前試聴（`audition-se`）、同一音源の重なり検査、トラック間の音量差検査を行います。書き出しと仕上げは SoundCraft を通じて実行し、内蔵エフェクトおよび AU / CLAP / VST3 プラグイン、バス・センド、サイドチェイン、ラウドネス／トゥルーピーク上限検査に対応します。SE を含む `mix.wav` と、同じマスターチェーンを通した声のみの `voice.wav` を同時に出力します。
- **完成音の検聴突合とローカル字幕生成。** 書き出した完成音は `pack mix` で台本抜粋付きのセクション（または前回ビルドとの差分周辺）に分割でき、複数の検聴結果と機械検査の所見を `reconcile` で突合できます。編集済みの完成音に字幕タイムコードを付けるだけの用途には、設定ファイルや ASR なしでローカル完結する `align` を単体で使えます。

語彙辞書・編集既定値・SE 素材庫のパスはバイナリ外の機器設定（`$OTOHANE_HOME`）と作品設定（`otohane.profile.toml`）に分離しています。公開ゲート・並行実行・音声キャッシュの不変条件は [`formal/`](formal/listening_attestation/ListeningAttestation.tla) 配下の 4 本の TLA+ 仕様で検証しています。

## 導入

対応環境は macOS 14 以降（Apple silicon）、Linux（glibc 2.28 以降、`x86_64` / `aarch64`）、Windows `x64` です。

| 用途 | 必須ツール | 文字起こし手段 | SoundCraft |
| --- | --- | --- | --- |
| 字幕タイムコード生成（`align`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg（初回 `install` と 48 kHz WAV/FLAC 以外の入力時） | 不要 | 不要 |
| 解析・編集・証跡照合（`analyze`, `map`, `propose`, `pack`, `attest`, `check`, `reconcile`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg | `analyze` で必要（オフラインの `pack asr`、ローカル互換サーバー、またはクラウド API） | 不要 |
| 書き出し・ミックス・完成音検査（`build`, `mix`, `verify`） | `otohane`、Beatrice v4 + ONNX Runtime、FFmpeg | 任意（`OTOHANE_FINAL_ASR=on` 指定時のみ） | 必須 |

### 1. バイナリと外部ツールの配置

1. [Releases](https://github.com/tokuiten3/otohane/releases/latest) から環境に対応するアーカイブ（`aarch64-apple-darwin.tar.gz`、`x86_64-unknown-linux-gnu.tar.gz`、`aarch64-unknown-linux-gnu.tar.gz`、`x86_64-pc-windows-msvc.zip`）と `SHA256SUMS.txt` を取得します。SHA-256 ハッシュを照合してから展開し、`otohane` を `PATH` に通します。
2. [FFmpeg](https://ffmpeg.org/) を導入して `PATH` に通すか `OTOHANE_FFMPEG` で指定します（動画パック `--mp4` を使う場合は `ffprobe` も必要です）。
3. `build` と `mix` を使う場合は [SoundCraft](https://github.com/storytold/soundcraft) を導入し、`soundcraft-cli` を `PATH` に通すか `OTOHANE_SOUNDCRAFT_BINARY` で指定します。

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

### 2. 音素整列ランタイムの登録（初回のみ）

展開したリリースアーカイブ（またはリポジトリ）に含まれる `scripts/export_beatrice_onnx.py` で Beatrice v4 を ONNX へ変換し、[ONNX Runtime v1.26.0（CPU 版）](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0) の共有ライブラリとともに `otohane install` で登録します。変換時のみ Python 3.12 と約 2 GB の空き容量が必要で、登録完了後は Python 不要（実行領域 512 MiB 以上）で動作します。

macOS・Linux:

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx

# Linux では libonnxruntime.so.1.26.0 を指定
OTOHANE_CTC_ONNX_DIR=/path/to/beatrice-onnx \
ORT_DYLIB_PATH=/path/to/libonnxruntime.1.26.0.dylib \
  otohane install --json

otohane install --verify
```

<details>
<summary>Windows PowerShell での登録手順</summary>

Python 3.12（`py -3.12`）で同様に `scripts/export_beatrice_onnx.py` を実行して `beatrice-onnx` を作成し、展開した ONNX Runtime v1.26.0 の `onnxruntime.dll` を指定して登録します。

```powershell
$env:OTOHANE_CTC_ONNX_DIR = 'C:\path\to\beatrice-onnx'
$env:ORT_DYLIB_PATH = 'C:\path\to\onnxruntime.dll'
otohane.exe install --json
Remove-Item Env:OTOHANE_CTC_ONNX_DIR, Env:ORT_DYLIB_PATH
otohane.exe install --verify
```

</details>

変換済みモデルと ONNX Runtime を GitHub Releases や Hugging Face に置いている場合は、SHA-256 指定による検証付きダウンロードでも導入できます（[環境設定と文字起こし](docs/ja/setup.md)）。

## 使い方

### 1. AI エージェントから使う

[`skills/otohane/`](skills/otohane/SKILL.md) をエージェントのスキルディレクトリ（`.agents/skills/otohane` や `~/.claude/skills/otohane` 等）へ配置するか、展開先アーカイブ内の `skills/otohane/SKILL.md` を直接読ませて操作します。

**収録音源のオフライン解析・編集案作成（ASR API キー不要）:**

```text
skills/otohane/SKILL.md を参照し、この作業ディレクトリの Tr1 を編集してください。
文字起こしは外部 API を使わず pack asr でオフライン処理し、analyze --asr-transcript、map、propose、check まで進めて、未採用の台詞や確認が必要な削除区間があれば試聴ビルドの前に一覧で報告してください。
```

**完成音からのローカル字幕生成:**

```text
skills/otohane/SKILL.md を参照し、finished.wav と script.txt から otohane align で JSON と WebVTT 字幕を align_out に出力してください。音声の外部送信と既存ファイルの上書きは行わないでください。
```

### 2. 収録音源から編集・検証・ミックスする

1. **作品ディレクトリと設定を用意する。** UTF-8 の台本と収録音源を置いたディレクトリに `otohane.yaml` を作成し、編集プロファイル（`default` / `narration` / `podcast` / `vocal`）を初期化します。複数話者や裏ベッドを扱う作品は `voices:`、効果音を配置する作品は `se_labels` を定義します（設定項目の一覧は `otohane config schema --json`、`otohane --help`）。

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: recording.wav}
```

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
```

2. **文字起こし・音素整列・編集台帳の生成。** オフラインで文字起こしする場合は `pack asr` で音声窓を書き出し、エージェントまたは人が記入した回答 JSON を `analyze --asr-transcript` に渡します。クラウド API やローカルの OpenAI 互換サーバーを使う場合は `--asr-transcript` を省略します（事前に[外部送信](#外部送信)を確認してください）。

```sh
# オフライン文字起こしを使う場合のみ pack asr を実行して transcript.json を作成
otohane pack asr . --track Tr1 --out asr --json

otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json
```

3. **台帳の確認と試聴ビルド。** `edit.proposed.json`（未採用行がある場合は `unadopted_lines`）を確認・調整して `edit.json` として保存します。SoundCraft があれば、聴取証跡を揃える前に `drafts/` 配下へ試聴版を書き出せます。

```sh
cp edit.proposed.json edit.json
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

4. **削除区間の証跡照合・公開ビルド・ミックス・検聴突合。** 公開版を書き出すには、`pack drop` で抽出した削除区間を聴取し、エージェントの実行ログ（`--log`）または本人確認（`--owner-confirm`）で証跡を作成します。書き出し後、`mix` でプラグインチェーン（[設定例](docs/mix.example.json)）を通して仕上げ、必要に応じて `pack mix` と `reconcile` で完成音の検聴所見を突合します。

```sh
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack --json
otohane attest --pack drop_pack --log session.jsonl --out drop-facts.json --json
# 本人が直接聴取した場合: otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json

otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json
otohane mix --build-report build/.../build-report.json --config docs/mix.example.json --out mix_out --json

otohane pack mix --mix-report mix_out/mix-report.json --out mix_pack --json
otohane reconcile --build-report build/.../build-report.json --findings mix-attestation.json --out reconcile.json --json
```

手元に録音がない場合は、同梱の合成サンプル（[`recording.flac`](crates/cli/tests/data/retake-cue/recording.flac)・[`script.txt`](crates/cli/tests/data/retake-cue/script.txt)・[`truth.json`](crates/cli/tests/data/retake-cue/truth.json)）を使って上記の一連の動作を確認できます。

### 3. 完成音から字幕を作る（`align`）

編集済みの完成音と UTF-8 台本（1 行 1 セリフ、空行は無視）から、行・文単位の時刻を `alignment.json` と `alignment.vtt` に出力します。`otohane.yaml`、ASR、SoundCraft は不要です。言い直しやリテイク合図が残った未編集音源では隣接行がその区間を吸収することがあるため、カット済みの音源に対して実行してください。

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## コマンド一覧

ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。各コマンドのオプションは `otohane <command> --help` で確認できます。終了コードは `0`（`complete`: 完了）、`2`（`incomplete`: 未完了・要確認）、`3`（`waiting_for_user`: 本人判断待ち）、`4`（`not_run`: 入力・依存・証跡不備による拒否）です。

| 区分 | コマンド | 役割 |
| --- | --- | --- |
| 環境・設定 | `install` | 機器設定・既定辞書・音素整列ランタイムの導入と整合性検証（`--verify`） |
| | `config` | 作品プロファイル（`otohane.profile.toml`）の初期化・検証・スキーマ出力 |
| 解析・台帳 | `analyze` | 収録音源の文字起こし・音素整列・マーカー近傍の語頭回復（`--intake` で事前カバレッジ計測） |
| | `map` | 境界 ID マップ・試聴 WAV・下書き台帳・語中切断および静音谷ヒントの生成 |
| | `propose` | 最終完読テイクの採用とリテイク紐付け・隣接区間の統合による編集台帳（`edit.v3` / `edit.v4`）提案 |
| | `probe` | 指定フレーム区間の 20 ms レベル測定・PCM 切り出し・静音窓からの新規境界 ID 発行（`--mint`） |
| 聴取・証跡 | `pack` | オフライン聴取パックの生成（`pack asr`: 文字起こし窓、`pack drop`: 削除区間リール、`pack mix`: 完成音セクション） |
| | `attest` | エージェント実行ログまたは本人確認（`--owner-confirm`）と聴取パックの照合・受領記録の発行 |
| | `reconcile` | 完成音への検聴指摘とビルドレポート・SE 配置・タイムラインの突合および合意集計 |
| 書き出し・QC | `audition-se` | 作品の SE 配置区間の切り出し・段階ゲイン比較 WAV の出力・本人適合判定の記録 |
| | `check` | 作品入力・編集台帳・SE 衝突・聴取証跡・公開ビルド成果物の検証 |
| | `build` | 公開ゲート検査を通過した編集版（または `--draft` 試聴版）のレンダリングと物理/境界 QC |
| | `mix` | SoundCraft によるプラグイン・バス・サイドチェイン仕上げと `mix.wav` / `voice.wav` 同時出力 |
| | `verify` | 公開ビルドに対する適用ゲイン後の削除区間再評価・完成音 ASR 被覆検査・必須クリップ切り出し |
| | `status` | 作品全体の入力・直近のビルド試行・トラック間 SE レベル差の照合 |
| 完成音・抜粋 | `align` | ローカル音素 CTC のみを用いた完成音と台本の強制整列・WebVTT 字幕出力 |
| | `transcript` | 完成音の文字起こしと台本行への対応付け |
| | `excerpt` | 台本行番号または選択定義に基づく原音・ビルド音・完成音からのクリップ切り出し |

## 外部送信

| コマンド・条件 | 音声の送信先 |
| --- | --- |
| `align`、`map`、`propose`、`pack`、`attest`、`reconcile`、`check`、`mix`、`probe`、`audition-se`、`verify`、`status` | ローカルのみ（外部送信なし） |
| `analyze`、`transcript`、`excerpt --from final`（`--asr-transcript` 指定時） | ローカルのみ（作成したパックを別途外部へ共有する場合は要許可） |
| `analyze`、`transcript`、`excerpt --from final`（`--asr-transcript` 省略時） | 設定済みの ASR プロバイダ（未設定時の既定順は OpenAI → Gemini） |
| `build` | 既定はローカルのみ。`OTOHANE_FINAL_ASR=on` 指定時のみ完成した声 WAV を設定済み ASR へ送信 |

> **注意（Gemini への自動フォールバック）:** `~/.otohane/perception.json` が未作成の状態で `~/.otohane/secrets/openai.key` が存在しない（または権限が `600` / `400` 以外）場合、`otohane` は次に Gemini CLI を試行します。Gemini API の無償枠では送信データが製品改善や人手確認に利用される場合があるため、守秘義務のある録音では必ず [環境設定と文字起こし](docs/ja/setup.md#openai-api-のみに制限する) に従って OpenAI API のみ、またはローカル互換サーバーに固定してください。

## 保守方針

自社の音声制作で必要な機能と修正を随時反映しています。個別のサポートや要望対応は行いません。機能追加や不具合修正はテスト付きのプルリクエストとして送ってください（[CONTRIBUTING.md](.github/CONTRIBUTING.md)）。

## ドキュメントとライセンス

- [環境設定と文字起こし](docs/ja/setup.md)（`OTOHANE_HOME`、リモートモデル取得、OpenAI キー配置、ASR プロバイダ固定、ローカル互換サーバー）
- [音声編集アーキテクチャ（技術仕様・防衛公開）](docs/ja/architecture.md)
- [Agent Skill](skills/otohane/SKILL.md)（英語: [CLI workflows](skills/otohane/references/cli-workflows.md)・[Agent ASR](skills/otohane/references/agent-asr.md)・[Subtitle alignment](skills/otohane/references/subtitle-alignment.md)・[Configuration and privacy](skills/otohane/references/configuration-and-privacy.md)）
- TLA+ 形式仕様: [ListeningAttestation](formal/listening_attestation/ListeningAttestation.tla)・[ObservationJobs](formal/observation_jobs/ObservationJobs.tla)・[TrackExecution](formal/track_execution/TrackExecution.tla)・[VerifiedAudio](formal/verified_audio/VerifiedAudio.tla)
- プロジェクト文書: [AGENTS.md](AGENTS.md)・[CONTRIBUTING.md](.github/CONTRIBUTING.md)・[SECURITY.md](.github/SECURITY.md)・[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)・[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) から選択できます。外部モデルや依存ソフトウェアの再配布条件については [THIRD_PARTY.md](THIRD_PARTY.md) を確認してください。
