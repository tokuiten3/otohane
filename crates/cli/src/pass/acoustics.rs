use crate::util::{ensure, invalid, InvalidResultExt};
use std::io;

use otohane_plan::{
    clean_handles::CleanHandleEvidence,
    decisions::{CandidateInput, Id},
    gap_discovery::{GapCandidateFacts, GapReasonKind},
    interval::{DisjointSpans, SourceRange},
    observation::{AcousticEnvelope, AsrTranscript},
    snapshot::InputSnapshot,
    time::Source,
};
use serde::{Deserialize, Serialize};

use super::{dialogue_gaps::frame_list as rows, VoicePassError};

pub(crate) const FILE: &str = "acoustic-evidence.json";

const CLEAN_SCHEMA: &str = "otohane.clean-evidence.v2";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedCleanEvidence {
    schema: String,
    asr_observation_id: String,
    asr_coverage: Vec<[i64; 2]>,
    speech: Vec<[i64; 2]>,
    unplaced: Vec<[i64; 2]>,
    non_asr_sound: Vec<[i64; 2]>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AcousticReceipt {
    measured: Vec<[i64; 2]>,
    quiet: Vec<[i64; 2]>,
    protected: Vec<[i64; 2]>,
    confirmed_clean: Vec<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    clean_evidence: Option<RecordedCleanEvidence>,
}

pub(super) struct LoadedAcoustics {
    pub measured: DisjointSpans<Source>,
    pub quiet: DisjointSpans<Source>,
    pub protected: DisjointSpans<Source>,
    pub confirmed_clean: DisjointSpans<Source>,
    pub clean_evidence: Option<CleanHandleEvidence>,
}

impl AcousticReceipt {
    pub fn from_recorded(
        snapshot: &InputSnapshot,
        envelope: &AcousticEnvelope,
        audible: &DisjointSpans<Source>,
        protected: &DisjointSpans<Source>,
        clean: &DisjointSpans<Source>,
        asr: (&Id, &AsrTranscript),
        candidates: &[CandidateInput],
    ) -> io::Result<Self> {
        let clock = snapshot.bundle().clock();
        ensure!(
            clean.clock() == clock,
            "confirmed clean audio uses a different source clock"
        );
        let limit = snapshot.bundle().extent();
        let measured = DisjointSpans::covering(
            clock,
            envelope.windows.iter().map(|window| window.range).collect(),
        )
        .or_invalid()?;
        for &range in clean.spans() {
            if !limit.contains(range).or_invalid()? || !measured.contains(range).or_invalid()? {
                return Err(invalid(
                    "confirmed clean audio lacks source measurement coverage",
                ));
            }
        }
        let quiet = measured.difference(audible).or_invalid()?;
        let (asr_id, transcript) = asr;
        let clean_evidence = transcript
            .unplaced_ranges
            .as_ref()
            .map(|unplaced| -> io::Result<_> {
                let speech = DisjointSpans::covering(
                    clock,
                    transcript
                        .segments
                        .iter()
                        .map(|segment| segment.range)
                        .collect(),
                )
                .or_invalid()?;
                let mut non_asr = audible.difference(&speech).or_invalid()?.spans().to_vec();
                for candidate in candidates.iter().filter(|candidate| {
                    GapCandidateFacts::from_id(&candidate.id).is_some_and(|gap| {
                        gap.kind == Some(GapReasonKind::AudibleWithoutAsr)
                            && gap.audible == Some(true)
                    })
                }) {
                    non_asr.push(
                        SourceRange::from_values(clock, candidate.start, candidate.end)
                            .or_invalid()?,
                    );
                }
                let non_asr_sound = DisjointSpans::covering(clock, non_asr).or_invalid()?;
                Ok(RecordedCleanEvidence {
                    schema: CLEAN_SCHEMA.into(),
                    asr_observation_id: asr_id.as_str().into(),
                    asr_coverage: rows(&transcript.coverage),
                    speech: rows(&speech),
                    unplaced: rows(unplaced),
                    non_asr_sound: rows(&non_asr_sound),
                })
            })
            .transpose()?;
        Ok(Self {
            measured: rows(&measured),
            quiet: rows(&quiet),
            protected: rows(protected),
            confirmed_clean: rows(clean),
            clean_evidence,
        })
    }

    pub fn bind(self, snapshot: &InputSnapshot) -> Result<LoadedAcoustics, VoicePassError> {
        let extent = snapshot.bundle().extent();
        let bind =
            |rows| super::bound_spans(extent, rows, "recorded acoustic evidence exceeds source");
        let measured = bind(self.measured)?;
        let quiet = bind(self.quiet)?;
        let protected = bind(self.protected)?;
        let confirmed_clean = bind(self.confirmed_clean)?;
        for spans in [&quiet, &confirmed_clean] {
            if !spans.difference(&measured).or_invalid()?.spans().is_empty() {
                return Err(invalid("recorded acoustic evidence includes unmeasured audio").into());
            }
        }
        let clean_evidence = self
            .clean_evidence
            .map(|raw| -> Result<_, VoicePassError> {
                if raw.schema != CLEAN_SCHEMA {
                    return Err(invalid("unknown clean evidence schema").into());
                }
                Id::parse(raw.asr_observation_id).map_err(|error| invalid(format!("{error:?}")))?;
                let coverage = bind(raw.asr_coverage)?
                    .intersection(&measured)
                    .or_invalid()?;
                let excluded = bind(raw.speech)?
                    .union(&bind(raw.unplaced)?)
                    .or_invalid()?
                    .union(&bind(raw.non_asr_sound)?)
                    .or_invalid()?
                    .union(&protected)
                    .or_invalid()?;
                CleanHandleEvidence::new(extent, coverage, excluded)
                    .map_err(|error| invalid(error).into())
            })
            .transpose()?;
        Ok(LoadedAcoustics {
            measured,
            quiet,
            protected,
            confirmed_clean,
            clean_evidence,
        })
    }
}
