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

[設計思想](#設計思想) · [導入](#導入) · [AI エージェント](#ai-エージェントから使う) · [制作フロー](#制作フロー) · [字幕](#字幕) · [送信先](#送信先)

`otohane` は、AI エージェントや制作者が日本語の収録素材から完成版・字幕まで一貫して仕上げるための、決定論的な音声制作 CLI 基盤です。聴き分けや編集判断といった「知性」は外側の AI エージェントや本人に委ね、`otohane` 自体はローカル音素整列、隙間ゼロの区間台帳、台本同期 SE と品質検査、独立聴取の証跡照合、[SoundCraft](https://github.com/storytold/soundcraft) 経由のヘッドレス DAW ミックス、ローカル字幕タイムコード生成を担います。ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。

同梱の合成サンプル（[`recording.flac`](crates/cli/tests/data/retake-cue/recording.flac)・[`script.txt`](crates/cli/tests/data/retake-cue/script.txt)・[`truth.json`](crates/cli/tests/data/retake-cue/truth.json)）では、「冷たい紅茶」と言いかけて「温かい紅茶」に言い直します。編集で残すのは読み切ったセリフで、音のある非発話区間は確認対象として保持します。

| 録音発話 | 編集結果 |
| --- | --- |
| おかえりなさい。今日も一日、お疲れさま。 | 採用 |
| 冷たい紅茶を…… | 落とす |
| あ、ごめんなさい、もう一回いきます。 | 落とす |
| 温かい紅茶を淹れたから、少しゆっくりしていってね。 | 採用 |

```mermaid
flowchart LR
  D["収録素材と台本 (+ SE)"] --> E["pack asr / analyze"] --> F[map] --> G[propose] --> H["pack drop / attest / check"] --> I["build (--draft) / mix"] --> J["pack mix / reconcile"]
  A["完成音と台本"] --> B[align] --> C["alignment.json + alignment.vtt"]
```

## 設計思想

- **知性と実行・検証の分離。** `otohane` は内部から外部 AI CLI を起動せず、エージェントループも抱えません。文字起こし（`pack asr`）や聴取判定（`pack drop`・`pack mix`）は外側の音声対応 AI エージェントや本人が担い、`otohane` は配信・波形/ハッシュ照合・台帳の完全被覆・公開ゲートをオフラインで決定論的に検証します（`attest`・`check`・`reconcile`）。
- **汎用 ASR の弱点を構造で吸収する。** 特定ドメインの専用 ASR に依存せず、全尺 12〜24 秒窓（VAD なし）、ローカル音素 CTC 強制整列（Beatrice v4 + 内蔵 `jpreprocess`）、音響活動計測、実聴証跡を組み合わせることで、認識欠落や小声・呼吸を無音と誤認して誤削除する事故を防ぎます。
- **粗カットにとどまらない一貫制作ハブ。** 単一話者（`otohane.edit.v3`）と複数話者・持続裏ベッド（`otohane.edit.v4`・`voice.script.v1`）、台本同期 SE の配置・試聴・衝突/音量 QC（`se_labels`・`audition-se`）、SoundCraft 経由のヘッドレス DAW ミックス（AU/CLAP/VST3 プラグイン・バス・センド・サイドチェイン・`mix.wav`/`voice.wav` 同一マスター同時出力・LUFS/True Peak ゲート）、完成音からのローカル字幕整列（`align`）を単一の時間軸で扱います。
- **エンジンと作品設定の分離・形式検証。** 語彙・編集既定値・SE 素材庫はバイナリの外（`$OTOHANE_HOME/config/` と作品ごとの `otohane.profile.toml`）に分離し、AI が `config schema --json` で参照・調整できます。公開ゲート・並行実行・音声検証の不変条件は 4 本の TLA+ 形式仕様（[`formal/`](formal/listening_attestation/ListeningAttestation.tla)）でモデル検査しています。

## 導入

### 用途別の必要環境

| 用途 | `otohane` CLI | FFmpeg | Beatrice v4 + ONNX Runtime | 文字起こし（Agent ASR / クラウド / ローカル） | SoundCraft |
| --- | --- | --- | --- | --- | --- |
| 字幕タイムコード（`align`） | 必須 | 初期 `install` と 48 kHz WAV/FLAC 以外の入力で必須 | 必須 | 不要 | 不要 |
| 解析・編集・証跡検証（`pack`, `analyze`, `map`, `propose`, `attest`, `check`, `reconcile`） | 必須 | 必須 | 必須 | `analyze` で必須（API キー不要のオフライン Agent ASR、ローカルサーバー、または既定 OpenAI → Gemini） | 不要 |
| 試聴・書き出し・DAW ミックス（`build`, `mix`, `verify`） | 必須 | 必須 | 必須 | 任意（`OTOHANE_FINAL_ASR=on` のみ） | 必須 |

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
- **SoundCraft（`build` と `mix` で必須）。** [SoundCraft](https://github.com/storytold/soundcraft) を導入し、`soundcraft-cli` を `PATH` に置くか `OTOHANE_SOUNDCRAFT_BINARY` を設定します。[ミックス設定例](docs/mix.example.json)も参照してください。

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

## AI エージェントから使う

`otohane` の主用途は、同梱の Agent Skill（[`skills/otohane/`](skills/otohane/SKILL.md)）を介した音声対応 AI エージェントからの駆動です。音声を聴けるエージェントがあれば、別途クラウド ASR の API キーを用意しなくても解析から聴取検証まで一貫して進められます。

- **Skill 対応エージェント（Claude Code・Codex・Antigravity・Cursor 等）:** `skills/otohane/` をエージェントのスキル配置先（例: `.agents/skills/otohane` や `~/.claude/skills/otohane`）へコピーするか、展開先アーカイブ内の `skills/otohane/SKILL.md` を直接読ませます。
- **アーカイブを手元に置かない場合:** プロンプトから GitHub の raw URL を直接指定できます。

**例 1 — オフライン編集・聴取検証（ASR API キー不要）:**

```text
skills/otohane/SKILL.md、skills/otohane/references/agent-asr.md、skills/otohane/references/cli-workflows.md を読んでください。
この作業ディレクトリの Tr1 に対して pack asr を実行し、クラウド ASR へ送信せずオフラインで窓ごとに書き起こしたうえで、analyze --asr-transcript、map、propose、check まで実行してください。build の手前で止めて unadopted_lines があれば報告してください。
```

**例 2 — ローカル字幕生成（外部送信なし）:**

```text
skills/otohane/SKILL.md（または https://raw.githubusercontent.com/tokuiten3/otohane/main/skills/otohane/SKILL.md）を読んでください。
導入状態を確認し、finished.wav と script.txt をローカルで照合して、align_out に JSON と WebVTT を出力してください。音声の外部送信と既存ファイルの上書きは禁止です。
```

## 制作フロー

作業ディレクトリに収録素材・UTF-8 台本・任意の SE 定義（`se_labels`）・作品プロファイルを置き、検証済みの編集台帳（単一話者 `audio:` は `otohane.edit.v3`、複数話者 `voices:` は `otohane.edit.v4`）を作成します。試聴版（`build --draft`）や公開版（`build`）を書き出し、不採用区間と完成音をオフラインで聴取検証（`pack` / `attest` / `reconcile`）し、必要に応じて SoundCraft でプラグインミックス（`mix`）まで行えます。

1. **作業ディレクトリを用意する。** UTF-8 の `script.txt` と録音と同じディレクトリに `otohane.yaml` を保存します（同梱の [`retake-cue/recording.flac`](crates/cli/tests/data/retake-cue/recording.flac) と [`retake-cue/script.txt`](crates/cli/tests/data/retake-cue/script.txt) を使う場合は `audio: {edit: recording.flac}` にすればすぐ試せます）。

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

2. **作品プロファイルを初期化する。** `otohane config init` はエンジン本体に触れずに間や余白の基準を調整する `otohane.profile.toml` を生成します（プリセット: `default`＝最小無音 3.0 秒・前後余白 0.75 秒、`narration`＝最小無音 2.5 秒、`podcast`＝最小無音 2.0 秒・前後余白 0.35 秒、`vocal`＝最小無音 4.0 秒・前後余白 1.0 秒）。調整可能な全項目は `otohane config schema --json` で確認できます。

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
```

3. **文字起こしの方式を選ぶ:**
   - **オフライン Agent ASR（API キー不要）:** `otohane pack asr . --track Tr1 --out asr --json` で窓を書き出し、[Agent ASR](skills/otohane/references/agent-asr.md)（英語）に沿って音声対応エージェントまたは本人が書き起こした結果を `analyze --asr-transcript transcript.json` へ渡します。
   - **クラウド ASR / ローカル OpenAI 互換サーバー:** `~/.otohane/perception.json` がない場合、`analyze` は **OpenAI を最初に試し、利用できない場合は Gemini へ自動フォールバック**します。[送信先](#送信先)で OpenAI API キーを登録し、守秘義務のある録音を扱う場合は [docs/ja/perception-cloud.md](docs/ja/perception-cloud.md#openai-api-のみに制限する) に従って OpenAI のみに固定するか、[ローカルの OpenAI 互換サーバー](docs/ja/perception-cloud.md#ローカルの-openai-互換サーバーを使う)を指定してください。

4. **解析・編集案・聴取証跡・書き出し・ミックスを実行する:**

```sh
# 解析（オフライン Agent ASR 時は --asr-transcript transcript.json を指定）・境界マップ・リテイク削除案
otohane analyze . --out analysis [--asr-transcript transcript.json] --json
otohane map . --track Tr1 --analysis analysis --out map_dir --json
otohane propose . --track Tr1 --analysis analysis --map map_dir/map.json --out edit.proposed.json --json

# edit.proposed.json（および unadopted_lines）を確認・調整し、edit.json として保存
cp edit.proposed.json edit.json

# 編集計画を検証し、drafts/ 下に試聴版を生成（build には SoundCraft が必要）
otohane check . --analysis analysis --edit edit.json --map map_dir --json
otohane build . --analysis analysis --edit edit.json --map map_dir --draft --json

# 公開版の作成: 不採用区間の聴取パック出力 → 独立証跡照合 → build → SoundCraft ミックス
otohane pack drop . --track Tr1 --edit edit.json --out drop_pack --json
otohane attest --pack drop_pack --verdicts verdicts.json --owner-confirm --out drop-facts.json --json
otohane build . --analysis analysis --edit edit.json --map map_dir --drop-heard drop-facts.json --json
otohane mix --build-report build/.../build-report.json --config docs/mix.example.json --out mix_out --json
```

複数話者 `voices:` と持続裏ベッド（`bed_start`・`bed_stop`・`overlay_gain_db`）、SE 同期・試聴・衝突検査（`se_labels`・`audition-se`・`se_stream_conflict`）、SoundCraft のバス・センド・サイドチェイン・外部プラグイン（`mix`）、エージェントログ照合（`attest --log`）、完成音突合（`pack mix`・`reconcile`）の詳細は [cli-workflows.md](skills/otohane/references/cli-workflows.md)（英語）を参照してください。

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
- [アーキテクチャ（設計原則・技術仕様・防衛公開）](docs/ja/architecture.md)
- TLA+ 形式仕様: [ListeningAttestation](formal/listening_attestation/ListeningAttestation.tla)・[ObservationJobs](formal/observation_jobs/ObservationJobs.tla)・[TrackExecution](formal/track_execution/TrackExecution.tla)・[VerifiedAudio](formal/verified_audio/VerifiedAudio.tla)
- プロジェクト文書: [AGENTS.md](AGENTS.md)、[CONTRIBUTING.md](.github/CONTRIBUTING.md)、[SECURITY.md](.github/SECURITY.md)、[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)、[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) を選べます。モデルや外部ツールを再配布する前に、[第三者の条件](THIRD_PARTY.md)を確認してください。
