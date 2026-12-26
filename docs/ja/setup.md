[English](../setup.md) | 日本語

# 環境設定と文字起こし

本書では、機器ホーム（`OTOHANE_HOME`）の構成、音素整列ランタイムの導入詳細、および任意で利用する文字起こし API の設定手順を説明します。`otohane align` や、オフラインの[文字起こしパック](../../skills/otohane/references/agent-asr.md)（`pack asr` + `--asr-transcript`）で運用する場合は、3 章の設定を省略できます。

## 1. 機器ホーム（`OTOHANE_HOME`）と設定の優先順位

`OTOHANE_HOME` の既定値は Unix が `~/.otohane`、Windows が `%LOCALAPPDATA%\otohane` です。明示指定する場合は絶対パスである必要があります。

`otohane install` は `OTOHANE_HOME` 配下に次のファイル・ディレクトリを作成して検証します（排他作成により既存編集を保護し、内容が不正なファイルは既定値へ戻さず失敗します）。

- `machine.json`: 機器設定。効果音ライブラリを指す `work.se_catalog` などを含みます。
- `config/vocabulary.toml`: 語彙と読み替え規則。
- `config/editing-profile.v1.json`: 編集パラメータの既定値。
- `secrets/`: ASR API キーの保存先（例: `openai.key`、Unix では権限 `600`）。
- `runtime/`: SHA-256 検証済みの Beatrice v4 FP32 ONNX モデルと CPU 版 ONNX Runtime 共有ライブラリ。

設定は次の順で優先適用されます。

1. 作品ごとの上書き `otohane.profile.toml`（`otohane config init --preset default|narration|podcast|vocal` で生成。全項目は `otohane config schema --json` で確認）
2. 機器設定 `$OTOHANE_HOME/config/`
3. バイナリ内蔵の既定値（`crates/foundation/resources/`）

## 2. 音素整列ランタイムを導入する

Beatrice v4 FP32 モデルと ONNX Runtime は導入時に登録します。[README の導入手順](../../README.ja.md#導入)に従い、Python 3.12 環境で `scripts/export_beatrice_onnx.py` を実行して [THIRD_PARTY.md](../../THIRD_PARTY.md) に固定されたリビジョンを変換するか、下記の配布 URL 指定で取得してください。

### ローカルパスを指定する

- `OTOHANE_CTC_ONNX_DIR` に、`model.onnx` と `model-manifest.json` を含む信頼できるディレクトリを指定します。
- `ORT_DYLIB_PATH` に CPU 版の共有ライブラリを指定します（macOS は `libonnxruntime.1.26.0.dylib`、Linux は `libonnxruntime.so.1.26.0`、Windows x64 は `onnxruntime.dll`）。

### 配布 URL から検証付きで取得する

許可されたホストから取得する場合は、`OTOHANE_CTC_ONNX`、`OTOHANE_CTC_MANIFEST`、`OTOHANE_ORT` のそれぞれに `_URL` と `_SHA256` を付けた環境変数を設定します。

- GitHub Releases または Hugging Face の許可された HTTPS ホストだけを受け付けます。
- ハッシュには、別経路で確認した 64 桁の小文字 16 進 SHA-256 ダイジェストを指定します。
- ローカルパスの指定は URL より優先され、外部で確認した SHA-256 ダイジェストと組み合わせることもできます。

### 世代の有効化と検証

- `otohane install` は検証に通ってから新しい世代を有効にします。検証に失敗した場合は現在の世代を維持します。
- `otohane install` を再実行すると欠落したファイルだけを補い、不正なファイルは上書きしません。環境変数でモデルやランタイムのパスを直接指定する場合も、機器設定ファイルを初期化するため初回の `otohane install` を実行してください。
- 導入後は一時的な上書き環境変数を解除し、`otohane install --verify` を実行して機器設定・定義ファイル・整列ランタイムを読み取り専用で検査します。

## 3. 文字起こしを設定する（任意）

外部プロバイダまたはローカル互換サーバーで文字起こしを行う場合（`--asr-transcript` 省略時）、`~/.otohane/perception.json` が未設定の環境では既定で次の順に試行します。

| 順 | プロバイダ | モデル | 認証情報 |
| --- | --- | --- | --- |
| 1 | OpenAI API | `gpt-transcribe` | `~/.otohane/secrets/openai.key` に API キーだけを書き、権限を `600` に設定します。 |
| 2 | Gemini API | `gemini-4-carbon` | [Gemini API CLI](https://github.com/google-gemini/gemini-api-cli) を `~/.local/bin/gemini-api` に置き、`gemini-api configure` で API キーをキーリングに登録します。 |

Windows では `~/.otohane` を `%LOCALAPPDATA%\otohane` に読み替えます。`OTOHANE_HOME` を設定している場合はその絶対パスを使い、JSON 内の鍵パスも同じ場所に合わせて変更します。1 回のリクエストで送信する音声は最長 24 秒の 16 kHz モノラル WAV です。

### OpenAI API キーを登録する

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

### OpenAI API のみに制限する

Gemini API の[無償サービス](https://ai.google.dev/gemini-api/terms#unpaid-services)では、送信内容を Google が製品の改善に利用し、人が確認することがあります。守秘義務のある録音には使わないでください。OpenAI API だけを許可するには、次の内容で `~/.otohane/perception.json` を作成します。

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["openai"],
  "servers": {
    "openai": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai",
        "asr_model": "gpt-transcribe",
        "api_key_file": "~/.otohane/secrets/openai.key"
      }
    }
  }
}
```

### ローカルの OpenAI 互換サーバーを使う

端末内で文字起こしする場合は、任意の OpenAI 互換サーバーを自分で導入・起動し、その URL を `~/.otohane/perception.json` に登録します。`order` に並べた順に試行します。次はローカルサーバーを優先し、利用できないときに OpenAI API へフォールバックする例です。

```json
{
  "schema_version": "otohane.perception-servers.v1",
  "order": ["whisper", "openai"],
  "when_unavailable": "next",
  "servers": {
    "whisper": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai-compatible",
        "asr_model": "whisper-1",
        "base_url": "http://127.0.0.1:8000/v1"
      }
    },
    "openai": {
      "launch": {
        "kind": "cloud-asr",
        "asr_provider": "openai",
        "asr_model": "gpt-transcribe",
        "api_key_file": "~/.otohane/secrets/openai.key"
      }
    }
  }
}
```

### 環境変数による上書き

- 送信先を 1 つに固定するには、`OTOHANE_PERCEPTION_SERVER` に登録済みのサーバー名を指定します。
- Gemini のサーバー定義に `api_key_file` を指定すると、Gemini REST API を直接呼び出します。
- `build` 時に完成した声の音声を送信する許可がある場合だけ、`OTOHANE_FINAL_ASR=on` を設定してください。
