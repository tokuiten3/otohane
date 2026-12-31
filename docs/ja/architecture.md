[English](../architecture.md) | 日本語

# 音声編集アーキテクチャ

本書は、`otohane` の実装を対象とする防衛公開文書（defensive publication）です。7 章までが現行実装の説明であり、続く変形例は代替案です。

本書は、音声認識の欠落や整列の失敗を無音と取り違えて原音を削除しない仕組み、独立した聴取証跡による公開ゲート、およびゲイン適用・ミックス後の計測検証を、第三者が再現できる粒度で公開します。記載する数値は実装の既定値であり、方式の成立限界ではありません。

## 音声素材の準備

生成は利用側のエージェントが担当します。ローカルの音声コマンドはWAVリーダー、DSPメーター、本番のループ検査を使います。SE一覧は出現ごとに候補と割当を区別します。取り込み先は新規ディレクトリで、下書きのパスはその場所が基準です。採用時は作品ルート基準に直し、再ビルドと `--require-se-audition` 付きの検査を行います。

## 用語

| 用語 | English | 意味 |
| --- | --- | --- |
| 原音 | source recording | 編集前の収録音声。SHA-256、標本周波数、総フレーム数 `N` で識別します。 |
| 区間台帳 | edit ledger | `[0, N)` を隙間・重複なく区分した区間の列です（`otohane.edit.v3` または `otohane.edit.v4` の話者レーン）。 |
| 入力台帳 | input ledger | 判定結果を適用する前の現行の区間台帳です。 |
| 採用・不採用・未確定 | `use`, `drop`, `unreviewed` | 区間の編集状態です。 |
| 境界識別子 | boundary ID | 原音、由来、フレーム位置を結び付ける識別子です。 |
| 判定用データ | judgment request | 原音の抜粋、指示文、識別情報の組です。 |
| 要求識別子 | request token | 判定用データの内容から導く識別子です。 |
| 有効な判定結果 | valid judgment | 対応検査を通り、不採用を許容する分類を持つ判定結果です。 |
| 必須確認区間 | mandatory review segment | 有効な判定結果がそろうまで確定を止める区間です。 |
| 確認索引 | verification manifest | 1 つの編集版に対する必須確認項目の一覧です。 |

時間範囲はすべて、始端を含み終端を含まない整数フレームの半開区間です。

## 全体の流れ

```mermaid
flowchart TD
    A[原音<br/>source recording] --> B[全尺の音声窓と逐語 ASR<br/>full-coverage windows + verbatim ASR]
    A --> C[音響活動<br/>acoustic activity]
    A --> D[音素 CTC 確率列<br/>phoneme CTC emissions]
    B --> E[独立した整列と検証<br/>independent alignment + validation]
    D --> E
    M[収録マーカー<br/>recording markers] --> F[語頭回復<br/>onset recovery]
    E --> F
    D --> F
    E --> G[区間台帳<br/>gapless edit ledger]
    F --> G
    C --> G
    G -->|未確定から選定<br/>select from unreviewed| H[聴取パック<br/>pack drop and pack mix]
    H --> I[外部の聴取者または人<br/>external listener or human]
    I --> J{独立証跡照合<br/>attest}
    J -->|不一致・未検証<br/>mismatch or unverified| G
    J -->|log_verified or owner_confirmed| K{確定要求ごとの検査<br/>finalization gate}
    K -->|不足・保護対象<br/>missing or protected| L[未完了<br/>incomplete]
    K -->|充足<br/>satisfied| N[編集版の生成<br/>render]
    N --> O[適用ゲインによる再確認<br/>gain-aware verification]
    N --> P[指摘の自動突合<br/>reconcile]
```

文字起こし結果だけでは、呼吸、笑い、物音、小声といった台詞以外の音を取りこぼすことがあります。区間台帳は「認識されなかった」「整列できなかった」「計測上静か」を別の状態として区別します。音のある範囲を削除するには、その音自体を聴いた判定が必要です。

### 観測の分離と設定の同一性

文字列認識（文字起こし API またはオフライン `pack asr` の回答）、ローカル音素 CTC 確率列、音響観測、聴取証跡はそれぞれ独立して保持します。外部認識をローカル整列や聴取証跡の代替として扱わないため、汎用 ASR で運用できます。

設定の解決と識別子には次の規則を適用します。

- 埋め込み既定値（`crates/foundation/resources/vocabulary.toml`）と実効 4 プリセット（`default` / `narration` / `dialogue` / `asmr`）はバイナリから直接読み込み、作品ごとの入力・任意の 1 段外部プロファイル `extends:`（`otohane.profile.v1`）・上書きは `otohane.yaml`（`otohane.work.v1`）と `$OTOHANE_HOME/config.toml`（`otohane.machine.v1`）で解決します。
- 入力識別子は 4 段階ハッシュ（`analysis_hash` / `edit_hash` / `build_hash` / `qc_hash`）と `decisions/<track>.json`（`otohane.decisions.v1`）の 4 区分へ分離します。`ledger` は `edit_hash`、`se_overrides` は `build_hash`、`script_bindings` は録音時台詞指紋（`analysis_hash`）と ID 再照合（`edit_hash`）に帰属し、`accepted_findings` と `heard_lines` は `build_hash` から除外して所見受領によるビルド失効循環を防ぎます。
- `editing.voice.target_lufs` 指定時は最初のトラック公開で `<output>/.otohane/gain-reference.json`（`otohane.gain-reference.v1`）を凍結し、後続トラックを N=1 で同一の絶対出力ラウドネス基準（上限 `-1.0 dBFS`）へ独立公開します。ピーク超過時は自動減衰せず `gain_reference_unreachable` で停止します。

## 1. 区間台帳と確定の抑止

### 1.1 文字列の時間範囲を独立に検証する

1. 原音を文字起こしします。
2. 原音から独立に算出した音素 CTC 確率列と文字列の各断片を照合し、始端フレームと終端フレームを決めます。
3. 整列した音素の平均確率が `>= 0.20`、かつ発話速度が `0 <= モーラ毎秒 <= 14` を満たす範囲だけを検証済み（`verified`）にします。
4. 条件を満たさない範囲は、文字列が台本と一致していても未検証のまま確認対象へ戻します。

### 1.2 音響活動を求める

- 20 ms ごとに全チャネルの最大レベルを求めます。下限は `-200 dBFS` です。
- 窓レベルの 10 パーセンタイルを静音床（noise floor）とします。
- `level > -200 dBFS` かつ `level >= min(静音床 + 6 dB, 原音の最大レベル)` の窓を音響活動あり（audible）とし、連続する窓を結合します。

しきい値を原音の最大レベルで頭打ちにすることで、全体が小さい録音でも音響活動を取りこぼしません。

### 1.3 台帳を隙間なく作る

次のいずれかに該当する台帳は拒否します。

- 先頭区間が `0` から始まらない、または末尾区間が `N` で終わらない場合
- 区間どうしに重複または隙間がある場合
- 区間識別子が重複している、未知の境界識別子を含む、または別の原音に属する境界一覧を参照している場合

この検査により、ASR が何も返さなかった範囲も必ずいずれかの区間に含まれます。

#### 話者ごとの被覆と番組時間

単一話者の `audio:`（内部で `voices: { solo: ... }` へ正規化しつつ単一話者のトラック中央値計測を維持）は `otohane.edit.v3`、複数話者および明示 `voices:` は `otohane.edit.v4` を使います。話者 `s` の原音長を `Nₛ`、区間列を `[aᵢ, bᵢ)` とし、各レーンで独立に次を検査します。

```text
a₀ = 0,  aᵢ < bᵢ,  bᵢ = aᵢ₊₁,  b_last = Nₛ
```

- 各話者の原音クロックは独立しており、話者間の発話順は番組側の割当で決めます。
- `allocations` が採用区間と発話 ID を対応付け、別話者や独立した間が挟まる箇所で番組スロットとの整合を検査します。
- 異なるレーンの同時発話は 1 つの番組スロットを共有できます。
- 原音側の効果音は話者・区間・境界を参照し、番組側の効果音はブロックを参照します。
- Windows の話者ディレクトリに限り、識別子中の `:` を `%3A` へエスケープします。

### 1.4 未確定区間を残す

全フレーム集合を `T`、台本行に対応付いた検証済み範囲の和集合を `V`、音響活動範囲の和集合を `A` とすると、未確定区間は少なくとも次を含みます。

```text
Unreviewed ⊇ (T − V) ∩ A
```

一部だけが重なる区間も未確定として残します。さらに、未検証の読み、台本行に対応しない認識文字列、演技指示の範囲、マーカーの周辺、音響活動と重なる静音区間も未確定に加えます。

`wait` として自動で不採用にできるのは、静音条件を満たし、音響活動検査で無音であり、保持対象のいずれの範囲にも含まれない区間だけです。残りは原音と台本を聴いて確認する対象にします。

```mermaid
flowchart TD
    S[区間<br/>segment] --> Q1{検証済みかつ台本対応か<br/>verified and bound?}
    Q1 -->|yes| U[採用候補<br/>use candidate]
    Q1 -->|no| Q2{音響活動と重なるか<br/>overlaps audible?}
    Q2 -->|yes| R[未確定<br/>unreviewed]
    Q2 -->|no| Q3{静音かつ保持対象外か<br/>quiet and unclaimed?}
    Q3 -->|yes| W[自動の不採用<br/>auto drop: wait]
    Q3 -->|no| R
```

### 1.5 未確定範囲を判定する

1. 不採用を提案する前、または提案した後に、保持している範囲から判定対象を選びます。
2. 各対象範囲の全フレームを原音から抜き出し、文字列に表れない音も分類できるモデルへ渡します。
3. 各範囲を `silence`（無音）、`noise`（収録雑音）、`staff`（スタッフの声・合図）、`breath`（演技外の呼吸）、`performance`（演技）の 5 種類に分類します。複数の音が混ざる場合は `performance` を優先し、判断に迷う場合は `unknown` を返させます。
4. 判定結果が、原音、対象範囲、前後文脈、抜粋波形のすべてと一致することを検査します（2 章）。
5. 検査は常に入力台帳に対して行い、合格した結果を写し（評価用台帳）へ適用します。これにより、証跡の記録によって判定結果が自ら無効になる事態を防ぎます。

### 1.6 不採用を許容する条件

| 不採用の理由 | 必要な証跡 | 確定を止める条件 |
| --- | --- | --- |
| `wait` または `noise` | `silence`、`noise`、`staff`、`breath` のいずれかを示す独立証跡 | 結果がない、自己申告（`attested`）のみ、`unknown`、`performance`、または計測結果と矛盾する `silence` 判定 |
| `retake` | 区間を覆う独立聴取証跡、および演技を含む場合は採用側を指す有効な `replaced_by` | 証跡の欠落や被覆不足、または演技・台詞を含むのに `lines`・`performance_lines` のいずれかが置換先の採用区間にない（`unique_performance`） |
| `director_cut` | `owner_confirmed`、空でない `note`、`replaced_by` なし（行全体の省略時は `omitted_lines` も併記） | 本人確認未満（`log_verified` 単独を含む）、`replaced_by` の付与（`unique_performance`）、または空の `note`（`missing_director_cut_note`） |
| `staff` または `cue` | 演技でないことを示す独立証跡 | 証跡や `content` の欠落、自己申告（`attested`）のみ、`unknown`、または `performance`（`unique_performance`）。演技を捨てられるのは置換済みの `retake` か本人確認付きの `director_cut` だけです。 |

#### 証跡の適用規則

- `lines` は、各行の台詞位置が不採用区間と実際に重なる場合だけ数えます。
- 行に対応付かない演技は、どの採用テイクが置き換えたかを機械で確かめられないため、置換を受け入れるには `owner_confirmed` が必要です。
- 台帳の `heard`（`drop-NNN` や `short-*` など）は音声の位置を指す参照にすぎません。受領記録がなければ `unverified_heard` として確定を止めます。
- 自己申告であっても、`performance` または `unknown` が報告された区間は計測上静かでも確定を止めます。
- 必須確認区間の証跡には、`pack drop` のリールを聴いた独立聴取が必要です。地図の短い抜粋や、章・テイク全体を通した長いクリップは、区間を覆っていても代替になりません。
- 入力台帳にすでに `performance` と記録されている区間は、判定結果で非演技へ降格させません。

#### 採用案の生成（`propose`）

- `propose` は各行で最後に読み切ったテイクを選び、先行テイクを `replaced_by` 付きの `retake` として記録したうえで、隣接する同一アクションを結合します。台詞と CTC 座標は `annotations` に保持します。
- 最後の読みの冒頭または末尾が 1 文字でも欠けている場合、台本順と食い違う場合、または未対応の発話の前で冒頭に孤立している場合は、採用せず理由を付けて未確定に残します。
- 聴取記録がある境界をまたいで区間を結合しません。

### 1.7 確定要求ごとの検査

確定が要求されるたびに、その時点の入力台帳と音響活動から必須確認区間を計算し直します。不採用区間のうち、次のいずれかに当たるものが対象です。

- 音響活動と重なる区間
- 演技を含む台本行に対応付いている区間
- 呼吸や笑いといった非語彙の演技の採用区間に隣接する区間
- 当該行の効果音位置に隣接する区間
- 聴取用クリップと重なる区間

次の条件をすべて満たす場合だけ確定済みの台帳を発行します。1 つでも欠けていれば、`incomplete` と不足区間の一覧を返します。

```text
finalizable =
    every mandatory segment has a valid judgment
    AND no blocking finding remains
    AND no unreviewed segment remains
```

判定は確定要求のたびに現在の区間へ当て直します。再利用できるのは、原音、区間の両端、前後文脈の範囲、抜粋波形が一致する聴取事実だけです（2.1）。境界を動かした区間は再判定が必要ですが、別の区間、注記、効果音位置の編集では失効しません。

```mermaid
stateDiagram-v2
    [*] --> Unreviewed: 未確定
    Unreviewed --> Requested: 判定要求
    Requested --> Checking: 応答取得
    Checking --> Unreviewed: 不一致・unknown
    Checking --> DropConfirmed: 不採用を許容
    Checking --> Use: 演技
    DropConfirmed --> Unreviewed: 範囲変更
    Unreviewed --> Blocked: 確定要求
    Blocked --> Requested: 再判定
```

### 1.8 試聴と公開の分離

`build --draft` は判定が不足していても `drafts/` 配下に試聴版を出力します。キャッシュは無効になり、省略した検査が `draft.not_enforced` に列挙されます。複数話者では `voice-draft.json` と `timeline.json` も出力します。試聴版を公開版へ昇格する経路はなく、公開出力と状態の更新には通常の `build` で確定条件を再評価する必要があります。

## 2. 聴取パック、独立証跡照合、区間単位の聴取事実

`pack`、`attest`、`reconcile` の各コマンドはローカルのファイルと実行ログを入力として、オフラインで決定論的に動作します。

### 2.1 区間単位の聴取事実と編集判断の分離

`drop-facts.json` は各聴取事実を `(source_sha256, source_range, context_range, clip_wav_sha256)` で識別します。この組は原音上の半開区間、前後文脈の範囲、無増幅の抜粋波形を一意に特定します。無関係な編集、注記、`se_anchors` の変更では失効しませんが、`--context-sec` を変えると別のキーになります。`unknown` の結果は保存しますが、不採用は止めたまま次の `pack drop` に再び含めます。

`performance` と矛盾する結果を上書きできるのは `owner_confirmed` だけです。`--merge-cache` はログ、パック、受領記録のハッシュといった来歴を保ったまま統合し、置き換えた過去の証跡を重複なく `history` に追記します。`attest` と `reconcile` の `--out` は排他的に公開します。指定できるのは新しいパスか、同じ内容のファイルがあるパスで、`--merge-cache` を含む入力とは別のパスにします。

索引ファイル単体には不採用を確定する権限がありません。`log_verified` と `owner_confirmed` の各事実には、パック、判定、対象ログの写しを収めた `<名前>.receipts/<id>/` が必要です。`check` と `build` は毎回、受領記録と原音から事実を再導出して照合します。`pack drop --cache` と `propose --cache` でも、再検証に通らない事実はキャッシュミスとして扱います。受領記録には音声が含まれるため、公開リポジトリには入れないでください。

`build` は検証済みの証明種別を `build-report.json` の `drop_proofs` に記録し、build ID に結び付けます。後続の `check --build-report` と `status` は記録された種別だけを使い、未記録の区間を証明済みへ格上げしません。`drop_proofs` がないレポートは受領記録を付けて再ビルドする必要があり、そうしなければ `heard` を持つ不採用区間が `unverified_heard` で失敗します。

### 2.2 聴取パック

- `otohane pack drop` は前後文脈付きのリール WAV（既定 3 秒）、任意の `--mp4` 動画、`timetable.json`、`pack.json`、回答スキーマを書き出します。`--cache` を付けると未ヒットと `unknown` だけを出力します。`--segment` で明示した区間はキャッシュを無視して出力します。`--mp4` では尺を固定し、実測した動画の長さを `pack.json` に記録します。
- `otohane pack mix` は公開済み音声を重複付きのセクション（既定では最大 12 分、重複 30 秒）と対応する台本抜粋に分割します。`--diff-from <prev-build-report>` を指定すると、前回ビルドとの PCM 差分と、削除によって新しく生じた継ぎ目の周辺だけを抽出します。

### 2.3 独立証跡照合と指摘突合

#### 独立証跡照合（`otohane attest`）

`otohane attest` は元のパックの SHA-256、回答の網羅性、ハッシュの一致を検証してから権限を付与します。人手確認には `--verdicts` と `--owner-confirm` を使い、自動配信証跡の照合は現在 2 種類の外部 AI エージェント実行ログ形式（Astra JSONL および Antigravity/Gemini `transcript_full.jsonl`）に対応しています。

- **メディアとモデルの検査。** サンプルレート、チャネル数、総フレーム数は各 WAV から直接読み取り、`pack.json` との不一致を拒否します。網羅率の分母にも実測長を使います。メディアを含まないパックは `no_media` として拒否します。回答や判定に `model` がある場合、ログに記録された唯一のモデル名と一致しなければなりません。
- **Astra ログ（`--log JSONL`）。** ツール呼び出し、時刻窓、省略された音声の両端を、実際に配信された完全な WAV と順序・本数・長さ・両端の一致で結び付けます。各チャンクをフルレートでラグ探索し、パック音声との正規化相互相関（NCC）が `0.99` 以上、全編 100% 網羅、`compaction == 0` であることを要求します。同じログの最終回答にある `pack_sha256`、判定、モデル名を `--verdicts` と照合するため、別セッションのログで手書き回答を通すことはできません。レート制限で音声が返らなかった呼び出しは件数として記録しますが、網羅率には含めません。
- **Antigravity（Gemini）ログ（`--log transcript_full.jsonl`）。** 形式を自動判別し、1 ターン 1 窓の WAV 読取について要求と結果を順に対応付けます。ログ内のパスは開かず、総時間（実長 ±1 ms）と WAV の SHA-256 先頭 128 ビット（`media_sha256_prefix128`）を照合します。前回出力を差し引き直前の配信音声を 32 トークン毎秒で補正した入力増分を求め、30 トークン毎秒未満の増分、1 秒未満の窓、並列読取、計数欠落を除外します。これは配信の推定であり波形照合ではありません。単一モデル、全編網羅、`CHECKPOINT` なしを要求し、終端回答または冒頭の送信者への送信成功回答までを対象とします。セッション UUID や先頭イベントが一致するログは独立票に数えません。
- **権限レベルと診断。** `--waveform-ncc-min` を `0.99` 未満に設定した場合や `--diagnose` を付けた場合は、診断結果だけを返し証跡を書き出しません。Astra はモノラル波形を比較するため、内容を聴いた証明にはなりますが、ステレオ定位や左右差は証明できません。`--owner-confirm` は `authority: owner_confirmed` を付与します（`--log` と排他）。どちらも省略した場合は自己申告の `authority: attested` 止まりとなり、公開ゲートを解除しません。

#### 指摘突合（`otohane reconcile`）

`otohane reconcile` は指摘を `build-report.json`、`se-placements.json`、`timeline.json` と突合し、機械検査との重複、効果音の実測結果、タイムライン位置、複数ラン間の合意を報告します。

- `subjective_consensus` に投票できるのは受領記録で裏付けられた聴取だけです。自己申告（`attested`）、一般の JSON、テキスト指摘は票を持たない `reference_inputs` として扱います。
- 票は独立した証跡単位で集計します。同じログ、同じセッション、または正規化後に同一となる回答は、写しや改行コードが異なっても 1 ランと数えます。
- 別のビルドやパックの記録、`pass` と指摘の併記、解釈できない行は、理由と行番号を添えて拒否します。
- `complete` が `true` になるのは、検証済みの聴取が全セクションを覆い、`incomplete_sections`（`unknown`）、`unmapped_findings`、`out_of_range_findings` がすべて空で、効果音の証拠を `se_reconciliation_error` なしに読み取れ、さらに `--post-mix-asr FILE` 指定時は完成音 ASR が `mix.wav` の全フレームを網羅して `post_mix_asr.uncovered_ranges` が空のときだけです。未網羅の聴取範囲は `uncovered_ranges` に列挙します。`complete` が `false` の間は終了コード `2` を返します。

#### 信頼境界の限界

これらの検査は、聴き漏らし、取り違え、裏付けのない自己申告を検出します。ローカルのファイル書き込み権限を持つ利用者による偽造までは防げません。

- 署名のない rollout および transcript JSONL ログで確認できるのは、パックの音声と回答との整合性までであり、ログの作成主体は証明できません。
- `--owner-confirm` は本人認証や聴取実績の検証を伴わないローカル宣言です。エージェントや自動処理は本人の指示なしに指定してはいけません。
- 受領記録、聴取事実、ビルドレポートの SHA-256 は破損と取り違えを検出するためのものであり、暗号署名ではありません。

## 3. 適用ゲインによる再確認

原音では目立たなかった音でも、編集版でゲインを上げると聞こえることがあります。レンダー後、`wait` または `noise` として不採用にした各区間を、実際に適用したゲイン `G`（dB）で評価し直します。

```text
post_gain_peak = max(source_peak_dbfs + G, -200)
floor_excess   = max_200ms_level − noise_floor

mandatory when post_gain_peak > -38 dBFS
            OR floor_excess   > 12 dB
```

- 絶対ピーク条件は、ゲイン `G` によって聞こえるようになる単発の音を検出します。
- 静音床との差は、持続する小さな音を検出します。`G` は両辺に同じだけ加わるため、通常は相殺されます。
- 200 ms の窓を 1 フレームずつ動かし、逆相の音が打ち消し合わないように左右チャネルを別々に二乗します。

条件に当てはまる区間を必須確認区間とし、抜粋の識別情報と推奨再生ゲイン `G` を確認索引へ記録します。すべての必須確認区間に合格判定がそろうまで完了になりません。この測定の対象は単独話者のビルドです。複数話者のビルドに不採用区間がある場合は、`dropped_clips` を `unmeasured` として記録し、完了を止めます。

レンダー前でも、静音床との差だけで予備検査ができます。`G` が確定した後、ピーク条件を加えて再評価します。

## 4. 編集版に束縛した確認索引

必須確認区間は、無増幅の 24 bit PCM として全長を原音から抜き出し、再生時にゲイン `G` を適用します。

確認索引の ID は、次の項目を固定順序で直列化した値の SHA-256 です。

```text
schema, work, track, build_id,
mix_sha256, timeline_sha256,
sample_rate, program_frames,
required_clips[] (clip ID, range, WAV SHA-256, recommended gain, ...),
sections[]
```

```mermaid
flowchart TD
    A[確認索引を読み込む<br/>load manifest] --> B{ハッシュが再現するか<br/>digests reproduce?}
    B -->|no| X[拒否<br/>reject]
    B -->|yes| C{回答が build と一致するか<br/>answers match build?}
    C -->|no| X
    C -->|yes| D{全項目が合格か<br/>all pass?}
    D -->|no| I[未完了<br/>incomplete]
    D -->|yes| K[完了<br/>complete]
```

未回答、`fail`、`review` が 1 つでもあれば検証は未完了になります。同じ抜粋であっても、ビルドやゲインが変わると確認索引の ID が変わるため、過去の合格判定は流用できません。

## 5. 全尺の音声窓と CTC 再整列

### 5.1 音声窓

1. 原音を左右平均の 16 kHz モノラルへ変換し、PCM の SHA-256 を記録します。
2. 20 ms ごとの RMS（dB）を求め、10 窓（200 ms）の移動平均で音響包絡を作ります。
3. 直前の分割点から 12 秒以上 24 秒未満の範囲で、包絡が最小となる位置を次の分割点にします。
4. 残りが 24 秒以下になるまで繰り返し、末尾まで隙間なく覆います。

先頭から末尾まで全区間を連続した窓で覆うため、小声や呼吸もすべて入力に残ります。

### 5.2 逐語 ASR

各窓を反復や言い直しを含めて逐語で文字起こしします。プロバイダのタイムスタンプは使いません。OpenAI、Gemini、OpenAI 互換 API はこの共通インタフェースで扱います。

`otohane pack asr` は 5.1 の手順を作品の話者レーンまたは単体の `--audio WAV` に適用し、音声、窓一覧、回答ひな形を書き出します。任意の `--mp4` はサンプル境界を動かさずに動画尺を秒単位で切り上げ、動画のパス、ダイジェスト、尺を `pack_sha256` の対象外にします。`--asr-transcript` を指定すると、`analyze`、`transcript`、`excerpt --from final` は原音・前処理・窓と回答の一致を検証し、ローカルで音素整列を行います。

`otohane align` は Beatrice v4 と内蔵 `jpreprocess` を使って完成音と日本語台本を直接強制整列します。行と文単位の時刻を `alignment.json` に出力し、`--vtt` 指定時は WebVTT も書き出します。

### 5.3 仮配置と探索

1. 窓の文字列を文末記号で分割します。
2. 文字数比で窓の時間を按分し、仮の範囲を割り当てます。
3. 内蔵 `jpreprocess` 辞書で読みを音素列へ変換します。原音側は短命の CPU ワーカーが 16 kHz 入力に対し 320 サンプル刻みで Beatrice v4 FP32 ONNX を実行します。
4. 各仮範囲の周辺を探索し、独立に算出したフレーム単位の音素確率列へ CTC 強制整列を行います。
5. どの音素にも当てはまらない音は既定の対数確率 `-0.50` のワイルドカードへ割り当て、欠落した呼吸や雑音が隣接音素に吸い付くのを抑えます。
6. 得られた範囲の前に 0.1 秒、後に 0.2 秒の余白を付け、原音フレームへ戻します。

```mermaid
flowchart LR
    W[音声窓<br/>window] --> T[逐語文字列<br/>verbatim text]
    T --> P[文字数按分<br/>proportional placement]
    P --> S[周辺探索<br/>local search]
    E[音素 CTC 確率列<br/>CTC emissions] --> S
    S --> V{評価値と発話速度<br/>score and speech rate}
    V -->|pass| OK[検証済み<br/>verified]
    V -->|fail| NG[未検証 → 未確定<br/>unverified → unreviewed]
```

検証条件は 1.1 と同じです。モーラ数の計算では拗音などの小書き仮名を除きます。

## 6. マーカー近傍の語頭回復

収録マーカーで台詞を区切っている場合、ASR が取りこぼした語頭を原音から探索します。

1. マーカーの前 5 秒から後 8 秒までを探索窓にします。
2. 後続部分が認識されており語頭だけが欠けた台本行を探します。行全体が欠けた候補は別の分岐で処理します。
3. 台本行の音素列を保存済みの CTC 確率列と照合します。
4. 該当する条件をすべて満たす場合だけ回復を採用します。

| 条件 | 既定値 |
| --- | --- |
| 平均確率 | 語頭 `>= 0.35`、行全体 `>= 0.40` |
| 支持のある音素の割合 | `>= 75%` |
| 音響活動のある割合 | `>= 50%` |
| 長さ | `<= 仮名数 / 1.9 + 1.0` 秒 |
| 欠けた語頭単独の再検証 | 上記の平均確率・支持・音響活動を満たし、長さ `>= 150 ms` |
| 観測済みの後続部分との差 | `<= 200 ms` |
| 重なる候補の比較 | 最良の平均確率が次点を `>= 0.15` 上回ること（満たさなければ両方不採用） |

### 境界の扱い

| 境界の由来 | 回復した語頭の内部 | 回復失敗時 |
| --- | --- | --- |
| ASR の開始境界 | **除外する** | 維持 |
| ASR の終了境界 | 維持 | 維持 |
| マーカー | 維持 | 維持 |
| 静音の谷 | 維持 | 維持 |

語の途中で切断しないよう、ずれていた ASR の開始境界だけを除外します。行全体の回復では置き換える境界がないため何も除外しません。回復に失敗した候補は `unreviewed` のまま残し、不採用の根拠にはしません。

```mermaid
flowchart TD
    M[マーカー<br/>marker] --> W[探索窓<br/>search window]
    W --> C{後続あり・語頭欠落か<br/>suffix present, onset missing?}
    C -->|yes| A[台本音素を照合<br/>align script phonemes]
    A --> G{回復条件<br/>recovery criteria}
    G -->|pass| S[ずれた ASR 開始境界のみ除外<br/>suppress displaced ASR onset only]
    G -->|fail| U[未確定のまま保持<br/>keep unreviewed]
    S --> K[他の境界はすべて維持<br/>keep all other boundaries]
```

## 7. 波形照合と完成音の検査

### 7.1 有界な正規化相互相関

長さ `m` の照合片 `w` と開始位置 `k` の原音窓 `x` に対し、それぞれ平均を引いたベクトルを `W`、`Xₖ` と定義します。

```text
NCC(k) = Σᵢ Wᵢ Xₖᵢ / sqrt(Σᵢ Wᵢ² × Σᵢ Xₖᵢ²)
Σᵢ Xₖᵢ² = Σᵢ xₖ₊ᵢ² − (Σᵢ xₖ₊ᵢ)² / m
```

- 分散が極めて小さい窓では正規化を省き、分母の不安定なピークを避けます。
- 照合片に合わせて FFT ブロック長 `B` を選び、隣接ブロックを `m−1` サンプル重ねて巡回畳み込みの無効部分を捨て、最大 `B−m+1` 個の開始位置を順に評価します。
- 窓和と二乗和はブロック内の累積和の差分で求め、作業メモリをブロック長 `B` に比例する範囲に収めます。
- 最大値との相対差が `10⁻¹²` 以内となる最初の位置を選ぶため、ブロック境界をまたぐ同点でも後ろへずれません。

### 7.2 原音の切断と完成音の文字列

- **`voice.cutcheck.source-ctc-boundary`。** 原音の CTC 被覆を検査します。最大確率が `0.5` 以上で blank、`*`、`pau`、`sil` 以外の同一音素が連続するフレームを結合し、ピーク `[a, b)` に対して `a < cut < b` なら内部切断と判定します。必要な観測がない場合は再解析が必要であり、無音の証明にはなりません。
- **`voice.cutcheck.script-match`。** 既定は `out_of_scope` であり、合格を意味しません。明示 CLI フラグ `build --final-asr` を付けた `build` に限り完成した声 WAV を設定先プロバイダへ送信し、応答と音声の識別情報を保存します。有効時はこの検査が完了条件に含まれ、不一致は確認対象になります。受入時の再検査は保存済み応答を再利用し、再送信しません。認識窓の境界は単語の境界ではありません。

### 7.3 ストリーミング計測

`mix` は書き出した PCM をストリーミングで読み戻し、左右の積和とラウドネスを逐次更新します。3 秒窓の短時間エネルギー `E` を抽出し、`−70 LUFS` 未満の窓を除いた後、残った平均の 1% 未満の窓を除きます。生存したエネルギーの分位点を `Q` とすると、次式で算出します。

```text
lra_lu             = 10 log₁₀(Q₀.₉₅(E) / Q₀.₁₀(E))
stereo_correlation = Σ LR / sqrt(Σ L² × Σ R²)
```

- 有効な窓が残らない場合、`lra_lu` は未定義になります。
- いずれかのチャネルのエネルギーがゼロの場合、`stereo_correlation` は未定義になります。NCC と異なり、ステレオ相関は平均を引きません。
- 試聴の `meter_range` には最大 1 秒のプリロールが含まれることがあるため、全編の計測とは区別します。

## 変形例

入出力の関係を保ったまま、次の代替構成を採用できます。いずれも現行実装の必須要件ではありません。

- **整列。** 文字やサブワード単位の確率、隠れマルコフモデル、音声と文字列の埋め込み類似度による動的計画法を使います。ASR の時刻を仮配置の起点にしつつ最終範囲は独立に決め、発話速度は音節・音素・文字で数えます。
- **標本化と音響活動。** 24 kHz や 48 kHz で整列し、RMS の代わりに電力、振幅包絡、帯域別エネルギーを使います。
- **台帳。** 明示した区間の補集合に `unreviewed` などの既定状態を割り当てる規則で、すべてのフレームの状態を一意に決めます。
- **判定。** 専用の音響分類器、音響イベント検出器と言語モデルの組み合わせ、複数モデルの多数決、または人による聴取を用い、確信度が低い出力を `unknown` に割り当てます。
- **判定の順序。** 不採用を提案する前に未確定範囲を判定し、確定時に同じ対応検査を行います。
- **識別。** 判定要求ごとに一度だけ受理する乱数トークンを発行するか、台帳ハッシュに加えて境界識別子の対を照合するか、別の内容識別子・電子署名・メッセージ認証符号を使います。
- **ゲイン。** 標本の絶対値に `10^(G/20)` を掛けて振幅比較する、2 つの条件のうち一方だけを使う、または増幅済み抜粋を保存して再生時は差分ゲインだけを適用します。
- **確定の出力。** 台帳の書き出し、レンダー開始、終了コード返却、状態表示、別装置への通知を行い、抑止時は不足項目や再判定要求を返します。
- **配置。** 1 台の計算機で完結させることも、クライアント・サーバー・クラウドへ分散させることもできます。

## 形式仕様

`formal/` 配下の 5 本の PlusCal/TLA+ モデルは、重要な状態機械と並行処理の不変条件を TLC（`scripts/formal-check`）で検査します。過去の不具合を再現した破壊変種 `.cfg` が対応する不変条件を必ず破ることも同時に検証します。

| モデル | 検証する不変条件 |
| --- | --- |
| [`ListeningAttestation.tla`](../../formal/listening_attestation/ListeningAttestation.tla) | 公開には受領記録付きの独立証跡（`log_verified` または `owner_confirmed`）が必須、全編網羅・`compaction == 0`・回答拘束、未置換の固有演技削除の禁止、本人以外による `performance` 上書きの禁止、`unknown` で不採用が通過しないこと。 |
| [`ObservationJobs.tla`](../../formal/observation_jobs/ObservationJobs.tla) | 1 試行あたりワーカーは最大 1、ワーカー終了まで入力を保持、タイムアウト時に孤児プロセスを残さないこと、検証済み出力のみ公開すること。 |
| [`TrackExecution.tla`](../../formal/track_execution/TrackExecution.tla) | 有界並列のトラック実行で各トラックの計算は最大 1 回、競合順序の維持、コミット失敗時のクリーン停止、最終コミットの欠落防止。 |
| [`TrackPublication.tla`](../../formal/track_publication/TrackPublication.tla) | N=1 トラック単位独立公開において、後続ビルドが公開済みトラックを上書きしないこと、全公開トラックが凍結 `gain-reference.json` と一致すること、全トラック公開まで作品完了にしないこと、所見受領がビルドを失効させないこと。 |
| [`VerifiedAudio.tla`](../../formal/verified_audio/VerifiedAudio.tla) | パス単位でロックする検証済み音声レジストリと single-flight の包絡キャッシュが、並行更新下でも古い・未検証の結果を返さず、再取得したスタンプを信用しないこと。 |

## 実装の対応

| 処理 | 実装 |
| --- | --- |
| 機器・作品設定、プリセット、4 段階ハッシュ | [`machine.rs`](../../crates/foundation/src/config/machine.rs)、[`params.rs`](../../crates/foundation/src/config/params.rs)、[`setup_machine.rs`](../../crates/perception/src/setup_machine.rs)、[`resources.rs`](../../crates/foundation/src/config/resources.rs)、[`settings.rs`](../../crates/io/src/work/config/settings.rs) |
| 判断台帳と凍結音量基準 | [`edit/mod.rs`](../../crates/plan/src/edit/mod.rs) |
| SE 庫とラベル解決 | [`se/library.rs`](../../crates/io/src/se/library.rs) |
| 日本語 `.txt` 台本パーサと検査 | [`script/txt.rs`](../../crates/io/src/script/txt.rs) |
| 話者別台帳 | [`edit_v4.rs`](../../crates/plan/src/edit_v4.rs) |
| 波形・境界・ミックス | [`ncc.rs`](../../crates/dsp/src/ncc.rs)、[`ctc_boundary.rs`](../../crates/render/src/cutcheck/ctc_boundary.rs)、[`meters.rs`](../../crates/render/src/soundcraft/native/render/mix/meters.rs) |
| 台帳の被覆検査 | [`edit_v3/ledger.rs`](../../crates/plan/src/edit_v3/ledger.rs)、[`edit_v3.rs`](../../crates/plan/src/edit_v3.rs) |
| 未確定区間の保持 | [`map/planning.rs`](../../crates/cli/src/commands/map/planning.rs)、[`map/audio.rs`](../../crates/cli/src/commands/map/audio.rs) |
| 必須確認区間と確定 | [`edit_v3/checks.rs`](../../crates/plan/src/edit_v3/checks.rs)、[`edit_v3/non_lexical.rs`](../../crates/plan/src/edit_v3/non_lexical.rs)、[`edit_v3/voice.rs`](../../crates/plan/src/edit_v3/voice.rs) |
| 聴取パック・独立証跡照合・指摘突合 | [`pack.rs`](../../crates/cli/src/pass/listening/pack.rs)、[`attest.rs`](../../crates/cli/src/pass/listening/attest.rs)、[`rollout.rs`](../../crates/cli/src/pass/listening/rollout.rs)、[`log_check.rs`](../../crates/cli/src/pass/listening/log_check.rs)、[`waveform.rs`](../../crates/cli/src/pass/listening/waveform.rs)、[`receipt.rs`](../../crates/cli/src/pass/listening/receipt.rs)、[`facts.rs`](../../crates/cli/src/pass/listening/facts.rs)、[`reconcile.rs`](../../crates/cli/src/pass/listening/reconcile.rs) |
| 自動採用案と区間統合 | [`propose.rs`](../../crates/cli/src/commands/propose.rs)、[`map/proposal.rs`](../../crates/cli/src/commands/map/proposal.rs) |
| 適用ゲインと削除区間レベル | [`drop_levels.rs`](../../crates/cli/src/pass/drop_levels.rs) |
| 音声窓と再整列 | [`observation_windows.rs`](../../crates/perception/src/observation_windows.rs)、[`asr_alignment.rs`](../../crates/perception/src/asr_alignment.rs) |
| 語頭回復 | [`marker_recovery.rs`](../../crates/perception/src/observation/dialogue/marker_recovery.rs) |
| 文字起こしパック | [`pass/listening/pack/asr.rs`](../../crates/cli/src/pass/listening/pack/asr.rs) |
| Antigravity の配信照合 | [`pass/listening/rollout/antigravity.rs`](../../crates/cli/src/pass/listening/rollout/antigravity.rs) |
| Astra のログ照合 | [`pass/listening/rollout/astra.rs`](../../crates/cli/src/pass/listening/rollout/astra.rs) |
| 字幕の強制整列 | [`commands/align.rs`](../../crates/cli/src/commands/align.rs) |
