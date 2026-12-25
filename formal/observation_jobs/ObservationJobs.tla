--------------------------- MODULE ObservationJobs ---------------------------
\* 1 回の観測が使う短命 CTC ワーカーの寿命と、出力を公開する条件。
\*   acquire        crates/cli/src/commands/observation/server/native.rs の
\*                  acquire_route。再生キャッシュの命中か Model::infer の起動。
\*   waitForExit    crates/cli/src/commands/ctc/store.rs の Model::infer。
\*                  終了待ち、期限切れ時の kill と wait、read_store の検証。
\*   publish        acquire_route の publish_ctc_replay。保存先は製品コードごとに
\*                  分かれるため、別のコードの出力は再生の候補にならない
\*   cleanup        acquire の一時ディレクトリの破棄
EXTENDS Naturals

CONSTANTS SingleWorker, HoldInput, ReapOnTimeout, CheckStore

(*--algorithm ObservationJobs
variables workers = 0, inputHeld = TRUE, timedOut = FALSE,
          valid = FALSE, published = FALSE, finished = FALSE;
begin
  acquire:
    either
      valid := TRUE;
    or
      workers := IF SingleWorker THEN 1 ELSE 2;
      inputHeld := HoldInput;
      waitForExit:
        either
          workers := 0;
          with ok \in BOOLEAN do valid := ok; end with;
        or
          timedOut := TRUE;
          if ReapOnTimeout then workers := 0; end if;
        end either;
    end either;
  publish:
    published := ~timedOut /\ (valid \/ ~CheckStore);
  cleanup:
    inputHeld := FALSE;
    finished := TRUE;
end algorithm; *)

OneWorkerPerAttempt == workers <= 1
InputHeldUntilExit == workers > 0 /\ ~timedOut => inputHeld
NoOrphan == finished => workers = 0
ValidatedStoreOnly == published => valid /\ ~timedOut
=============================================================================
