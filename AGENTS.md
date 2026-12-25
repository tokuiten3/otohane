# otohane 開発ガイド

日本語の音声分析・編集・ヘッドレス DAW の CLI / JSON ハブ。日本語の台本と録音を照合し、編集候補、検証結果、書き出しの記録を JSON で受け渡します。録音ごとの設定や効果音のライブラリは利用者が管理します。

Rust ワークスペースはルートの `Cargo.toml` と `crates/`。観測は Rust のクラウド ASR、短命の CPU ONNX Runtime ワーカー、内蔵 jpreprocess 辞書を使用します。既定設定 (`vocabulary.toml`、`editing-profile.v1.json`) は `crates/foundation/resources/` からバイナリへ直接埋め込まれます。Python は開発検査スクリプトと一回限りのモデル変換スクリプトのみで、ランタイムでは使用しません。

## CLI

Rust（rustup。版は `rust-toolchain.toml` で固定）と FFmpeg を用意し、リポジトリ直下でビルド・実行します。

```sh
cargo build --locked --bin otohane
export PATH="$PWD/target/debug:$PATH"
otohane --help
otohane config schema --json
```

スキーマの確認にはモデルが不要です。設定・導入・環境変数は [README.md](README.md)、外部ソフトウェアと重みの条件は [THIRD_PARTY.md](THIRD_PARTY.md) にあります。

文字起こしは既定で OpenAI API、次に Gemini API を使い、利用者が登録した認証情報で音声を送信します。OpenAI 互換の任意のサーバーも指定できます。文字起こしモデルの取得やサーバーの起動は行いません。登録方法は [perception-cloud.md](docs/perception-cloud.md) にあります。CLI 内部からの AI モデル起動・送信は行わず、聴取パック出力（`pack`）・独立証跡照合（`attest`）・指摘突合（`reconcile`）・自動採用案（`propose`）はすべて 100% 決定論的・オフラインで動作します。

## 再現テストと検査

再現テストには合成入力を使用します。観測・指摘・有償の文字起こし応答の識別値にソースのハッシュを入れません。製品コードのハッシュは、手元で再計算できるキャッシュの鍵と build ID だけに使います。`formal/` のモデルが記述する手順を変えたら `.tla` も合わせ、`scripts/formal-check` を通します。全体検査は `python3 scripts/check --all --with-tests` で実行します。[貢献条件](.github/CONTRIBUTING.md) に従ってください。

## 編集契約

単独・複数話者の voices 入力には otohane.edit.v4、従来の audio 入力には otohane.edit.v3 を使用します。試聴用の build --draft は公開 build を更新しません。`pack` / `attest` / `reconcile` / `propose` はすべてオフラインです。ローカルの強制アライメント (`otohane align`) は Beatrice v4 ONNX CTC と内蔵 jpreprocess のみを使い、音声を外部送信しません。

## スキル配置

- **利用者向けスキル**：[skills/otohane/SKILL.md](skills/otohane/SKILL.md)（README には基本操作を記載し、詳細な運用手順・翻訳字幕用アライメント手順は `skills/otohane/references/` に配置）
- **開発者向けスキル**：[.agents/skills/otohane-dev/SKILL.md](.agents/skills/otohane-dev/SKILL.md) および [.agents/skills/otohane-release-hygiene/SKILL.md](.agents/skills/otohane-release-hygiene/SKILL.md)
- **外部開発スキル（pstack 等）**：公開リポジトリにはベンダーせず、各開発環境でプラグインとして導入します（Claude Code: `/plugin install pstack@cursor-plugins`、Cursor: `/add-plugin pstack`）。
