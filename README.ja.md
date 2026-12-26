[English](README.md) | 日本語

# otohane

`otohane` は、日本語台本と録音の照合、粗編集、カットの検証、SoundCraft を使ったミックスを行う Rust 製 CLI です。ヘルプと診断メッセージは日本語、JSON のキーと状態コードは英語で出力します。

- `propose` は各行で最後に読み切ったテイクを採用し、不確かな読みを確認対象に残します。
- `pack`、`attest`、`reconcile` で不採用区間と完成音をオフライン検証します。
- 1 名以上の話者を扱う `voices` は `otohane.edit.v4`、従来の単一話者 `audio` は `otohane.edit.v3` を使います。
- `build --draft` は公開せずに試聴版だけを生成します。

## 必要な環境

- **OS。** macOS 14 以降（arm64）、glibc 2.28 以降の Linux（x86_64 または aarch64）、Windows x64 のいずれか。CPU 整列用に 512 MiB 以上の空き容量とダウンロード分の容量が必要です。
- **ビルド環境。** Git、C コンパイラ、[rustup](https://rustup.rs/) と[指定ツールチェーン](rust-toolchain.toml)が必要です。
- **音声と動画。** [FFmpeg](https://ffmpeg.org/) を `PATH` に通すか `OTOHANE_FFMPEG` で指定します。動画出力（`--mp4`）には `ffprobe` も必要です。
- **ミックス。** `build` と `mix` にのみ [SoundCraft](https://github.com/storytold/soundcraft) が必要です。`OTOHANE_SOUNDCRAFT_BINARY` を設定するか、`soundcraft-cli` を `PATH` に置きます。[ミックス設定例](docs/mix.example.json)も参照してください。

## ビルドと導入

### 1. CLI をビルドする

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

### 2. Beatrice v4 を ONNX へ変換する

リポジトリのルートで、Beatrice v4 FP32 の変換を一度だけ実行します。Python 3.12 と約 2 GB の空き容量が必要です。PyTorch はこの変換手順だけで使用します。

```sh
python3 -m venv ../beatrice-env
../beatrice-env/bin/pip install torch==2.10.0 transformers==5.27.1 safetensors==0.8.0 onnx==1.24.0 huggingface_hub==2.8.0
../beatrice-env/bin/hf download prj-beatrice/japanese-hubert-base-phoneme-ctc-v4 config.json model.safetensors preprocessor_config.json vocab.json --revision f5fe07043bcb0b77a86faf72ac6d8fc1ae558f99 --local-dir ../beatrice-snapshot
../beatrice-env/bin/python scripts/export_beatrice_onnx.py ../beatrice-snapshot ../beatrice-onnx
```

### 3. 整列ランタイムを導入する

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

## 文字起こし方法を選ぶ

- **Agent ASR によるオフライン文字起こし。** `pack asr` でトラックや完成 WAV を書き出し、回答を `--asr-transcript` で渡します。手順は [Agent ASR](skills/otohane/references/agent-asr.md) を参照してください。音声を聴取者へ渡す前に許可を得てください。
- **既定のクラウド API。** `--asr-transcript` を指定しない場合、`otohane` は OpenAI に音声を送り、利用できないときは Gemini にフォールバックします。機密音声を扱う前に[文字起こしとローカル整列の設定](docs/ja/perception-cloud.md)を確認してください。
- **既定でローカル実行の build 検査。** 既定では `build` は音声を送信せず、台本照合は `out_of_scope`（合格ではありません）になります。完成した声の WAV を送信して台本照合を必須にしたい場合だけ、`OTOHANE_FINAL_ASR=on` を設定してください。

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

## 録音を解析する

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

## 字幕用の時刻をローカルで求める

`otohane align` は Beatrice v4 と内蔵 `jpreprocess` を使って行・文単位の時刻を求め、`alignment.json` と `alignment.vtt` に出力します。ASR も `otohane.yaml` も不要です。

```sh
otohane align --audio finished.wav --script script.txt --out align_out --vtt --json
```

## 資料とライセンス

- [アーキテクチャ](docs/ja/architecture.md)
- [文字起こしとローカル整列の設定](docs/ja/perception-cloud.md)
- [CLI 操作手順](skills/otohane/SKILL.md)
- [プライバシーとキャッシュ](skills/otohane/references/configuration-and-privacy.md)
- プロジェクト文書: [AGENTS.md](AGENTS.md)、[CONTRIBUTING.md](.github/CONTRIBUTING.md)、[SECURITY.md](.github/SECURITY.md)、[CODE_OF_CONDUCT.md](.github/CODE_OF_CONDUCT.md)、[CHANGELOG.md](CHANGELOG.md)

ライセンスは [MIT](LICENSE-MIT) または [Apache 2.0](LICENSE-APACHE) を選べます。モデルや外部ツールを再配布する前に、[第三者の条件](THIRD_PARTY.md)を確認してください。
