# 音声編集アーキテクチャ（Audio Editing Architecture）

本書は、音声認識の欠落や整列の失敗を無音と取り違えて原音を削除することを防ぐ処理を、第三者が再現できる粒度で公開する技術文書（defensive publication）です。対象は本リポジトリの Rust 実装です。末尾の変形例は実装と区別します。数値は実装の既定値であり、処理の成立条件ではありません。

This document publicly discloses, in enough detail to be reproduced, how otohane keeps speech-recognition gaps and alignment failures from being mistaken for silence and deleted. Numbers are implementation defaults, not limits of the method.

## 用語（Terms）

| 用語 | English | 意味 |
| --- | --- | --- |
| 原音 | source recording | 編集前の収録音声。SHA-256・標本周波数・総フレーム数 `N` で識別する |
| 区間台帳 | edit ledger | `[0, N)` を隙間・重複なく区分した区間の列（`otohane.edit.v3` または `otohane.edit.v4` の話者別台帳） |
| 入力台帳 | input ledger | 判定結果を適用する前の、現行の区間台帳 |
| 採用・不採用・未確定 | use / drop / unreviewed | 区間の編集状態 |
| 境界識別子 | boundary ID | 原音・由来・フレーム位置を結び付けた識別子 |
| 判定用データ | judgment request | 原音の抜粋、指示文、識別情報の組 |
| 要求識別子 | request token | 判定用データの内容から導く識別子 |
| 有効な判定結果 | valid judgment | 対応検査を通り、かつ不採用を許容する分類を持つ判定結果 |
| 必須確認区間 | mandatory review segment | 有効な判定結果がなければ編集結果を確定できない区間 |
| 確認索引 | verification manifest | 編集版ごとの必須確認項目の一覧 |

時間範囲はすべて、始端を含み終端を含まない整数フレームの半開区間（half-open frame range）です。

## 全体の流れ（Overview）

```mermaid
flowchart TD
    A[原音 / source recording] --> B[全尺の音声窓と逐語 ASR<br/>full-coverage windows + verbatim ASR]
    A --> C[音響活動<br/>acoustic activity]
    A --> D[音素 CTC 確率列<br/>phoneme CTC emissions]
    B --> E[独立した整列と検証<br/>independent alignment + validation]
    D --> E
    M[収録マーカー / recording markers] --> F[語頭回復<br/>onset recovery]
    E --> F
    D --> F
    E --> G[区間台帳<br/>gapless edit ledger]
    F --> G
    C --> G
    G -->|未確定から選定<br/>select from unreviewed| H[聴取パック<br/>pack drop / pack mix]
    H --> I[外部の聴取者または人<br/>external listener or human]
    I --> J{独立証跡照合<br/>attest}
    J -->|不一致・compaction・自己申告のみ<br/>mismatch or unverified| G
    J -->|log_verified / owner_confirmed| K{確定要求ごとの検査<br/>finalization gate}
    K -->|不足・unique_performance<br/>missing or protected| L[未完了 / incomplete]
    K -->|充足 / satisfied| N[編集版の生成<br/>render]
    N --> O[適用ゲインによる再確認<br/>gain-aware verification]
    N --> P[指摘の自動突合<br/>reconcile]
```

ASR の文字列だけでは、台詞でない音（呼吸、笑い、物音、小声）の有無が分かりません。そこで「認識されなかった」「整列できなかった」「本当に静か」を別の状態として扱い、音のある範囲は、その音自体を聞いた判定がなければ削除を確定できないようにします。

### 実行環境と設定の同一性（Runtime and configuration）

CLI は Rust 製で、音声コマンドに Python、PyTorch、Node.js、常駐推論サーバー、外部 AI CLI 起動を必要としません。外部境界は文字起こし API、短命の CPU ONNX Runtime ワーカー、FFmpeg、レンダー時の SoundCraft です。WAV・FLAC の読み書きは Rust で行い、libsndfile に依存しません。ローカル整列と外部認識の結果を混同しないため、文字列・音響観測・検証状態を分けます。

`otohane install` は機器ホーム（`OTOHANE_HOME`、既定は Unix の `~/.otohane`、Windows の `%LOCALAPPDATA%\otohane`）に `machine.json` と `config/` 以下の二つの既定ファイルを用意します。設定は排他的に作成し、既存の有効な編集を保存します。整列環境の世代を再利用するときも検査を省きません。`install --verify` はホームの三ファイルを直接解析し、実行環境の受領記録と現物を照合します。開発用の代替ファイルで欠落を補いません。

| 資源 | 既定の埋め込み元 | 機器設定（上書き時） |
| --- | --- | --- |
| 語彙・読み替え | `crates/foundation/resources/vocabulary.toml` | `$OTOHANE_HOME/config/vocabulary.toml` |
| 編集既定値 | `crates/foundation/resources/editing-profile.v1.json` | `$OTOHANE_HOME/config/editing-profile.v1.json` |

機器設定ファイルが存在すればそれを使用し、未設置の場合のみバイナリに埋め込まれた既定値を使用します。不正な内容を他の設定で置換しません。語彙キャッシュはパスと本文の一致を要求し、一つの作品設定は読み込んだ時点の語彙を使い続けます。編集した編集既定値と語彙は作品の設定ハッシュに含まれます。配布時と異なる語彙は解析と build の識別にも含めるため、以前の結果を現行として再利用しません。作品別の `otohane.profile.toml` は `config init` で生成し、既定値に差分を重ねます。

## 1. 区間台帳と確定の抑止（Gapless ledger and finalization gate）

### 1.1 文字列の時間範囲を独立に検証する（Independent alignment）

1. 原音の ASR から文字列を得る。
2. ASR とは別に原音から算出した時系列の音響情報（音素 CTC の確率列）と文字列を照合し、文字列の部分ごとに始端・終端を決める。
3. 整列の評価値と発話速度が条件を満たす範囲だけを検証済み（verified）とする。既定は、整列した音素の平均確率 `>= 0.20`、かつ `0 <= モーラ毎秒 <= 14`。
4. 条件を満たさない範囲は、文字列が台本と一致していても採用の根拠にせず、未検証（unverified）として未確定の判定へ戻す。

### 1.2 音響活動を求める（Acoustic activity）

- 20 ms ごとに全チャネルの最大レベルを dBFS で求める。下限は `-200 dBFS`。
- レベル列の下位 10% 点を静音床（noise floor）とする。
- `level > -200 dBFS` かつ `level >= min(静音床 + 6 dB, 原音内の最大レベル)` の窓を音響活動あり（audible）とし、連続する窓を結合する。

最大レベルによる上限は、全体が小さい録音でも活動窓を失わないためのものです。

### 1.3 台帳を隙間なく作る（Coverage invariant）

台帳は次のいずれかに当たれば拒否します。

- 最初の区間が `0` から始まらない、または最後の区間が `N` で終わらない
- 区間の間に隙間（gap）または重複（overlap）がある
- 区間識別子の重複、未知の境界識別子、台帳と異なる原音に束縛された境界一覧

この検査により、ASR が何も返さなかった範囲も必ずどこかの区間に現れます。

#### 話者ごとの被覆と番組時間（Speaker lanes and program time）

従来の `audio` は v3、`voices` は単独・2 話者・それ以上のどの場合も v4 です。話者 s の原音長を Nₛ、区間列を [aᵢ,bᵢ) として、各レーンで独立に次を検査します。

```text
a₀ = 0,  aᵢ < bᵢ,  bᵢ = aᵢ₊₁,  b_last = Nₛ
```

異なる話者の原音フレーム番号を直接比較して発話順を決めません。採用区間と発話 ID の対応を `allocations` で表し、別話者や独立した間を挟む場合は番組スロットとの対応を検査します。異なるレーンの同時発話は一つのスロットを共有できます。SE の参照は話者・区間・境界を持つ原音側と、ブロックを持つ番組側とを区別します。Windows の話者ディレクトリだけは識別子の `:` を `%3A` に変換します。

### 1.4 未確定区間を残す（Unreviewed retention）

全フレーム集合を `T`、台本行に対応付いた検証済み範囲の和集合を `V`、音響活動範囲の和集合を `A` とすると、未確定区間は少なくとも次を含みます。

```text
Unreviewed ⊇ (T − V) ∩ A
```

区間の一部だけが該当する場合も、その部分を未確定として残します。未検証の読み、台本行に対応しない認識文字列、演技指示の範囲、マーカーの周辺、静音と判定されたが音響活動と重なる範囲も未確定に加えます。

待ち時間（wait）として自動で不採用にできるのは、静音条件を満たし、音響活動と重ならず、上記のどの範囲にも当たらない部分だけです。残りは「原音と台本を聴取して確認」の注記を付けて未確定にします。

```mermaid
flowchart TD
    S[区間 / segment] --> Q1{台本行に対応する<br/>検証済み範囲か<br/>verified and bound?}
    Q1 -->|yes| U[採用候補 / use candidate]
    Q1 -->|no| Q2{音響活動と重なるか<br/>overlaps audible?}
    Q2 -->|yes| R[未確定 / unreviewed]
    Q2 -->|no| Q3{静音条件を満たし<br/>他の根拠がないか<br/>quiet and unclaimed?}
    Q3 -->|yes| W[自動の不採用 / auto drop: wait]
    Q3 -->|no| R
```

### 1.5 未確定範囲を判定する（Judging held ranges）

1. 未確定として保持した範囲に基づき、判定対象範囲を選ぶ。不採用を指定した後に選んでも、指定の前に選んでもよい。
2. 対象範囲の全フレームを原音から抜き出し、文字列に表れない音も分類できる機械学習モデルへの入力とする。
3. 分類は `silence`（無音）、`noise`（収録雑音）、`staff`（スタッフの声・合図）、`breath`（演技外の呼吸）、`performance`（演技）の 5 種とする。複数の音があれば `performance` を優先し、確信がなければ `unknown` と答えさせる。
4. 判定結果が、原音、対象範囲、聴かせた前後文脈、抜き出した音声のすべてに対応することを検査する（2 章）。
5. 検査は常に、判定結果を適用する前の入力台帳に対して行う。検査を通った結果は入力台帳の写しに重ね、確定検査用の台帳（evaluation ledger）とする。証跡を書き込んだことで判定結果が自ら無効になることはない。

### 1.6 不採用を許容する条件（When a drop is permitted）

| 不採用の理由 | 有効な判定結果 | 抑止する条件 |
| --- | --- | --- |
| 待ち時間・雑音（wait / noise） | 独立証跡付きの `silence`・`noise`・`staff`・`breath` | 判定がない、自己申告（`attested`）のみ、`unknown`、`performance`、または計測で静音でない区間が `silence` とされた |
| 不採用テイク（retake） | 区間を覆う独立聴取証跡、および演技を含む場合は採用側を指す有効な `replaced_by` | 証跡がない、証跡が区間を覆わない、または演技（`performance`）や台詞を含むのに、区間の `lines`・`performance_lines` の全件が置換先の採用区間にない（`unique_performance`） |
| 意図的カット（director_cut） | 本人確認証跡（`owner_confirmed`）と空でない理由（`note`）、かつ `replaced_by` なし（台本行丸ごとの省略は `omitted_lines` も併記） | `owner_confirmed` でない（`log_verified` 単独含む）、`replaced_by` が付いている（`unique_performance`）、または `note` が空（`missing_director_cut_note`） |
| スタッフの声・合図（staff / cue） | 独立証跡付きの `performance` 以外の判定 | 証跡か分類（`content`）がない、自己申告（`attested`）のみ、`unknown`、または判定が `performance`（`unique_performance`）。演技を捨てられるのは、置換先のある retake か本人確認付きの director_cut だけ |

`lines` は、各行の台詞位置が不採用区間と実際に重なる場合だけ行の対応付けとして扱います。行の対応付けがない `performance` は、どの採用区間が置き換えたかを機械では確かめられないため、`owner_confirmed` の証跡がある場合だけ `replaced_by` を認めます。台帳の `heard` は、`drop-NNN` でも地図の `short-*` でも音声の位置を指す参照にすぎず、証跡にはなりません。受領記録で確かめられなければ `unverified_heard` として確定を止めます。自己申告でも `performance` か `unknown` と報告された区間は、計測が静音でも確定を止めます。

必須確認区間の証跡には、`pack drop` のリールを聴いた独立聴取を求めます。地図の短い抜粋や、章・テイク全体を通した長いクリップは、区間を覆っていても証跡になりません。

入力台帳にすでに `performance` と記録された区間は、判定結果で非演技へ書き換えません（no downgrade）。また、`propose` は台詞全体を読み切った最後のテイクを採用し、先行テイクを `replaced_by` 付き `retake` として記録したうえで、隣接する同一アクションを連続ランへ統合します（台詞・CTC 座標は `annotations` に保持します）。最後の読みの冒頭か末尾が 1 文字でも認識できない、採用順が台本順と食い違う、または未対応の発話を挟んで冒頭に孤立する台詞は採用せず、理由とともに未確定へ残します。聴取記録のある区間は、記録の境界をまたいで統合しません。

### 1.7 確定要求ごとの検査（Finalization gate）

編集結果の確定が要求されるたびに、その時点の入力台帳と音響活動から必須確認区間を定め直します。対象は、不採用区間のうち次のいずれかに当たるものです。

- 音響活動と重なる
- 演技を含む台本行が対応付いている
- 非語彙の演技行（呼吸・笑いなど、文字列にならない演技）の採用区間に隣接する
- 当該行の効果音位置に隣接する
- 聴取用クリップと重なる

次のすべてを満たすときだけ確定済みの台帳を作り、一つでも欠ければ「未完了（incomplete）」と不足区間の一覧を返します。

```text
finalizable =
    every mandatory segment has a valid judgment
    AND no blocking finding remains
    AND no unreviewed segment remains
```

判定は確定要求のたびに現在の区間へ当て直します。原音・区間の始端と終端・前後文脈の範囲・抜粋波形が同じ聴取事実だけが有効で（2.1）、境界を動かした区間は判定し直しになります。別の区間や注記、SE 位置の編集では失効しません。

```mermaid
stateDiagram-v2
    [*] --> Unreviewed: 未確定
    Unreviewed --> Requested: 判定要求 / request
    Requested --> Checking: 応答取得 / response
    Checking --> Unreviewed: 不一致・unknown / rejected
    Checking --> DropConfirmed: 不採用を許容 / permitted
    Checking --> Use: 演技 / performance
    DropConfirmed --> Unreviewed: その区間の境界・文脈の変更 / range changed
    Unreviewed --> Blocked: 確定要求 / finalize requested
    Blocked --> Requested: 再判定 / retry
```

### 1.8 試聴と公開の分離（Draft isolation）

`build --draft` は判定不足でも試聴できる別経路です。`drafts/` に出力し、キャッシュを無効にして、未適用の検査を `draft.not_enforced` に列挙します。複数話者では `voice-draft.json` と `timeline.json` も残します。試聴版を公開版に昇格する操作はありません。公開版とその状態を更新するには通常の build で確定条件を再評価します。

## 2. 聴取パック出力・独立証跡照合・区間キャッシュ（Pack, attest, and range-keyed facts）

CLI 自体は外部 AI モデルを起動・送信せず、100% 決定論的・オフラインの Rust エンジンとして聴取パック出力（`pack`）、独立証跡照合（`attest`）、指摘突合（`reconcile`）を提供します。

### 2.1 区間単位の聴取事実と編集判断の分離（Range-keyed facts）

聴取事実（`drop-facts.json`）は台帳全体の `ledger_sha256` ではなく、原音上の半開区間・聴かせた前後文脈の範囲・無増幅抜粋波形の組 `(source_sha256, source_range, context_range, clip_wav_sha256)` で識別します。無関係な区間の編集や `se_anchors`・注記の変更では失効せず、`--context-sec` を変えて聴かせる範囲が変われば別の事実になります。`unknown` は保存しますが未解決のままで、不採用の確定を止め、次の `pack drop` にも再び出力します。

同じ区間の事実が食い違う場合、`performance` を他の分類へ変えられるのは `owner_confirmed` だけです。`--merge-cache` は事実ごとの来歴（ログ・パック・受領記録のハッシュ）を保ったまま統合し、置き換えた過去の証跡も `history` へ重複なく追記します。

`drop-facts.json` は再利用のための索引で、それ自体に確定権限はありません。`log_verified` と `owner_confirmed` の事実は受領記録 `<名前>.receipts/<id>/`（パック・判定・ログの写し）を伴い、`check` と `build` は毎回、受領記録と原音から同じ事実を導き直して一致した場合だけ使います。`pack drop --cache` と `propose --cache` も同じ再検証を行い、証明できない事実は未ヒットとして扱います。受領記録には音声が含まれるため、公開リポジトリへ入れません。

build は、不採用区間ごとに確かめた証明の種類（`log_verified` / `owner_confirmed`）を `build-report.json` の `drop_proofs` へ記録し、build ID に結び付けます。`verify` は記録された種類だけを使い、記録のない区間を証明済みへ格上げしません。`drop_proofs` のない旧 build は、`heard` のある不採用区間が `unverified_heard` になるため、受領記録を付けて build し直します。

### 2.2 聴取パック（`pack drop` / `pack mix`）

- `otohane pack drop`：対象ドロップを前後文脈（既定 3 秒）付きのリール WAV（任意で `--mp4`）と正確な時刻表（`timetable.json`）・マニフェスト（`pack.json`）・回答スキーマへ出力します。`--cache` を渡すと既検証の区間を除外し、未ヒット分と `unknown` を抽出します。`--segment` で明示した区間はキャッシュにかかわらず出力します。`--mp4` は尺を固定し、書き出した動画の実尺を `pack.json` に記録します。
- `otohane pack mix`：公開 build の完成音を重複付きセクション（既定 12 分以下・30 秒重複）と対応台本抜粋へ分割出力します。`--diff-from <prev-build-report>` 指定時は前回 build と PCM 差分のある区間と、間の素材を削って新しくできた継ぎ目の周辺だけを抽出します。

### 2.3 独立証跡照合（`attest`）と指摘突合（`reconcile`）

- `otohane attest`：パック原本の SHA-256、回答 JSON の網羅性とハッシュ一致を検証したうえで、権限を厳格に分離します。
  - `--log JSONL`（Astra）：ツール記録（呼び出し・時刻窓・省略された音声の両端と全長）と、モデルへ実際に渡された完全な WAV を、呼び出し順・本数・全長・両端の一致で結び付けます。各チャンクは間引かず、全レートでラグを探索してからパック原音との正規化相互相関（NCC）を求め、0.99 以上・全編 100% 網羅・`compaction == 0` を要求します。さらに同じログの最終回答に含まれる `pack_sha256` と判定、記録されたモデル名を `--verdicts` と照合します。別セッションのログと手書きの回答は結び付きません。レート制限で音声が返らなかった呼び出しは数えるだけで、網羅には含めません。
  - 回答や判定に `model` がある場合は、ログに記録された唯一のモデル名と一致しなければ拒否します。
  - サンプルレート・チャンネル数・総フレーム数は実際の WAV から読み、`pack.json` の宣言と違えば拒否します。網羅率の分母も実際の WAV の長さです。
  - Antigravity（Gemini）は `attest --log transcript_full.jsonl` で自動判別します。1 ターン 1 窓の WAV 読取に限り、要求と結果を順に対応させ、総時間（実長 ±1 ms）と WAV の SHA-256 先頭 128 ビット（`media_sha256_prefix128`）を照合します。ログ内のパスは開きません。前回出力を引き直前の配信音声を 32 tok/s で補正した入力増分が 30 tok/s 未満、1 秒未満、並列、または計数欠落の窓は除外します。配信の推定であり波形照合ではありません。単一モデル・全編網羅・CHECKPOINT なしを要求し、終端回答または冒頭の送信者への送信成功回答までを対象とします。同じセッション UUID または先頭イベントの一致は独立票に数えません。
  - `--waveform-ncc-min` を 0.99 より緩めた実行と `--diagnose` は診断だけを返し、証跡を書きません。Astra の波形照合は mono へまとめて行うため、内容を聴いたことの証明であり、ステレオの定位や左右差の証明にはなりません。メディアのないパックは `no_media` として拒否します。
  - `--owner-confirm` 指定時：本人の直接確認として `authority: owner_confirmed` を発行します（`--log` と排他）。
  - どちらも省略した場合：自己申告の `authority: attested` 止まりとして保存し、公開 build の確定ゲートは解除しません。
- `otohane reconcile`：聴取指摘を `build-report.json`・`se-placements.json`・`timeline.json` と自動突合し、機械検査重複・SE 実測照合・タイムライン位置・複数ラン合意トリアージを返します。
  - 合意（`subjective_consensus`）に数えるのは、受領記録で証明し直せた聴取だけです。`attested`、一般の JSON、テキストの指摘は参考入力（`reference_inputs`）として突合しますが、票にはなりません。
  - 票の単位はファイルではなく証跡です。同じログ・同じセッション、または空白などを正規化すると同じになる回答は、写しや改行の違いがあっても 1 ランと数えます。
  - 別の build・パックの記録、`pass` と指摘の併記、読み取れないテキスト行は、行番号などの理由を付けて拒否します。
  - `complete` は、証明済みの聴取が対象の全セクションを覆い、`unknown` のセクション（`incomplete_sections`）、位置を特定できない指摘（`unmapped_findings`）、範囲外の指摘（`out_of_range_findings`）がすべてない場合だけ `true` です。覆われていない範囲は `uncovered_ranges` に列挙します。
- `otohane attest migrate-v1`：旧 `otohane.drop-heard.v1` を一度だけ新形式へ変換します。区間ごとの聴取ログがそろえば同じ波形照合を行って `log_verified`、なければ `attested` になります。検証できないログがあっても全体は止めず、そのログに頼る区間だけを理由付きの `attested` にして `rejected_logs` に列挙します。旧記録は前後文脈なしの聴取なので、`pack drop` で再利用するときは `--context-sec 0` を指定します。

#### 信頼境界の限界

この照合が防ぐのは、聴き漏らし、取り違え、手書きの自己申告が証跡として通ることです。ローカルのファイルを書き換えられる利用者による偽造は防げません。

- 実行基盤ログ（rollout・transcript JSONL）には署名がありません。照合できるのは、ログの内容がパックの音声・回答と矛盾しないことまでで、そのログを実行基盤が本当に出力したことは証明できません。
- `--owner-confirm` は、コマンドを実行したローカル利用者の宣言です。本人認証は行わず、実際に聴いたことも確かめません。自動処理やエージェントが本人の指示なしに付けない運用が前提です。
- 受領記録・`drop-facts.json`・`build-report.json` の SHA-256 は、破損と取り違えの検出用です。発行者を証明する署名ではありません。

## 3. 適用ゲインによる再確認（Gain-aware verification）

元の音量では目立たない音も、編集版でゲインを上げると聞こえることがあります。編集版を生成した後、待ち時間・雑音として不採用にした各区間を、実際に適用したゲイン `G`（dB）で評価し直します。

```text
post_gain_peak = max(source_peak_dbfs + G, -200)
floor_excess   = max_200ms_level − noise_floor

mandatory when post_gain_peak > -38 dBFS
            OR floor_excess   > 12 dB
```

- ピーク条件は、`G` によって聞こえるようになる単発の音を捉える絶対条件。
- 静音床との差は、持続する小さな音を捉える相対条件。`G` は両辺に同じだけ加わるため、通常は `G` の影響を受けない。
- 200 ms の窓は 1 フレームずつ動かし、左右のチャネルを別々に二乗する。逆相の音が平均で消えないようにするためである。

該当区間を編集版の必須確認区間とし、抜粋音声の識別情報と推奨再生ゲイン `G` を確認索引へ記録します。いずれかの合格判定が欠けていれば、検証完了を出力しません。

生成の前にも、静音床との差による条件だけで予備検査ができます。`G` が確定した後にピーク条件を加えて評価し直します。

## 4. 編集版に束縛した確認索引（Version-bound manifest）

必須確認区間は、全長を無増幅（unamplified）の 24 bit PCM として原音から抜き出します。増幅済みの音を保存せず、再生側が `G` を適用します。

索引識別値は、次を決まった順序で直列化した値の SHA-256 です。

```text
schema, work, track, build_id,
mix_sha256, timeline_sha256,
sample_rate, program_frames,
required_clips[] (clip ID, range, WAV SHA-256, recommended gain, ...),
sections[]
```

```mermaid
flowchart TD
    A[確認索引を読む<br/>load manifest] --> B{索引識別値と抜粋を<br/>再計算して一致するか<br/>digests reproduce?}
    B -->|no| X[不受理 / reject]
    B -->|yes| C{回答の build_id と<br/>索引識別値が現行と一致するか<br/>answers match build?}
    C -->|no| X
    C -->|yes| D{全項目が合格し<br/>機械検査に阻止事由がないか<br/>all pass?}
    D -->|no| I[未完了 / incomplete]
    D -->|yes| K[検証完了 / complete]
```

未回答、`fail`、`review` が一つでもあれば未完了です。同じ抜粋を使っていても、編集版またはゲインが変われば索引識別値が変わるため、以前の合格判定は流用できません。

## 5. 全尺の音声窓と CTC 再整列（Full-coverage windowing and CTC realignment）

### 5.1 音声窓（Windowing）

1. 原音を 16 kHz モノラルへ変換する。ステレオは左右の平均とする。変換後の PCM の SHA-256 を記録する。
2. 20 ms ごとの RMS を dB で求め、10 窓（200 ms）で移動平均して音響包絡を作る。
3. 直前の分割位置から 12 秒以上 24 秒未満の範囲で、包絡が最小の位置を次の分割位置とする。
4. 残りが 24 秒以下になるまで繰り返し、全尺を隙間なく覆う。

音声区間検出（VAD）で発話らしい部分だけを切り出さないので、小声や息が入力から落ちません。

### 5.2 逐語 ASR（Verbatim ASR）

窓ごとに、反復や言い直しを整えない逐語の文字列を得ます。ASR が時刻を返しても、以降の処理はそれに依存しません。実装は OpenAI API、Gemini API、OpenAI 互換 API を同じ形で扱います。

### 5.3 仮配置と探索（Provisional placement and search）

1. 窓の文字列を文末記号で部分に分ける。
2. 文字数の比で窓の時間を按分し、仮の範囲とする。
3. 内蔵 jpreprocess 辞書で各部分の読みを解析し、音素列へ変換する。原音側は短命の CPU ワーカーで Beatrice v4 FP32 ONNX を実行し、16 kHz 入力の 320 標本刻みで音素の出力を得る。
4. 仮の範囲の周辺を探索範囲とし、原音から別に算出したフレームごとの音素確率列へ CTC 強制整列（forced alignment）する。
5. どの音素にも当たらない音を吸収するワイルドカード（wildcard）を置く。既定の対数確率は `-0.50`。文字列にない息や雑音が、隣の音素へ取り込まれるのを抑える。
6. 得られた音素範囲の前に 0.1 秒、後に 0.2 秒の余白を付け、原音のフレームへ戻す。

```mermaid
flowchart LR
    W[音声窓<br/>window] --> T[逐語文字列<br/>verbatim text]
    T --> P[文字数で按分<br/>proportional placement]
    P --> S[周辺を探索<br/>local search]
    E[音素 CTC 確率列<br/>CTC emissions] --> S
    S --> V{評価値と発話速度<br/>score and speech rate}
    V -->|pass| OK[検証済み / verified]
    V -->|fail| NG[未検証 → 未確定<br/>unverified → unreviewed]
```

検証条件は 1.1 と同じです。発話速度のモーラ数は、拗音などの小書き仮名を数えずに求めます。

## 6. マーカー近傍の語頭回復（Onset recovery near recording markers）

収録時に台詞の区切りとして打たれたマーカーがある場合、ASR が落とした語頭を原音から探します。

1. マーカーの前 5 秒から後 8 秒を探索窓とする。
2. 台本行の後続部分が ASR 結果にあり、語頭だけが欠けた候補を特定する。行全体が欠けた候補は別の分岐とする。
3. 台本行の音素列と、保存済みの音素 CTC 確率列を照合して、欠けた語頭を探す。
4. 次の条件をすべて満たすときだけ回復とする。

| 条件 | 既定値 |
| --- | --- |
| 平均確率（mean probability） | 語頭 `>= 0.35`、行全体 `>= 0.40` |
| 確率の支持がある音素の割合 | `>= 75%` |
| 音響活動のある割合 | `>= 50%` |
| 範囲の長さ | `<= 仮名数 / 1.9 + 1.0` 秒 |
| 欠けた語頭だけでの再検証 | 上の平均確率・支持・音響活動を満たし、長さ `>= 150 ms` |
| 観測済みの後続部分との位置差 | `<= 200 ms` |
| 重なる候補どうしの平均確率の差 | 最良と次点の差が `>= 0.15`。満たさなければどちらも採らない |

### 境界の扱い（Boundary handling）

| 境界の由来 | 回復に成功した語頭の内部 | 回復に失敗 |
| --- | --- | --- |
| ASR に由来する開始境界（ASR onset） | **除外する** | 維持 |
| ASR に由来する終了境界（ASR end） | 維持 | 維持 |
| マーカー（marker） | 維持 | 維持 |
| 静音の谷（quiet valley） | 維持 | 維持 |

古い認識開始位置だけを編集境界の候補から外し、語の途中で切る原因を取り除きます。行全体を回復した場合は、置き換える境界がないので何も除外しません。条件を満たさない候補は未確定のまま残し、回復の失敗を不採用の根拠にしません。

```mermaid
flowchart TD
    M[マーカー / marker] --> W[探索窓<br/>search window]
    W --> C{後続部分あり・語頭欠落<br/>suffix present, onset missing?}
    C -->|yes| A[台本音素を CTC 照合<br/>align script phonemes]
    A --> G{回復条件<br/>recovery criteria}
    G -->|pass| S[語頭内部の ASR 開始境界だけ除外<br/>suppress displaced ASR onset only]
    G -->|fail| U[未確定のまま保持<br/>keep unreviewed]
    S --> K[終了・マーカー・静音谷の境界は維持<br/>keep all other boundaries]
```

## 7. 波形照合と完成音の検査（Waveform and output QC）

### 7.1 有界な正規化相互相関（Bounded overlap-save NCC）

長さ m の照合片 w と開始位置 k の原音窓 x に対し、平均を引いたベクトルを W、Xₖ とします。

```text
NCC(k) = Σᵢ Wᵢ Xₖᵢ / sqrt(Σᵢ Wᵢ² × Σᵢ Xₖᵢ²)
Σᵢ Xₖᵢ² = Σᵢ xₖ₊ᵢ² − (Σᵢ xₖ₊ᵢ)² / m
```

分散が微小な窓は正規化せず、分母の不安定なピークを避けます。長い探索では FFT ブロック長 B を照合片に合わせ、隣のブロックと m−1 標本を共有します。巡回畳み込みの無効部分を捨て、最大 B−m+1 個の開始位置を順番に評価します。窓和・二乗和はブロック内の累積和の差で得ます。作業領域は探索全長でなく B に依存します。最大値との相対差が 10⁻¹² 以内なら最初の位置を採るため、境界をまたぐ同点も後方へずれません。

### 7.2 原音の切断と完成音の文字列（Independent checks）

`voice.cutcheck.source-ctc-boundary` は原音の CTC 被覆を検査し、最大確率が 0.5 以上で blank・`*`・`pau`・`sil` 以外の同一音素が連続するフレームを結合します。ピーク [a,b) に対し a < cut < b なら内部切断です。必要な観測がない場合は再解析が必要で、無音の証明にはなりません。

`voice.cutcheck.script-match` は別の検査です。既定は `out_of_scope` で、合格を意味しません。`OTOHANE_FINAL_ASR=on` の build に限り完成した声 WAV を設定先へ送信し、応答と音声の識別情報を保存します。選択した検査は完了条件に含め、不一致は確認対象とします。受入時の再検査は保存済み応答を照合し、再送しません。認識窓の時刻は単語の境界ではありません。

### 7.3 ストリーミング計測（Mix readback）

`mix` は書き戻した PCM を順に読み、全尺の波形を保持せずに左右の積和とラウドネスを更新します。短時間エネルギー E は 3 秒窓から抽出し、−70 LUFS 未満を除いた後、その平均の 1% 未満を除きます。残った値の順序統計量を Q とすると、

```text
lra_lu             = 10 log₁₀(Q₀.₉₅(E) / Q₀.₁₀(E))
stereo_correlation = Σ LR / sqrt(Σ L² × Σ R²)
```

有効窓がない場合の LRA、片側のエネルギーがゼロの場合の L-R 相関は未定義です。相関は平均を引く NCC とは異なります。試聴の `meter_range` には最大 1 秒の助走も含まれるため、全編の計測と区別します。

## 変形例（Variations）

入出力の関係を保ったまま、次のように置き換えたり組み合わせたりできます。以下は現行実装の必須条件ではありません。

- **整列（alignment）**：文字・サブワード単位の確率、隠れマルコフモデル、音声と文字列の埋め込み類似度による動的計画法。仮配置に ASR の時刻を使い、最終範囲は独立した整列で決める方式。発話速度を音節・音素・文字で数える方式。
- **標本化と音響活動（sampling and activity）**：24 kHz や 48 kHz での整列。RMS に代わる電力、振幅包絡、帯域別エネルギー。
- **台帳（ledger）**：明示した区間と、その補集合に既定の状態（例：未確定）を与える規則で、全範囲の状態を一意に決める形式。
- **判定（judgment）**：専用の音響分類器、音響イベント検出器と言語モデルの組合せ、複数モデルの多数決、確信度が足りない出力を `unknown` とする方式。人が抜粋を聴いて分類する方式。
- **判定の順序（ordering）**：不採用を指定する前に未確定範囲を判定し、その結果で採否を提案する方式。確定には同じ対応検査を要する。
- **識別（identity）**：判定用データごとに発行して一度だけ受理する乱数の識別子。台帳の SHA-256 に加えた境界識別子の対の直接照合。別の内容識別方式、電子署名、メッセージ認証符号。
- **ゲイン（gain）**：標本の絶対値に `10^(G/20)` を掛けて振幅で比較する方式。ピーク条件と静音床の条件の一方だけを使う方式。抜粋を増幅して保存し、適用済みの利得との差だけを再生時に加える方式。
- **確定の出力（finalization output）**：台帳の書き出し、生成の開始、終了コード、画面表示、別の装置への通知。いずれも、抑止中に不足項目や再判定の要求を出力してよい。
- **配置（deployment）**：一台の計算機、または端末・サーバー・クラウドへの分担。

## 実装の対応（Source map）

| 処理 | 実装 |
| --- | --- |
| 機器設定 | [setup_machine.rs](../crates/perception/src/setup_machine.rs)、[resources.rs](../crates/foundation/src/config/resources.rs) |
| 話者別台帳 | [edit_v4.rs](../crates/plan/src/edit_v4.rs) |
| 波形・境界・ミックス | [ncc.rs](../crates/dsp/src/ncc.rs)、[ctc_boundary.rs](../crates/render/src/cutcheck/ctc_boundary.rs)、[meters.rs](../crates/render/src/soundcraft/native/render/mix/meters.rs) |
| 台帳と被覆検査 | [`edit_v3/ledger.rs`](../crates/plan/src/edit_v3/ledger.rs)、[`edit_v3.rs`](../crates/plan/src/edit_v3.rs) |
| 未確定区間の生成 | [`map/planning.rs`](../crates/cli/src/commands/map/planning.rs)、[`map/audio.rs`](../crates/cli/src/commands/map/audio.rs) |
| 必須確認区間と確定 | [`edit_v3/checks.rs`](../crates/plan/src/edit_v3/checks.rs)、[`edit_v3/non_lexical.rs`](../crates/plan/src/edit_v3/non_lexical.rs)、[`edit_v3/voice.rs`](../crates/plan/src/edit_v3/voice.rs) |
| 聴取パック・独立証跡照合・指摘突合 | [`pack.rs`](../crates/cli/src/pass/listening/pack.rs)、[`attest.rs`](../crates/cli/src/pass/listening/attest.rs)、[`rollout.rs`](../crates/cli/src/pass/listening/rollout.rs)、[`log_check.rs`](../crates/cli/src/pass/listening/log_check.rs)、[`waveform.rs`](../crates/cli/src/pass/listening/waveform.rs)、[`receipt.rs`](../crates/cli/src/pass/listening/receipt.rs)、[`migration.rs`](../crates/cli/src/pass/listening/migration.rs)、[`facts.rs`](../crates/cli/src/pass/listening/facts.rs)、[`reconcile.rs`](../crates/cli/src/pass/listening/reconcile.rs) |
| 自動採用案と連続区間統合 | [`propose.rs`](../crates/cli/src/commands/propose.rs)、[`map/planning.rs`](../crates/cli/src/commands/map/planning.rs) |
| 適用ゲインと確認索引 | [`drop_levels.rs`](../crates/cli/src/pass/drop_levels.rs)、[`verify_pack.rs`](../crates/cli/src/pass/verify_pack.rs) |
| 音声窓と再整列 | [`observation_windows.rs`](../crates/perception/src/observation_windows.rs)、[`asr_alignment.rs`](../crates/perception/src/asr_alignment.rs) |
| 語頭回復 | [`marker_recovery.rs`](../crates/perception/src/observation/dialogue/marker_recovery.rs) |
