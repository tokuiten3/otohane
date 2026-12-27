--------------------------- MODULE TrackPublication ---------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Tracks,
    GainRefs,
    Findings,
    AllowOverwritePublished,
    AllowGainRefDrift,
    AllowPrematureComplete,
    AcceptanceInvalidatesBuild,
    AllowMissingGainRefValid,
    AllowMoveBeforeGainCheck

(*--algorithm TrackPublication
variables
    published = {},
    moved = {},
    staged = [t \in Tracks |-> "none"],
    stagedHash = [t \in Tracks |-> 0],
    committing = "none",
    commitPhase = "idle",
    createdGainRef = FALSE,
    frozenGainRef = "none",
    gainRefPresent = FALSE,
    trackGainRef = [t \in Tracks |-> "none"],
    initialBuild = [t \in Tracks |-> 0],
    publishedBuild = [t \in Tracks |-> 0],
    buildHash = [t \in Tracks |-> 1],
    publishedHash = [t \in Tracks |-> 0],
    acceptedFindings = [t \in Tracks |-> {}],
    trackValid = [t \in Tracks |-> FALSE],
    workState = "incomplete";

begin
  loop:
    while TRUE do
      either
        \* Unpublished, unstaged track edits change build hash.
        with t \in Tracks \ (published \cup moved) do
          if committing = "none" /\ staged[t] = "none" /\ buildHash[t] = 1 then
            buildHash[t] := 2;
          end if;
        end with;
      or
        \* Stage a build with a candidate gain reference (can race across tracks).
        with t \in Tracks \ (published \cup moved), g \in GainRefs do
          if committing = "none" /\ staged[t] = "none" then
            staged[t] := g;
            stagedHash[t] := buildHash[t];
          end if;
        end with;
      or
        \* Acquire publication lock and perform gain-reference freeze/check.
        with t \in Tracks \ published do
          if committing = "none" /\ staged[t] # "none" then
            if AllowMoveBeforeGainCheck then
              \* Broken order: move artifact before gain-reference conflict check.
              moved := moved \cup {t};
              trackGainRef[t] := staged[t];
              publishedBuild[t] := stagedHash[t];
              if gainRefPresent /\ staged[t] # frozenGainRef then
                \* Conflict detected too late: staged artifact already moved to output.
                staged[t] := "none";
                stagedHash[t] := 0;
              elsif ~gainRefPresent /\ published # {} then
                staged[t] := "none";
                stagedHash[t] := 0;
              else
                if ~gainRefPresent then
                  frozenGainRef := staged[t];
                  gainRefPresent := TRUE;
                  createdGainRef := TRUE;
                else
                  createdGainRef := FALSE;
                end if;
                committing := t;
                commitPhase := "moved";
              end if;
            elsif ~gainRefPresent then
              if published = {} then
                frozenGainRef := staged[t];
                gainRefPresent := TRUE;
                createdGainRef := TRUE;
                committing := t;
                commitPhase := "checked";
              else
                \* Frozen gain-reference.json missing while prior tracks published: safe abort.
                staged[t] := "none";
                stagedHash[t] := 0;
              end if;
            elsif staged[t] = frozenGainRef \/ AllowGainRefDrift then
              createdGainRef := FALSE;
              committing := t;
              commitPhase := "checked";
            else
              \* Gain-reference conflict detected before move: safe abort.
              staged[t] := "none";
              stagedHash[t] := 0;
            end if;
          end if;
        end with;
      or
        \* Non-atomic move of staged artifact into output directory.
        if committing # "none" /\ commitPhase = "checked" then
          with t = committing do
            moved := moved \cup {t};
            trackGainRef[t] := staged[t];
            if AllowOverwritePublished /\ published # {} then
              with prev \in published do
                publishedBuild := [publishedBuild EXCEPT ![t] = stagedHash[t], ![prev] = 3];
              end with;
            else
              publishedBuild[t] := stagedHash[t];
            end if;
            commitPhase := "moved";
          end with;
        end if;
      or
        \* Non-atomic metadata commit (build-ref + state) or rollback on failure.
        if committing # "none" /\ commitPhase = "moved" then
          with t = committing do
            either
              published := published \cup {t};
              initialBuild[t] := stagedHash[t];
              publishedHash[t] := stagedHash[t];
              trackValid[t] := TRUE;
              staged[t] := "none";
              stagedHash[t] := 0;
              createdGainRef := FALSE;
              committing := "none";
              commitPhase := "idle";
            or
              \* Post-move metadata write failed: roll back moved artifact and newly created gain-ref.
              moved := moved \ {t};
              trackGainRef[t] := "none";
              publishedBuild[t] := 0;
              if createdGainRef then
                gainRefPresent := FALSE;
                frozenGainRef := "none";
              end if;
              staged[t] := "none";
              stagedHash[t] := 0;
              createdGainRef := FALSE;
              committing := "none";
              commitPhase := "idle";
            end either;
          end with;
        end if;
      or
        \* Accept a review finding without mutating published artifact identity.
        with t \in published, f \in Findings \ acceptedFindings[t] do
          if committing = "none" then
            acceptedFindings[t] := acceptedFindings[t] \cup {f};
            if AcceptanceInvalidatesBuild then
              buildHash[t] := 3;
              trackValid[t] := FALSE;
            end if;
          end if;
        end with;
      or
        \* Revoke an accepted finding without mutating published artifact identity.
        with t \in published, f \in acceptedFindings[t] do
          if committing = "none" then
            acceptedFindings[t] := acceptedFindings[t] \ {f};
            if AcceptanceInvalidatesBuild then
              buildHash[t] := 3;
              trackValid[t] := FALSE;
            end if;
          end if;
        end with;
      or
        \* Frozen gain-reference.json disappears from disk; verification marks tracks stale.
        if committing = "none" /\ gainRefPresent /\ published # {} then
          gainRefPresent := FALSE;
          if ~AllowMissingGainRefValid then
            trackValid := [t \in Tracks |-> FALSE];
            workState := "incomplete";
          end if;
        end if;
      or
        \* Mark work complete when all tracks are published and verified.
        if committing = "none"
           /\ ((published = Tracks /\ gainRefPresent /\ \A t \in Tracks : trackValid[t])
               \/ (AllowPrematureComplete /\ published # {})) then
          workState := "complete";
        end if;
      or
        goto Done;
      end either;
    end while;
end algorithm; *)

PublishedArtifactsImmutable ==
    \A t \in published : publishedBuild[t] = initialBuild[t]

PublishedTracksMatchFrozenGainReference ==
    /\ ((published # {} \/ moved # {}) => frozenGainRef # "none")
    /\ \A t \in published \cup moved : trackGainRef[t] = frozenGainRef

WorkCompleteOnlyWhenAllPublished ==
    (workState = "complete") =>
        /\ published = Tracks
        /\ gainRefPresent
        /\ \A t \in Tracks : trackValid[t]

AcceptancePreservesBuildValidity ==
    \A t \in published :
        /\ buildHash[t] = publishedHash[t]
        /\ (gainRefPresent => trackValid[t])

MissingGainRefInvalidatesPublished ==
    (~gainRefPresent) =>
        /\ workState # "complete"
        /\ \A t \in published : ~trackValid[t]

NoOrphanedMovedArtifacts ==
    (committing = "none") => (moved = published)
=============================================================================
