----------------------- MODULE ListeningAttestation -----------------------
EXTENDS Naturals

CONSTANTS AllowUndeliveredAudio, AllowSelfAttested, AllowCompaction, AllowUnboundAnswer, AllowHandwritten,
          AllowMapClip, AllowNoiseOverride, AllowUniquePerfDrop, AllowPartialReplacement,
          AllowUnknownClear, AllowDirectorCutWithoutOwner

Classes == {"noise", "performance", "unknown"}
Clips == {"drop", "short"}
Independent == {"log_verified", "owner_confirmed"}

(*--algorithm ListeningAttestation
variables
  authority = "none",
  compaction = 0,
  coverageFull = FALSE,
  delivered = FALSE,
  waveformOk = FALSE,
  answerBound = FALSE,
  heard = "none",
  earlier = "none",
  factClass = "none",
  clip = "none",
  receipted = FALSE,
  reason = "none",
  tagged = FALSE,
  someAdopted = FALSE,
  allAdopted = FALSE,
  published = FALSE;
begin
  attest:
    with cls \in Classes do
      heard := cls;
    end with;
    either
      authority := "attested";
    or
      authority := "owner_confirmed";
    or
      with c \in {0, 1}, cov \in BOOLEAN, wav \in BOOLEAN, bound \in BOOLEAN, audio \in BOOLEAN do
        compaction := c;
        coverageFull := cov;
        waveformOk := wav;
        answerBound := bound;
        delivered := audio;
        if cov /\ wav /\ (audio \/ AllowUndeliveredAudio) /\ (c = 0 \/ AllowCompaction) /\ (bound \/ AllowUnboundAnswer) then
          authority := "log_verified";
        else
          authority := "rejected";
        end if;
      end with;
    end either;

  merge:
    with old \in Classes \cup {"none"} do
      earlier := old;
      if old = "performance" /\ heard # "performance"
         /\ authority # "owner_confirmed" /\ ~AllowNoiseOverride then
        factClass := "performance";
      else
        factClass := heard;
      end if;
    end with;

  evidence:
    with kind \in Clips, valid \in BOOLEAN do
      clip := kind;
      receipted := valid;
    end with;

  edit:
    with r \in {"wait", "staff", "cue", "retake", "director_cut"},
         t \in BOOLEAN, some \in BOOLEAN, all \in BOOLEAN do
      reason := r;
      tagged := t;
      someAdopted := some \/ all;
      allAdopted := all;
    end with;

  gate:
    if \/ AllowMapClip /\ clip = "short"
       \/ /\ receipted \/ AllowHandwritten
          /\ authority \in Independent \/ (AllowSelfAttested /\ authority = "attested") then
      if factClass = "noise" then
        published := reason # "director_cut" \/ authority = "owner_confirmed" \/ AllowDirectorCutWithoutOwner;
      elsif factClass = "unknown" then
        published := AllowUnknownClear;
      else
        published :=
          \/ AllowUniquePerfDrop
          \/ /\ reason = "retake"
             /\ allAdopted \/ (AllowPartialReplacement /\ someAdopted)
             /\ tagged \/ authority = "owner_confirmed"
          \/ /\ reason = "director_cut"
             /\ authority = "owner_confirmed" \/ AllowDirectorCutWithoutOwner;
      end if;
    end if;
end algorithm; *)

NoPublishWithoutIndependentProof ==
  published => authority \in Independent

HandwrittenEvidenceNeverPublishes ==
  published => (receipted /\ authority \in Independent)

LogVerifiedProvesTheAnswer ==
  (authority = "log_verified") =>
    (compaction = 0 /\ coverageFull /\ delivered /\ waveformOk /\ answerBound)

OnlyTheOwnerErasesPerformance ==
  (factClass # "none" /\ earlier = "performance" /\ factClass # "performance")
    => authority = "owner_confirmed"

NoUniquePerformanceDrop ==
  (published /\ factClass = "performance") =>
    \/ (reason = "retake" /\ allAdopted /\ (tagged \/ authority = "owner_confirmed"))
    \/ (reason = "director_cut" /\ authority = "owner_confirmed")

UnknownNeverClearsDrop ==
  (factClass = "unknown") => ~published

=============================================================================
