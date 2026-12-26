--------------------------- MODULE TrackPublication ---------------------------
EXTENDS Naturals, FiniteSets

CONSTANTS
    Tracks,
    GainRefs,
    Findings,
    AllowOverwritePublished,
    AllowGainRefDrift,
    AllowPrematureComplete,
    AcceptanceInvalidatesBuild

(*--algorithm TrackPublication
variables
    published = {},
    frozenGainRef = "none",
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
        with t \in Tracks \ published do
          if buildHash[t] = 1 then
            buildHash[t] := 2;
          end if;
        end with;
      or
        with t \in Tracks \ published do
          if frozenGainRef = "none" then
            with g \in GainRefs do
              frozenGainRef := g;
              trackGainRef[t] := g;
              published := published \cup {t};
              initialBuild[t] := buildHash[t];
              publishedBuild[t] := buildHash[t];
              publishedHash[t] := buildHash[t];
              trackValid[t] := TRUE;
            end with;
          else
            either
              trackGainRef[t] := frozenGainRef;
              if AllowOverwritePublished then
                with prev \in published do
                  publishedBuild := [publishedBuild EXCEPT ![t] = buildHash[t], ![prev] = 3];
                end with;
              else
                publishedBuild[t] := buildHash[t];
              end if;
              published := published \cup {t};
              initialBuild[t] := buildHash[t];
              publishedHash[t] := buildHash[t];
              trackValid[t] := TRUE;
            or
              if AllowGainRefDrift then
                with g \in GainRefs \ {frozenGainRef} do
                  trackGainRef[t] := g;
                  published := published \cup {t};
                  initialBuild[t] := buildHash[t];
                  publishedBuild[t] := buildHash[t];
                  publishedHash[t] := buildHash[t];
                  trackValid[t] := TRUE;
                end with;
              end if;
            end either;
          end if;
        end with;
      or
        with t \in published, f \in Findings \ acceptedFindings[t] do
          acceptedFindings[t] := acceptedFindings[t] \cup {f};
          if AcceptanceInvalidatesBuild then
            buildHash[t] := 3;
            trackValid[t] := FALSE;
          end if;
        end with;
      or
        if (published = Tracks /\ \A t \in Tracks : trackValid[t])
           \/ (AllowPrematureComplete /\ published # {}) then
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
    /\ (published # {} => frozenGainRef # "none")
    /\ \A t \in published : trackGainRef[t] = frozenGainRef

WorkCompleteOnlyWhenAllPublished ==
    (workState = "complete") =>
        /\ published = Tracks
        /\ \A t \in Tracks : trackValid[t]

AcceptancePreservesBuildValidity ==
    \A t \in published :
        /\ buildHash[t] = publishedHash[t]
        /\ trackValid[t]
=============================================================================
