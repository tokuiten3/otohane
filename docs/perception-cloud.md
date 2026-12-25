# 文字起こしとローカル整列の設定

文字起こしは外部 API で行います。既定は OpenAI API、使えないときは Gemini API です。OpenAI 互換の任意のサーバーも指定できます。音素の CTC 整列と読みの解析は、それぞれ Rust の短命 ORT ワーカーと内蔵 jpreprocess 辞書が処理します。

otohane は文字起こしモデルを取得せず、文字起こしサーバーも起動しません。端末内で文字起こしする場合は、任意のソフトウェアで OpenAI 互換サーバーを用意し、その URL を登録してください。

## 文字起こし API の登録

設定ファイルがないときは、次の二つを順に使います。

| 順 | 提供元 | モデル | 認証情報 |
| --- | --- | --- | --- |
| 1 | OpenAI API | `gpt-transcribe` | `~/.otohane/secrets/openai.key` に API キーだけを書き、権限を `600` にする |
| 2 | Gemini API | `gemini-4-carbon` | [gemini-api CLI](https://github.com/google-gemini/gemini-api-cli) を `~/.local/bin/gemini-api` に置き、`gemini-api configure` で API キーをキーリングに登録する |

Windows では `~/.otohane` を `%LOCALAPPDATA%\otohane`、`OTOHANE_HOME` 指定時はその絶対パスに読み替えます。JSON の鍵パスにも実際の場所を指定します。音声は最長 24 秒の WAV に分けて API へ送信します。

Gemini API の[無償サービス](https://ai.google.dev/gemini-api/terms#unpaid-services)では、送信した内容を Google が製品の改善に使い、人が確認することがあります。守秘義務のある録音には使わないでください。OpenAI API だけを使うには、`~/.otohane/perception.json` を次の内容で作ります。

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

提供元を変える場合は `~/.otohane/perception.json` を作ります。`order` の順に試します。次は手元の互換サーバーを優先し、OpenAI API を予備にする例です。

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

送信先を固定するには `OTOHANE_PERCEPTION_SERVER` に登録名を指定します。Gemini で `api_key_file` を指定すると CLI ではなく REST を使います。許可がある場合だけ `OTOHANE_FINAL_ASR=on` で完成音を再送信できます。

## ONNX と共有ライブラリ

`OTOHANE_CTC_ONNX_DIR`（model.onnx と model-manifest.json）と `ORT_DYLIB_PATH`（CPU 版共有ライブラリ）に信頼できるローカルパスを指定します。モデル変換は開発者用の `scripts/export_beatrice_onnx.py` を別環境で実行します。変換元は [THIRD_PARTY.md](../THIRD_PARTY.md) の固定リビジョンです。

配布先がある場合は各ファイルについて `OTOHANE_CTC_ONNX`、`OTOHANE_CTC_MANIFEST`、`OTOHANE_ORT` にそれぞれ `_URL` と `_SHA256` を付けた環境変数を設定します。GitHub Releases または Hugging Face の許可された HTTPS ホストのみ対応。ハッシュは別経路で確認した小文字の 64 桁です。ローカル指定を優先し、その場合も外部ハッシュを指定できます。

`otohane install` で検証して新世代を公開します。検証失敗時は現世代を維持します。導入後は上記の指定を解除し、`otohane install --verify` で照合します。Windows x64 の共有ライブラリは `onnxruntime.dll` です。Beatrice v4 FP32 の重みと ORT は同梱しません。

単体バイナリでは `install` で機器ホームに `machine.json`、`config/vocabulary.toml`、`config/editing-profile.v1.json` と `secrets/` を用意します。モデルと ORT の直接指定は設定の初期化を代替しません。再実行は欠落だけを補い、不正なファイルは上書きしません。`--verify` は設定と整列環境を読み取り専用で検査します。
