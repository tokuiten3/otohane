--------------------------- MODULE TrackExecution ---------------------------
EXTENDS Naturals, Sequences, FiniteSets

CONSTANTS
    Inputs,
    Workers,
    Independent,
    MaxLanes,
    StopOnCommitPanic,
    TurnSpansLanes,
    GuardCompletes,
    CommitLastTrack

Jobs == Cardinality(Workers)
Indexes == 0..(Inputs - 1)
None == Inputs

Conflicts(i, j) == {i, j} \notin Independent
Blocked(i, next, done) ==
    \E j \in next..(i - 1) : Conflicts(i, j) /\ j \notin done

(*--algorithm TrackExecution
variables
    lo = 0, hi = Jobs,
    stopped = FALSE,
    chan = <<>>,
    orderNext = 0,
    orderDone = {},
    pops = [i \in Indexes |-> 0],
    finished = {},
    observing = {},
    observed = <<>>,
    committed = <<>>,
    pending = {},
    enqueuing = FALSE,
    outcome = "running";

define
    ComputedOnce == \A i \in Indexes : pops[i] <= 1

    CommitsInOrder == \A k \in 1..Len(committed) : committed[k] = k - 1

    BoundedBacklog ==
        /\ hi - Len(committed) <= Jobs
        /\ Cardinality(pending) + Len(chan) <= Jobs

    EnqueueWhileActive == enqueuing => ~stopped

    ReceiverConnected == outcome # "disconnected"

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

LoopExitStopsQueue == pc["main"] \in {"m_join", "Done"} => stopped

NormalJoinComplete ==
    pc["main"] = "Done" /\ outcome = "success" =>
        /\ \A i \in Indexes : pops[i] = 1
        /\ finished = Indexes
        /\ committed = [k \in 1..Inputs |-> k - 1]

WaitingHasUnfinishedEarlier ==
    \A w \in Workers :
        pc[w] = "o_wait" /\ Blocked(index[w], orderNext, orderDone)
            => \E j \in 0..(index[w] - 1) : Conflicts(index[w], j) /\ j \notin finished
=============================================================================
