[English](../perception-cloud.md) | 日本語

# 文字起こしとローカル整列の設定

`otohane align` を使う場合や、`--asr-transcript` で[文字起こしパックの回答](../../skills/otohane/references/agent-asr.md)を渡す場合は、API の設定は不要です。ローカルの音素 CTC 整列と読みの解析は、短命の Rust 製 CPU ONNX Runtime ワーカーと内蔵 `jpreprocess` 辞書が処理します。

`otohane` は文字起こしモデルを取得せず、文字起こしサーバーも起動しません。

## 文字起こしを設定する

設定ファイルがない場合、`otohane` は次の順序でプロバイダを試します。

| 順 | プロバイダ | モデル | 認証情報 |
| --- | --- | --- | --- |
| 1 | OpenAI API | `gpt-transcribe` | `~/.otohane/secrets/openai.key` に API キーだけを書き、権限を `600` に設定します。 |
| 2 | Gemini API | `gemini-4-carbon` | [Gemini API CLI](https://github.com/google-gemini/gemini-api-cli) を `~/.local/bin/gemini-api` に置き、`gemini-api configure` で API キーをキーリングに登録します。 |

Windows では `~/.otohane` を `%LOCALAPPDATA%\otohane` に読み替えます。`OTOHANE_HOME` を設定している場合はその絶対パスを使い、JSON 内の鍵パスも同じ場所に合わせて変更します。1 回のリクエストで送信する音声は最長 24 秒の WAV です。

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
- Gemini の設定に `api_key_file` を指定すると、`gemini-api` CLI ではなく Gemini REST API を使用します。
- `build` 時に完成した声の音声を送信する許可がある場合だけ、`OTOHANE_FINAL_ASR=on` を設定してください。

## 整列ランタイムを導入する

Beatrice v4 FP32 の重みと ONNX Runtime は `otohane` に同梱しません。[ビルドと導入](../../README.ja.md)の手順に従い、別環境の Python で `scripts/export_beatrice_onnx.py` を実行して、[THIRD_PARTY.md](../../THIRD_PARTY.md) に固定されたリビジョンを変換してください。

### ローカルパスを指定する

- `OTOHANE_CTC_ONNX_DIR` に、`model.onnx` と `model-manifest.json` を含む信頼できるディレクトリを指定します。
- `ORT_DYLIB_PATH` に CPU 版の共有ライブラリを指定します（Windows x64 では `onnxruntime.dll`）。

### 配布 URL から検証付きで取得する

許可されたホストから取得する場合は、`OTOHANE_CTC_ONNX`、`OTOHANE_CTC_MANIFEST`、`OTOHANE_ORT` のそれぞれに `_URL` と `_SHA256` を付けた環境変数を設定します。

- GitHub Releases または Hugging Face の許可された HTTPS ホストだけを受け付けます。
- ハッシュには、別経路で確認した 64 桁の小文字 16 進 SHA-256 ダイジェストを指定します。
- ローカルパスの指定は URL より優先され、外部で確認した SHA-256 ダイジェストと組み合わせることもできます。

### 世代の有効化と検証

- `otohane install` は検証に通ってから新しい世代を有効にします。検証に失敗した場合は現在の世代を維持します。
- 導入時に機器ホームへ `machine.json`、`config/vocabulary.toml`、`config/editing-profile.v1.json`、`secrets/` を作成します。モデルとランタイムの直接指定だけでは、これらの設定ファイルは初期化されません。
- `otohane install` を再実行すると欠落したファイルだけを補い、不正なファイルは上書きしません。
- 導入後は上書き用の環境変数を解除し、`otohane install --verify` を実行して設定と整列ランタイムを読み取り専用で検査します。
