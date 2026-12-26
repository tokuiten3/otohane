--------------------------- MODULE ObservationJobs ---------------------------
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
