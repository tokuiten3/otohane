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

[導入](#導入) · [字幕](#字幕) · [粗編集](#粗編集) · [AI エージェント](#ai-エージェントから使う) · [送信先](#送信先)

`otohane` は、日本語音声の編集者、ナレーション・ボイスドラマ制作者、字幕制作者向けの Rust 製 CLI です。完成音と台本からローカルのみで字幕用タイムコードを生成でき、収録素材からの粗編集では音声認識の欠落や小声・呼吸を無音と誤認して誤削除する事故を防ぎつつ言い直しを除き、カットの検証から [SoundCraft](https://github.com/storytold/soundcraft)（ヘッドレス音声ミキサー CLI）によるミックスまで行えます。ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。

同梱の合成サンプル（[`recording.flac`](crates/cli/tests/data/retake-cue/recording.flac)・[`script.txt`](crates/cli/tests/data/retake-cue/script.txt)・[`truth.json`](crates/cli/tests/data/retake-cue/truth.json)）では、「冷たい紅茶」と言いかけて「温かい紅茶」に言い直します。粗編集で残すのは読み切ったセリフです。

| 録音発話 | 編集結果 |
| --- | --- |
| おかえりなさい。今日も一日、お疲れさま。 | 採用 |
| 冷たい紅茶を…… | 落とす |
| あ、ごめんなさい、もう一回いきます。 | 落とす |
| 温かい紅茶を淹れたから、少しゆっくりしていってね。 | 採用 |

```mermaid
flowchart LR
  A["完成音と台本"] --> B[align] --> C["alignment.json + alignment.vtt"]
  D["収録素材と台本"] --> E[analyze] --> F[map] --> G[propose] --> H["確認・check"] --> I["build (--draft) / mix"]
```

## 導入

### 用途別の必要環境

| 用途 | `otohane` CLI | FFmpeg | Beatrice v4 + ONNX Runtime | 文字起こし（クラウド / ローカル / Agent ASR） | SoundCraft |
| --- | --- | --- | --- | --- | --- |
| 字幕タイムコード（`align`） | 必須 | 初期 `install` と 48 kHz WAV/FLAC 以外の入力で必須 | 必須 | 不要 | 不要 |
| 粗編集（`analyze` → `propose` → `check`） | 必須 | 必須 | 必須 | 必須（既定: OpenAI → Gemini、またはオフライン Agent ASR） | 不要 |
| 試聴・ミックス（`build`, `mix`） | 必須 | 必須 | 必須 | 任意（`OTOHANE_FINAL_ASR=on` のみ） | 必須 |

対応 OS: macOS 14 以降（Apple silicon）、glibc 2.28 以降の Linux（`x86_64` または `aarch64`）、Windows `x64`。

### 1. `otohane` 実行ファイルを取得する

[Releases](https://github.com/tokuiten3/otohane/releases/latest) から、バージョン番号の後ろが下表と一致するアーカイブと `SHA256SUMS.txt` を取得します。

| OS | CPU | ファイル名の末尾 |
| --- | --- | --- |
| macOS 14+ | Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Linux (glibc 2.28+) | x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux (glibc 2.28+) | arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| Windows | x64 | `x86_64-pc-windows-msvc.zip` |

ハッシュを `SHA256SUMS.txt` の該当行と照合し、一致したら展開して `otohane` に `PATH` を通します。

```sh
# macOS
shasum -a 256 otohane-*.tar.gz
# Linux
sha256sum otohane-*.tar.gz
```

```powershell
Get-FileHash otohane-*.zip -Algorithm SHA256
```

macOS の Gatekeeper や Windows の SmartScreen が警告したら、実行前に配布元とハッシュを再確認してください。配置後に `otohane --version` で動作を確認できます。

<details>
<summary>任意: ソースからビルドする場合</summary>

Git、C コンパイラ、[rustup](https://rustup.rs/) と[指定ツールチェーン](rust-toolchain.toml)が必要です。

macOS・Linux:

```sh
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
mkdir -p ~/.local/bin
install -m 755 target/release/otohane ~/.local/bin/otohane
```

Windows PowerShell:

```powershell
git clone https://github.com/tokuiten3/otohane.git
cd otohane
cargo build --release --locked --bin otohane
New-Item -ItemType Directory -Force "$env:LOCALAPPDATA\otohane"
Copy-Item target\release\otohane.exe "$env:LOCALAPPDATA\otohane\otohane.exe"
```

</details>

### 2. FFmpeg（および必要に応じ SoundCraft）を導入する

- **FFmpeg（必須）。** [FFmpeg](https://ffmpeg.org/) を `PATH` に通すか `OTOHANE_FFMPEG` で指定します。動画出力（`--mp4`）には `ffprobe` も必要です。
- **SoundCraft（`build` と `mix` のみ必須）。** [SoundCraft](https://github.com/storytold/soundcraft) を導入し、`soundcraft-cli` を `PATH` に置くか `OTOHANE_SOUNDCRAFT_BINARY` を設定します。[ミックス設定例](docs/mix.example.json)も参照してください。

### 3. Beatrice v4 ONNX と ONNX Runtime を導入する（`align`・`analyze` 双方で必須）

ローカル音素整列には日本語音素 CTC モデル（Beatrice v4）と CPU 版 ONNX Runtime を使用します。展開したリリースアーカイブ（またはリポジトリルート）には `scripts/export_beatrice_onnx.py` が同梱されているため、そこで一度だけ変換を実行します。変換には Python 3.12 と約 2 GB の空き容量が必要ですが、`otohane install` 完了後は Python 不要となり、実行時の配置領域には 512 MiB 以上の空き容量があれば動作します。

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

Windows では `py -3.12` を使い、`bin` を `Scripts` に置き換えます。

続いて [ONNX Runtime v1.26.0 の CPU 版アーカイブ](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0)を展開し、`lib` 内のバージョン番号付き共有ライブラリを `ORT_DYLIB_PATH` に指定して `otohane install` を実行します。

macOS・Linux:

```sh
export OTOHANE_CTC_ONNX_DIR=/absolute/path/to/beatrice-onnx
export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.1.26.0.dylib
# Linux: export ORT_DYLIB_PATH=/absolute/path/to/libonnxruntime.so.1.26.0
otohane install --json
unset OTOHANE_CTC_ONNX_DIR ORT_DYLIB_PATH
otohane install --verify
```

Windows PowerShell:

```powershell
$env:OTOHANE_CTC_ONNX_DIR = 'C:\models\beatrice-onnx'
$env:ORT_DYLIB_PATH = 'C:\ort\onnxruntime.dll'
otohane.exe install --json
Remove-Item Env:OTOHANE_CTC_ONNX_DIR, Env:ORT_DYLIB_PATH
otohane.exe install --verify
```

検証済みの ONNX モデルと ONNX Runtime を GitHub Releases や Hugging Face に配置している場合は、`OTOHANE_CTC_ONNX_URL` / `_SHA256` による検証付きリモート取得にも対応しています（[docs/ja/perception-cloud.md](docs/ja/perception-cloud.md#配布-url-から検証付きで取得する)）。

## 字幕

`otohane align` は Beatrice v4 と内蔵 `jpreprocess` だけを使い、完全ローカルで行・文単位の時刻を `alignment.json` と `alignment.vtt` に出力します。ASR、`otohane.yaml`、SoundCraft は不要です。

> **完成音専用です。** 言い直しやリテイク合図が残った録音（`retake-cue/recording.flac` 等）に使うと、隣接する行がその区間まで伸びても `aligned` と報告されることがあります。

UTF-8 の `script.txt`（1 行 1 セリフ、空行は無視）を用意します。

```text
おかえりなさい。今日も一日、お疲れさま。
温かい紅茶を淹れたから、少しゆっくりしていってね。
```

実行コマンド:

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

`align_out/alignment.vtt` の出力例:

```vtt
WEBVTT

00:00:00.400 --> 00:00:02.120
おかえりなさい。

00:00:02.120 --> 00:00:04.160
今日も一日、お疲れさま。
```

`alignment.json` のスキーマ、`--star-logp`、翻訳字幕への変換手順は [subtitle-alignment.md](skills/otohane/references/subtitle-alignment.md)（英語）を参照してください。

## 粗編集

収録素材と UTF-8 台本から編集台帳（単一話者 `audio:` は `otohane.edit.v3`、複数話者 `voices:` は `otohane.edit.v4`）を作成し、`build --draft` で試聴版を生成、不採用区間をオフライン検証（`pack` / `attest` / `reconcile`）し、必要に応じて SoundCraft でミックスします。

1. **作業ディレクトリを用意する。** UTF-8 の `script.txt` と録音と同じディレクトリに `otohane.yaml` を保存します（同梱の [`retake-cue/recording.flac`](crates/cli/tests/data/retake-cue/recording.flac) と [`retake-cue/script.txt`](crates/cli/tests/data/retake-cue/script.txt) を使う場合は `audio: {edit: recording.flac}` にすればすぐ試せます）。

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

2. **`analyze` を実行する前に文字起こしの送信先を選ぶ:**
   - **クラウド ASR（既定）:** `~/.otohane/perception.json` がない場合、`analyze` は **OpenAI を最初に試し、利用できない場合は Gemini へ自動フォールバック**します。[送信先](#送信先)で OpenAI API キーを登録し、守秘義務のある録音を扱う場合は [docs/ja/perception-cloud.md](docs/ja/perception-cloud.md#openai-api-のみに制限する) に従って OpenAI のみに固定してください（無償枠の Gemini には送らないでください）。
   - **オフライン / 外部送信なし:** [Agent ASR](skills/otohane/references/agent-asr.md)（英語、`otohane pack asr` + `--asr-transcript FILE`）または[ローカルの OpenAI 互換サーバー](docs/ja/perception-cloud.md#ローカルの-openai-互換サーバーを使う)を使用します。

3. **初期化から試聴版（`build --draft`）まで実行する:**

```sh
# otohane.profile.toml を生成（プリセット: default, narration, podcast, vocal）
otohane config init --preset narration
otohane config validate . --json
otohane check . --json

# 文字起こし・境界マップ生成・リテイク削除案の作成
otohane analyze . --out analysis --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json

# edit.proposed.json（および unadopted_lines）を確認・必要に応じ調整し、edit.json として保存
cp edit.proposed.json edit.json

# 編集計画を検証し、drafts/ 下に試聴版を生成（build には SoundCraft が必要）
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json
```

試聴後の不採用区間オフライン検証（`pack drop` → `attest`）、公開版 `build`、`mix` の手順は [cli-workflows.md](skills/otohane/references/cli-workflows.md)（英語）を参照してください。

## AI エージェントから使う

リポジトリとリリースアーカイブには、そのまま使える Agent Skill（[`skills/otohane/`](skills/otohane/SKILL.md)）を同梱しています。

- **Skill 対応エージェント（Claude Code・Codex・Cursor 等）:** `skills/otohane/` をエージェントのスキル配置先（例: `.agents/skills/otohane` や `~/.claude/skills/otohane`）へコピーするか、展開先アーカイブ内の `skills/otohane/SKILL.md` を直接読ませます。
- **アーカイブを手元に置かない場合:** プロンプトから GitHub の raw URL を直接指定できます。

**例 1 — ローカル字幕生成（外部送信なし）:**

```text
skills/otohane/SKILL.md（または https://raw.githubusercontent.com/tokuiten3/otohane/main/skills/otohane/SKILL.md）を読んでください。
導入状態を確認し、finished.wav と script.txt をローカルで照合して、align_out に JSON と WebVTT を出力してください。音声の外部送信と既存ファイルの上書きは禁止です。
```

**例 2 — Agent ASR を使ったオフライン粗編集:**

```text
skills/otohane/SKILL.md と skills/otohane/references/agent-asr.md を読んでください。
この作業ディレクトリの Tr1 に対して pack asr を実行し、クラウド ASR へ送信せずオフラインで窓ごとに書き起こしたうえで、analyze --asr-transcript、map、propose、check まで実行してください。build の手前で止めて unadopted_lines があれば報告してください。
```

## 送信先

| 操作 | 音声の送信先 |
| --- | --- |
| `align` | ローカルのみ |
| `pack asr`, `--asr-transcript FILE` | パックを自分で共有しない限りローカルのみ |
| `analyze`, `transcript`, `excerpt --from final` で `--asr-transcript` なし | 設定した ASR サービス（既定は OpenAI、利用不可時は Gemini へ自動フォールバック） |
| `build` | 既定はローカル。`OTOHANE_FINAL_ASR=on` のときだけ完成した声の WAV を ASR に送信 |

> **重要（Gemini への自動フォールバック）:** `~/.otohane/perception.json` がない場合、`~/.otohane/secrets/openai.key` が未配置または権限が `600`/`400` 以外だと、自動的に次の Gemini CLI を試します。Gemini API の無償サービスでは、送信内容を Google が製品改善や人手確認に利用することがあります。守秘義務のある録音には使わず、[docs/ja/perception-cloud.md](docs/ja/perception-cloud.md#openai-api-のみに制限する) に従って OpenAI のみ、またはローカルサーバーへ制限してください。

- **Agent ASR によるオフライン文字起こし。** `pack asr` でトラックや完成 WAV を書き出し、許可を得た人間または音声対応 AI リスナーに書き起こしてもらった回答を `--asr-transcript` で渡します。手順は [Agent ASR](skills/otohane/references/agent-asr.md)（英語）を参照してください。音声を外部の聴取者へ渡す前に必ず許可を得てください。

<details>
<summary>OpenAI API キーの登録</summary>

次のコマンドを実行し、入力待ちになったらキーを入力します（`$OTOHANE_HOME/secrets` が未作成でも自動で作成します）。

macOS・Linux:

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

</details>

## 保守方針

自社制作に必要な改善を随時反映します。個別サポートは行いません。機能追加はテスト付きのプルリクエストでお願いします。[CONTRIBUTING.md](.github/CONTRIBUTING.md) を参照してください。

## 資料とライセンス

- [文字起こしとローカル整列の設定](docs/ja/perception-cloud.md)
- [Agent Skill と CLI 概要](skills/otohane/SKILL.md)（英語: [CLI 操作手順](skills/otohane/references/cli-workflows.md)、[字幕アライメント](skills/otohane/references/subtitle-alignment.md)、[Agent ASR](skills/otohane/references/agent-asr.md)、[プライバシーとキャッシュ](skills/otohane/references/configuration-and-privacy.md)）
- [アーキテクチャ（技術仕様・防衛公開）](docs/ja/architecture.md)
- プロジェクト文書: [AGENTS.md](AGENTS.md)、[CONTRIBUTING.md](.github/CONTRIBUTING.md)、[SECURITY.md](.github/SECURITY.md)、[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)、[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) を選べます。モデルや外部ツールを再配布する前に、[第三者の条件](THIRD_PARTY.md)を確認してください。
