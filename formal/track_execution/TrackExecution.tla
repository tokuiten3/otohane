--------------------------- MODULE TrackExecution ---------------------------
(***************************************************************************)
(* work::run のトラック並列実行（順序付き実行器と観測の順番待ち）のモデル。*)
(*                                                                         *)
(* 約束: 正常終了では各トラックをちょうど 1 回計算し、入力順に確定する。   *)
(* 確定待ちの結果は jobs 件を超えない。競合する観測は入力順に行う。     *)
(* 全件確定・確定の失敗・確定の panic・計算の panic の各経路で、           *)
(* thread::scope の join を妨げるデッドロックを検査する。                  *)
(* 害: 止まったまま返らない work、二重の計算、順序の入れ替わった確定、     *)
(* 同じ再生キーの Live/Replay 来歴がワーカーの速さで変わること。           *)
(*                                                                         *)
(* ラベルは次のコードの不可分な 1 手（Mutex を握った 1 区間、または        *)
(* チャンネル操作 1 回）に対応する。                                       *)
(*   w_pop w_send  crates/cli/src/commands/work/executor.rs             *)
(*                 WorkQueue::pop とワーカーのループ                       *)
(*                 check/build の質問も計算結果に含めて 1 回で送る。       *)
(*   m_*           executor.rs  execute_ordered の確定ループ、             *)
(*                 WorkQueue::enqueue、CommitSession::drop、thread::scope の join   *)
(*   w_compute o_* w_guard                                                 *)
(*                 crates/foundation/src/execution.rs                      *)
(*                 track_observation_guard、observation_turn、             *)
(*                 ObservationOrder::{wait,complete}                       *)
(*                 （crates/cli/src/commands/work.rs が計算の先頭で     *)
(*                 guard を置く。work/track.rs の Analyze はレーンが複数の *)
(*                 トラックで全レーンを 1 つの turn で囲み、各レーンは     *)
(*                 recording.rs の dialogue_observations から              *)
(*                 observation.rs の Acquisition::acquire で入れ子の turn  *)
(*                 を取る。o_lane がレーン 1 本の ASR/CTC で、turn 内で   *)
(*                 CTC Replay の検索と必要な場合の推論・保存を行う）       *)
(* build の任意の完成音 ASR は原音の Replay を読み書きせず、w_compute 内。 *)
(* run_analysis の音響走査は turn に参加せず、Replay キャッシュに触れない。 *)
(* 各レーン内で走査を join するため、モデルではレーンの計算に含める。       *)
(*                                                                         *)
(* 仮定: 計算そのもの（推論の permit や永続キャッシュの鍵ロックを含む）は  *)
(* 必ず終わる。Condvar の待ちは await で表し、通知の取りこぼしは扱わない   *)
(* （待つ側は Mutex を握ったまま条件を見直し、起こす側は同じ Mutex の下で  *)
(* 条件を変える）。                                                        *)
(* 範囲外: 推論の permit と鍵ロックの順序、Mutex の poison、プロセス間。   *)
(***************************************************************************)
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Inputs,             \* 入力トラック数（1 以上）
    Workers,            \* ワーカースレッド。要素数が min(jobs, Inputs)
    Independent,       \* 競合しないトラック番号のペア（クラウド ASR で原音 SHA が異なる）
    MaxLanes,           \* 1 トラックが観測するレーン数の上限
    StopOnCommitPanic,  \* FALSE = 旧手順: 確定の panic でキューを止めない
    TurnSpansLanes,     \* FALSE = 旧手順: レーンごとに turn を取り直す
    GuardCompletes,     \* FALSE = guard の drop がトラックを完了にしない
    CommitLastTrack     \* FALSE = 最後の結果を確定せずに正常終了する

Jobs == Cardinality(Workers)
Indexes == 0..(Inputs - 1)
None == Inputs

Conflicts(i, j) == {i, j} \notin Independent
Blocked(i, next, done) ==
    \E j \in next..(i - 1) : Conflicts(i, j) /\ j \notin done

(*--algorithm TrackExecution
variables
    lo = 0, hi = Jobs,      \* WorkQueue.ready の Range
    stopped = FALSE,        \* WorkQueue.ready = None
    chan = <<>>,            \* mpsc チャンネル
    orderNext = 0,          \* ObservationState.next
    orderDone = {},         \* ObservationState.completed
    pops = [i \in Indexes |-> 0],
    finished = {},          \* 計算を終えた（guard を drop した）トラック
    observing = {},         \* turn を持っているトラック
    observed = <<>>,        \* レーンを観測した順
    committed = <<>>,       \* 確定した順
    pending = {},
    enqueuing = FALSE,
    outcome = "running";

define
    \* 各トラックは高々 1 回だけ取り出される。
    ComputedOnce == \A i \in Indexes : pops[i] <= 1

    \* 確定は入力順で、抜けも重複もない。
    CommitsInOrder == \A k \in 1..Len(committed) : committed[k] = k - 1

    \* 取り出し済みで未確定のトラックも、確定待ちの結果も jobs 件まで。
    BoundedBacklog ==
        /\ hi - Len(committed) <= Jobs
        /\ Cardinality(pending) + Len(chan) <= Jobs

    \* enqueue はキューが動いている間だけ呼ばれる（expect "commit loop is active"）。
    EnqueueWhileActive == enqueuing => ~stopped

    \* 確定ループが待つ間、結果を送るワーカーが残っている
    \* （expect "workers are alive during ordered execution"）。
    ReceiverConnected == outcome # "disconnected"

    \* 競合するトラックは同時に観測せず、全レーンを入力順に観測する。
    ObservesInWorkOrder ==
        /\ \A i, j \in observing : i # j => ~Conflicts(i, j)
        /\ \A p, q \in 1..Len(observed) :
            p < q /\ Conflicts(observed[p], observed[q]) => observed[p] <= observed[q]
end define;

macro Complete(index)
begin
    if index >= orderNext /\ index \notin orderDone then
        with done = orderDone \cup {index},
             next = CHOOSE n \in orderNext..Inputs :
                 /\ \A j \in orderNext..(n - 1) : j \in done
                 /\ (n = Inputs \/ n \notin done)
        do
            orderNext := next;
            orderDone := {j \in done : j >= next};
        end with;
    end if;
end macro;

process main = "main"
variables msg = [index |-> None, panic |-> FALSE], nextCommit = 0, undispatched = Jobs;
begin
    m_recv:
        while nextCommit < Inputs do
            await chan # <<>> \/ \A w \in Workers : pc[w] = "Done";
            if chan = <<>> then
                outcome := "disconnected";
                goto m_stop;
            else
                msg := Head(chan);
                chan := Tail(chan);
                if msg.panic then
                    outcome := "worker_panic";
                    goto m_stop;
                else
                    pending := pending \cup {msg.index};
                end if;
            end if;
    m_commit:
            while nextCommit \in pending do
                pending := pending \ {nextCommit};
                either
                    if CommitLastTrack \/ nextCommit # Inputs - 1 then
                        committed := Append(committed, nextCommit);
                    end if;
                    nextCommit := nextCommit + 1;
                or
                    outcome := "commit_error";
                    goto m_stop;
                or
                    outcome := "commit_panic";
                    goto m_stop;
                end either;
    m_enqueue_begin:
                if undispatched < Inputs then
                    enqueuing := TRUE;
    m_enqueue:
                    hi := undispatched + 1;
                    undispatched := undispatched + 1;
                    enqueuing := FALSE;
                end if;
            end while;
        end while;
    m_stop:
        if StopOnCommitPanic \/ outcome # "commit_panic" then
            stopped := TRUE;
        end if;
        if outcome = "running" then
            outcome := "success";
        end if;
    m_join:
        await \A w \in Workers : pc[w] = "Done";
end process;

process worker \in Workers
variables index = None, panicked = FALSE, lanesLeft = 0;
begin
    w_pop:
        await stopped \/ lo < hi;
        if stopped then
            goto Done;
        else
            index := lo;
            lo := lo + 1;
            pops[index] := pops[index] + 1;
        end if;
    w_compute:
        either
            with n \in 1..MaxLanes do
                lanesLeft := n;
            end with;
            goto o_wait;
        or
            \* 観測に入る前に失敗・panic する、または観測しないコマンド
            with p \in BOOLEAN do
                panicked := p;
            end with;
            goto w_guard;
        end either;
    o_wait:
        await ~Blocked(index, orderNext, orderDone);
        observing := observing \cup {index};
    o_lane:
        observed := Append(observed, index);
        lanesLeft := lanesLeft - 1;
        if TurnSpansLanes /\ lanesLeft > 0 then
            goto o_lane;
        end if;
    o_release:
        observing := observing \ {index};
        Complete(index);
        if lanesLeft > 0 then
            goto o_wait;
        else
            with p \in BOOLEAN do
                panicked := p;
            end with;
        end if;
    w_guard:
        finished := finished \cup {index};
        if GuardCompletes then
            Complete(index);
        end if;
    w_send:
        chan := Append(chan, [index |-> index, panic |-> panicked]);
        if panicked then
            goto Done;
        else
            goto w_pop;
        end if;
end process;
end algorithm; *)

\* 確定ループを抜けたら、眠っているワーカーは必ず起こされる。
LoopExitStopsQueue == pc["main"] \in {"m_join", "Done"} => stopped

NormalJoinComplete ==
    pc["main"] = "Done" /\ outcome = "success" =>
        /\ \A i \in Indexes : pops[i] = 1
        /\ finished = Indexes
        /\ committed = [k \in 1..Inputs |-> k - 1]

\* turn を待つトラックより前に、まだ計算を終えていないトラックがある
\* （前のトラックがすべて終わったのに待ち続けることはない）。
WaitingHasUnfinishedEarlier ==
    \A w \in Workers :
        pc[w] = "o_wait" /\ Blocked(index[w], orderNext, orderDone)
            => \E j \in 0..(index[w] - 1) : Conflicts(index[w], j) /\ j \notin finished
=============================================================================
