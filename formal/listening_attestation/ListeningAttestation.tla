----------------------- MODULE ListeningAttestation -----------------------
\* 聴取記録の照合（attest）・矛盾する事実の統合・受領記録の再検証・固有演技保護の確定ゲートモデル。
\*   attest    crates/cli/src/pass/listening/attest.rs, log_check.rs, rollout/antigravity.rs  音声・網羅・compaction・最終回答の照合
\*   merge     crates/cli/src/pass/listening/facts.rs                 同じ区間の事実の統合
\*   evidence  crates/cli/src/pass/listening/receipt.rs               受領記録からの再導出（手書きの heard は試聴用でも地図の short-* でも証跡なし）
\*   gate      crates/plan/src/edit_v3/checks.rs                      区間ごとの証明・replaced_by / unique_performance と確定ゲート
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
    \* 同じ区間に以前のログ検証済みの事実がある場合、演技を消せるのは本人確認だけ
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
    \* 平文の authority や台帳の heard は、受領記録から同じ事実を再導出できなければ証跡にならない
    \* clip は台帳の heard が指す ID の種類。地図の short-* は位置の参照で、証明にはならない
    with kind \in Clips, valid \in BOOLEAN do
      clip := kind;
      receipted := valid;
    end with;

  edit:
    \* tagged は、捨てた区間の中で実際に読まれた台詞を lines が指していること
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
