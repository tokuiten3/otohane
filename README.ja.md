[English](README.md) | 日本語

<h1>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/otohane-wordmark-dark.svg">
    <img src="assets/otohane-wordmark-light.svg" alt="otohane" width="260">
  </picture>
</h1>

[![CI](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml/badge.svg)](https://github.com/tokuiten3/otohane/actions/workflows/ci.yml)
[![Latest release](https://img.shields.io/github/v/release/tokuiten3/otohane?label=Latest%20release)](https://github.com/tokuiten3/otohane/releases/latest)
[![Platforms](https://img.shields.io/github/actions/workflow/status/tokuiten3/otohane/release.yml?label=Platforms%3A%20macOS%20%7C%20Linux%20%7C%20Windows)](https://github.com/tokuiten3/otohane/actions/workflows/release.yml)
[![License](https://img.shields.io/github/license/tokuiten3/otohane?label=License%3A%20MIT%20OR)](LICENSE-MIT)

[導入](#導入) · [字幕](#字幕) · [粗編集](#粗編集) · [AI エージェント](#ai-エージェントから使う) · [送信先](#送信先)

`otohane` は、日本語台本と録音の照合、粗編集、カットの検証、SoundCraft を使ったミックスを行う Rust 製 CLI です。ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。

[テスト音声の正解データ](crates/cli/tests/data/retake-cue/truth.json)では、「冷たい紅茶」と言いかけて「温かい紅茶」に言い直します。粗編集で残すのは読み切ったセリフです。

| 録音発話 | 編集結果 |
| --- | --- |
| おかえりなさい。今日も一日、お疲れさま。 | 採用 |
| 冷たい紅茶を…… | 落とす |
| あ、ごめんなさい、もう一回いきます。 | 落とす |
| 温かい紅茶を淹れたから、少しゆっくりしていってね。 | 採用 |

```mermaid
flowchart LR
  A["台本と音声"] --> B[align] --> C[JSON + WebVTT]
  A --> D[analyze] --> E[propose] --> F["カット確認"] --> G["build / mix"]
```

## 導入

[Releases](https://github.com/tokuiten3/otohane/releases/latest) から、バージョン番号の後ろが下表と一致するファイルと `SHA256SUMS.txt` を取得します。

| OS | CPU | ファイル名の末尾 |
| --- | --- | --- |
| macOS 14+ | Apple silicon | `aarch64-apple-darwin.tar.gz` |
| Linux (glibc 2.28+) | x64 | `x86_64-unknown-linux-gnu.tar.gz` |
| Linux (glibc 2.28+) | arm64 | `aarch64-unknown-linux-gnu.tar.gz` |
| Windows | x64 | `x86_64-pc-windows-msvc.zip` |

ハッシュを `SHA256SUMS.txt` の該当行と照合します。一致したら展開し、実行ファイルに `PATH` を通します。

```sh
# macOS
shasum -a 256 otohane-*.tar.gz
# Linux
sha256sum otohane-*.tar.gz
```

```powershell
Get-FileHash otohane-*.zip -Algorithm SHA256
```

macOS の Gatekeeper や Windows の SmartScreen が警告したら、実行前に配布元とハッシュを再確認してください。

- **OS。** macOS 14 以降（arm64）、glibc 2.28 以降の Linux（x86_64 または aarch64）、Windows x64 のいずれか。CPU 整列用に 512 MiB 以上の空き容量とダウンロード分の容量が必要です。
- **音声と動画。** [FFmpeg](https://ffmpeg.org/) を `PATH` に通すか `OTOHANE_FFMPEG` で指定します。動画出力（`--mp4`）には `ffprobe` も必要です。
- **ミックス。** `build` と `mix` にのみ [SoundCraft](https://github.com/storytold/soundcraft) が必要です。`OTOHANE_SOUNDCRAFT_BINARY` を設定するか、`soundcraft-cli` を `PATH` に置きます。[ミックス設定例](docs/mix.example.json)も参照してください。

<details>
<summary>CLI をビルドする</summary>

- **ビルド環境。** Git、C コンパイラ、[rustup](https://rustup.rs/) と[指定ツールチェーン](rust-toolchain.toml)が必要です。

ビルドした実行ファイルを `PATH` に配置します。導入後は、音声コマンドの実行にリポジトリも Python も不要です。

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

整列には別途 Beatrice v4 と ONNX Runtime が必要です。変換スクリプトを使うため、[ソースコード](https://github.com/tokuiten3/otohane/releases/latest)を取得してルートディレクトリに移動します。

<details>
<summary>Beatrice v4 を ONNX へ変換する / 整列ランタイムを導入する</summary>

リポジトリのルートで、Beatrice v4 FP32 の変換を一度だけ実行します。Python 3.12 と約 2 GB の空き容量が必要です。PyTorch はこの変換手順だけで使用します。

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

Windows では `py -3.12` を使い、`bin` を `Scripts` に置き換えます。

[ONNX Runtime の CPU 版アーカイブ](https://github.com/microsoft/onnxruntime/releases/tag/v1.26.0)を展開し、`lib` 内のバージョン番号付き共有ライブラリを `ORT_DYLIB_PATH` に指定します。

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

</details>

## 字幕

`otohane align` は Beatrice v4 と内蔵 `jpreprocess` を使って行・文単位の時刻を求め、`alignment.json` と `alignment.vtt` に出力します。ASR、`otohane.yaml`、SoundCraft は不要です。

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## 粗編集

- `propose` は各行で最後に読み切ったテイクを採用し、不確かな読みを確認対象に残します。
- `pack`、`attest`、`reconcile` で不採用区間と完成音をオフライン検証します。
- 1 名以上の話者を扱う `voices` は `otohane.edit.v4`、従来の単一話者 `audio` は `otohane.edit.v3` を使います。
- `build --draft` は公開せずに試聴版だけを生成します。

UTF-8 の台本と録音と同じディレクトリに `otohane.yaml` を保存します。

```yaml
work_id: demo
output: build
tracks: [Tr1]
script: script.txt
audio: {edit: edit.wav}
```

同じディレクトリで次のコマンドを実行します。最後のコマンドは `--asr-transcript FILE` を付けない限り、設定済みの ASR プロバイダを使います。

```sh
otohane config init --preset narration
otohane config validate . --json
otohane check . --json
otohane analyze . --out analysis --json
```

## AI エージェントから使う

```text
次の手順を読んでください。
https://raw.githubusercontent.com/tokuiten3/otohane/main/skills/otohane/SKILL.md
導入状態を確認し、finished.wav と script.txt をローカルで照合して、align_out に JSON と WebVTT を出力してください。音声の外部送信と既存ファイルの上書きは禁止です。
```

## 送信先

| 操作 | 音声の送信先 |
| --- | --- |
| `align` | ローカルのみ |
| `pack asr`, `--asr-transcript FILE` | パックを自分で共有しない限りローカルのみ |
| `analyze`, `transcript`, `excerpt --from final` で `--asr-transcript` なし | 設定した ASR サービス（既定は OpenAI、失敗時は Gemini） |
| `build` | 既定はローカル。`OTOHANE_FINAL_ASR=on` のときだけ完成した声の WAV を ASR に送信 |

- **Agent ASR によるオフライン文字起こし。** `pack asr` でトラックや完成 WAV を書き出し、回答を `--asr-transcript` で渡します。手順は [Agent ASR](skills/otohane/references/agent-asr.md) を参照してください。音声を聴取者へ渡す前に許可を得てください。

<details>
<summary>OpenAI API キーの登録</summary>

OpenAI の API キーを登録するには、次のコマンドを実行し、入力待ちになったらキーを入力します。

macOS・Linux:

```sh
machine=${OTOHANE_HOME:-$HOME/.otohane}
read -rs OPENAI_KEY
[ -n "$OPENAI_KEY" ] && (umask 077; cd "$machine/secrets" && printf %s "$OPENAI_KEY" > openai.key.new && mv -f openai.key.new openai.key); unset OPENAI_KEY
```

Windows PowerShell:

```powershell
$machine = if ($env:OTOHANE_HOME) { $env:OTOHANE_HOME } else { Join-Path $env:LOCALAPPDATA 'otohane' }
$key = Read-Host -MaskInput 'OpenAI API key'
if ($key) { [System.IO.File]::WriteAllText((Join-Path $machine 'secrets\openai.key'), $key, (New-Object System.Text.UTF8Encoding($false))) }
Remove-Variable key
```

</details>

## 保守方針

自社制作に必要な改善を随時反映します。個別サポートは行いません。機能追加はテスト付きのプルリクエストでお願いします。[CONTRIBUTING.md](.github/CONTRIBUTING.md) を参照してください。

## 資料とライセンス

- [アーキテクチャ](docs/ja/architecture.md)
- [文字起こしとローカル整列の設定](docs/ja/perception-cloud.md)
- [CLI 操作手順](skills/otohane/SKILL.md)
- [プライバシーとキャッシュ](skills/otohane/references/configuration-and-privacy.md)
- プロジェクト文書: [AGENTS.md](AGENTS.md)、[CONTRIBUTING.md](.github/CONTRIBUTING.md)、[SECURITY.md](.github/SECURITY.md)、[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)、[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) を選べます。モデルや外部ツールを再配布する前に、[第三者の条件](THIRD_PARTY.md)を確認してください。
