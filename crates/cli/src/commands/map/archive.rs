use crate::commands::util::InvalidResultExt;
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
};

use otohane_io::{
    analysis::{self, SourceAsrSegment},
    audio::with_verified_audio,
    script::Script,
    work::Track,
};
use otohane_plan::{
    decisions::{AnalysisSet, BindingInput, CandidateInput, Id, MarkerBinding, SourceBinding},
    interval::SourceRange,
    snapshot::ContentHash,
    time::{Clock, SampleRate},
};
use serde::Deserialize;

use super::{invalid, Span};
use crate::pass::{AnalysisSidecar, GapInputs, LineCoverageEvidence, SealedRevision};

const SOURCE_CLOCK: u64 = 7;

#[derive(Deserialize)]
struct AnalysisEvidence {
    provenance: Provenance,
    observations: Vec<Observation>,
}

#[derive(Deserialize)]
struct Provenance {
    script_revision: String,
}

#[derive(Deserialize)]
struct Observation {
    pulses: Option<Vec<Pulse>>,
}

#[derive(Deserialize)]
pub(super) struct Pulse {
    pub at: i64,
    pub start: i64,
    pub end: i64,
}

#[derive(Deserialize)]
struct DialogueEvidence {
    reads: Vec<RefinedRead>,
}

#[derive(Deserialize)]
pub(super) struct RefinedRead {
    pub dialogue_id: String,
    #[serde(default)]
    pub asr_indices: Vec<usize>,
    pub coarse: Span,
    pub lexical: Option<Span>,
    pub retained: Option<Span>,
    #[serde(default)]
    pub alignment_observation_id: Option<String>,
    #[serde(default)]
    pub marker_recovery: Option<RecoveredReadReference>,
}

#[derive(Deserialize)]
pub(super) struct RecoveredReadReference {
    pub kind: String,
    pub lexical: Span,
    pub original_asr_indices: Vec<usize>,
}

pub(super) enum CandidateKind {
    Other,
    Gap { quiet: bool, unverified: bool },
}

pub(super) struct ArchivedCandidate<'a> {
    pub id: &'a str,
    pub range: SourceRange,
    pub kind: CandidateKind,
}

pub(super) struct Archive {
    pub revision: PathBuf,
    pub analysis_id: ContentHash,
    pub snapshot: ContentHash,
    pub source: SourceBinding,
    pub marker: Option<MarkerBinding>,
    pub discovery: AnalysisSet,
    pub dialogue_positions: BTreeMap<String, Vec<SourceRange>>,
    pub asr: Vec<SourceAsrSegment>,
    pub pulses: Vec<Pulse>,
    pub refined: Vec<RefinedRead>,
    pub matching_lines: BTreeSet<String>,
    pub cue_candidates: BTreeMap<String, Vec<i64>>,
    pub gaps: Option<GapInputs>,
}

#[derive(Default)]
pub(crate) struct VoicePositions {
    pub speech: BTreeMap<String, Vec<Span>>,
    takes: BTreeMap<String, Vec<Span>>,
}

impl VoicePositions {
    pub fn retained_takes(
        &self,
        utterance_id: &str,
        allocations: &[&otohane_plan::edit_v4::SegmentAllocation],
        ir: Option<&otohane_plan::timeline::TimelineIr>,
    ) -> Vec<Span> {
        let mut retained = Vec::new();
        for &take in self.takes.get(utterance_id).into_iter().flatten() {
            let mut clipped = None::<Span>;
            for allocation in allocations {
                let start = allocation.source.start().value();
                let end = allocation.source.end().value();
                let (a, b) = (take[0].max(start), take[1].min(end));
                if a < b
                    && ir.is_none_or(|ir| {
                        ir.items()
                            .iter()
                            .filter_map(|i| i.voice())
                            .any(|c| c.source().start().value() < b && a < c.source().end().value())
                    })
                {
                    clipped = Some(match clipped {
                        Some([ca, cb]) => [ca.min(a), cb.max(b)],
                        None => [a, b],
                    });
                }
            }
            if let Some(span) = clipped {
                retained.push(span);
            }
        }
        retained
    }
}

impl Archive {
    pub fn load(
        analysis: &Path,
        work_id: &str,
        track: &Track,
        script: &Script,
    ) -> io::Result<Self> {
        let (revision, latest) =
            crate::commands::util::analysis_revision(analysis, &track.project_id)?;
        let sealed = SealedRevision::read(&revision, latest)?;
        let analysis_id = sealed.id;
        let snapshot = sealed.snapshot;
        let document = analysis::ArchivedAnalysis::decode(&sealed.bytes)?;
        let (source_id, sha256, rate, frame_count) = document.source(work_id, &track.name)?;
        if source_id != format!("{}:edit", track.project_id) {
            return Err(invalid("解析が指定トラックの原音を参照していません"));
        }
        let source = SourceBinding::parse(BindingInput {
            work_id: work_id.into(),
            track_id: track.name.clone(),
            source_id,
            sha256: sha256.to_hex(),
            clock: Clock::new(SOURCE_CLOCK, SampleRate::new(rate).or_invalid()?).or_invalid()?,
            frame_count,
        })
        .map_err(|error| invalid(format!("{error:?}")))?;
        let (discovery, dialogue_positions, asr) = document.bind(&source)?;
        let marker = discovery.marker.clone();
        let archived: AnalysisEvidence = serde_json::from_slice(&sealed.bytes).or_invalid()?;
        if archived.provenance.script_revision != script.sha256 {
            return Err(invalid("解析と現在の台本の SHA-256 が一致しません"));
        }

        let refined = sealed
            .evidence(AnalysisSidecar::Dialogue)
            .map(|bytes| serde_json::from_slice::<DialogueEvidence>(bytes).map(|data| data.reads))
            .transpose()
            .or_invalid()?
            .unwrap_or_default();
        let gaps = sealed
            .evidence(AnalysisSidecar::DialogueGap)
            .map(serde_json::from_slice::<GapInputs>)
            .transpose()
            .or_invalid()?;
        let LineCoverageEvidence {
            matching_lines,
            cue_candidates,
        } = sealed
            .evidence(AnalysisSidecar::LineCoverage)
            .map(LineCoverageEvidence::decode)
            .transpose()?
            .unwrap_or_default();
        if gaps
            .as_ref()
            .is_some_and(|data| data.snapshot_sha256 != snapshot.to_hex())
        {
            return Err(invalid("解析の成果物がスナップショットと一致しません"));
        }
        let mut pulses = Vec::new();
        let mut observed_marker = false;
        for observation in archived.observations {
            if let Some(input) = observation.pulses {
                observed_marker = true;
                pulses.extend(input);
            }
        }
        match (&marker, &track.audio.marker) {
            (Some(marker), Some(path)) if observed_marker => {
                if marker.media_id().as_str() != format!("{}:marker", track.project_id) {
                    return Err(invalid("解析が指定トラックの Marker を参照していません"));
                }
                let hash = ContentHash::parse_hex(marker.sha256()).or_invalid()?;
                with_verified_audio(path, hash, |reader| {
                    let info = reader.info();
                    if info.sample_rate != rate || info.frames != frame_count as u64 {
                        return Err(invalid("Marker の形式が解析の音声時計と一致しません"));
                    }
                    Ok(())
                })?;
            }
            (None, None) => (),
            _ => return Err(invalid("現在の Marker と解析の Marker 観測が一致しません")),
        }
        Ok(Self {
            revision,
            analysis_id,
            snapshot,
            source,
            marker,
            discovery,
            dialogue_positions,
            asr,
            pulses,
            refined,
            matching_lines,
            cue_candidates,
            gaps,
        })
    }

    pub(super) fn candidates(&self) -> impl Iterator<Item = io::Result<ArchivedCandidate<'_>>> {
        self.discovery
            .candidates
            .iter()
            .map(|CandidateInput { id, start, end }| {
                let kind = if let Some(gap) = id.strip_prefix("gap-") {
                    let detail = gap.split_once('-');
                    CandidateKind::Gap {
                        quiet: detail.is_some_and(|(_, acoustic)| {
                            acoustic.split('-').next() == Some("quiet")
                        }),
                        unverified: detail.is_some_and(|(reason, _)| reason == "unverified"),
                    }
                } else {
                    CandidateKind::Other
                };
                let range =
                    SourceRange::from_values(self.source.clock(), *start, *end).or_invalid()?;
                Ok(ArchivedCandidate { id, range, kind })
            })
    }

    pub(super) fn voice_positions(&self) -> VoicePositions {
        let frames = |r: SourceRange| [r.start().value(), r.end().value()];
        let mut speech: BTreeMap<_, Vec<_>> = self
            .dialogue_positions
            .iter()
            .map(|(id, ranges)| (id.clone(), ranges.iter().copied().map(frames).collect()))
            .collect();
        let mut takes = BTreeMap::<_, Vec<_>>::new();
        for read in &self.refined {
            let is_midline_piece = read
                .alignment_observation_id
                .as_deref()
                .is_some_and(|id| id.starts_with("midline-"));
            if !is_midline_piece {
                takes
                    .entry(read.dialogue_id.clone())
                    .or_default()
                    .push(read.coarse);
            }
            let leading_verified = read
                .asr_indices
                .iter()
                .find_map(|&index| {
                    self.asr
                        .binary_search_by_key(&index, |s| s.asr_index)
                        .ok()
                        .map(|at| &self.asr[at])
                })
                .is_some_and(|segment| {
                    segment.position_verified
                        && segment
                            .raw_dialogue_id
                            .as_ref()
                            .is_none_or(|id| id == &read.dialogue_id)
                });
            if !leading_verified {
                continue;
            }
            for &index in &read.asr_indices {
                let Ok(at) = self.asr.binary_search_by_key(&index, |s| s.asr_index) else {
                    continue;
                };
                let segment = &self.asr[at];
                if segment.position_verified
                    && segment
                        .raw_dialogue_id
                        .as_ref()
                        .is_none_or(|id| id == &read.dialogue_id)
                {
                    speech
                        .entry(read.dialogue_id.clone())
                        .or_default()
                        .push(frames(segment.range));
                }
            }
        }
        // Older analyses can identify takes without an indexed dialogue read.
        // Only an exact verified ASR range can supply words in that case.
        if self.refined.is_empty() {
            let candidates = super::dialogue_take_ranges(&self.discovery);
            for segment in self
                .asr
                .iter()
                .filter(|s| s.position_verified && s.raw_dialogue_id.is_none())
            {
                let range = frames(segment.range);
                let mut owners = candidates
                    .iter()
                    .filter(|(_, spans)| spans.contains(&range));
                if let Some((&line, _)) = owners.next() {
                    if owners.next().is_none() {
                        speech.entry(line.to_owned()).or_default().push(range);
                    }
                }
            }
            takes.extend(
                candidates
                    .into_iter()
                    .map(|(id, spans)| (id.to_owned(), spans)),
            );
        }
        for ranges in speech.values_mut() {
            *ranges = crate::commands::util::merge_intervals(std::mem::take(ranges));
        }
        takes.retain(|_, ranges| {
            ranges.sort_unstable();
            ranges.dedup();
            ranges.len() > 1
        });
        VoicePositions { speech, takes }
    }

    pub fn v3_dialogue_ranges(
        &self,
        script: &Script,
        project_config: &ProjectConfig,
    ) -> io::Result<BTreeMap<Id, Vec<SourceRange>>> {
        super::v3_dialogue_ranges(
            script,
            &self.source,
            &self.discovery,
            &self.dialogue_positions,
            &self.asr,
            project_config,
        )
    }
}

#[cfg(test)]
impl Archive {
    pub(super) fn fixture(binding: BindingInput) -> Self {
        let hash = ContentHash::parse_hex(&binding.sha256).unwrap();
        let source = SourceBinding::parse(binding).unwrap();
        let discovery = AnalysisSet {
            binding: source.clone(),
            marker: None,
            candidates: vec![],
            candidate_groups: vec![],
            candidate_edges: vec![],
            candidate_ranges: vec![],
        };
        Self {
            revision: PathBuf::new(),
            analysis_id: hash,
            snapshot: hash,
            source,
            marker: None,
            discovery,
            dialogue_positions: BTreeMap::new(),
            asr: vec![],
            pulses: vec![],
            refined: vec![],
            matching_lines: BTreeSet::new(),
            cue_candidates: BTreeMap::new(),
            gaps: None,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::script::{Line, LineKind};

    #[test]
    fn retained_retakes_use_verified_asr_segments_even_without_ctc_words() {
        use otohane_plan::edit_v4::SegmentAllocation;
        let clock = Clock::new(SOURCE_CLOCK, SampleRate::new(48_000).unwrap()).unwrap();
        let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();
        let mut archive = Archive::fixture(BindingInput {
            work_id: "work".into(),
            track_id: "track".into(),
            source_id: "voice".into(),
            sha256: "ab".repeat(32),
            clock,
            frame_count: 1000,
        });
        for (index, (a, b, verified)) in [(10, 70, true), (85, 95, false), (100, 160, true)]
            .into_iter()
            .enumerate()
        {
            archive.asr.push(SourceAsrSegment {
                asr_index: index + 1,
                id: index.to_string(),
                range: range(a, b),
                text: "test".into(),
                dialogue_id: None,
                raw_dialogue_id: None,
                position_verified: verified,
            });
        }
        archive.refined = serde_json::from_value(serde_json::json!([
            {"dialogue_id":"line","asr_indices":[0,1],"coarse":[10,70],"lexical":[20,60]},
            {"dialogue_id":"line","asr_indices":[2,3],"coarse":[85,160],"lexical":null}
        ]))
        .unwrap();
        let positions = archive.voice_positions();
        assert_eq!(positions.speech["line"], [[10, 70]]);
        let allocation = |a, b| SegmentAllocation {
            segment: Id::parse("use".into()).unwrap(),
            utterance_id: Id::parse("line".into()).unwrap(),
            source: range(a, b),
        };
        let whole = allocation(0, 200);
        let first_only = allocation(0, 75);
        let second_only = allocation(85, 200);
        assert_eq!(
            positions.retained_takes("line", &[&whole], None),
            [[10, 70], [85, 160]]
        );
        assert_eq!(
            positions.retained_takes("line", &[&first_only, &second_only], None),
            [[10, 70], [85, 160]]
        );
        assert_eq!(
            positions.retained_takes("line", &[&second_only], None),
            [[85, 160]]
        );

        archive.refined = serde_json::from_value(serde_json::json!([
            {"dialogue_id":"line","asr_indices":[0,1],"coarse":[10,70],"lexical":[20,60],"alignment_observation_id":null},
            {"dialogue_id":"line","asr_indices":[3],"coarse":[100,160],"lexical":[105,155],"alignment_observation_id":"midline-ctc-3"}
        ]))
        .unwrap();
        let midline = archive.voice_positions();
        assert!(midline
            .retained_takes("line", &[&first_only, &second_only], None)
            .is_empty());

        use otohane_plan::decisions::{
            CandidateInput, DiscoveryGroupInput, DiscoveryGroupKindInput,
        };
        archive.refined.clear();
        archive.discovery.candidates = vec![
            CandidateInput {
                id: "first".into(),
                start: 10,
                end: 70,
            },
            CandidateInput {
                id: "second".into(),
                start: 85,
                end: 160,
            },
        ];
        archive
            .discovery
            .candidate_groups
            .push(DiscoveryGroupInput {
                id: "alternatives".into(),
                kind: DiscoveryGroupKindInput::Take {
                    dialogue_id: "line".into(),
                    candidate_ids: vec!["first".into(), "second".into()],
                },
            });
        let legacy = archive.voice_positions();
        assert_eq!(legacy.speech["line"], [[10, 70]]);
        assert_eq!(
            legacy.retained_takes("line", &[&whole], None),
            [[10, 70], [85, 160]]
        );
    }

    #[test]
    fn ledger_dialogue_ranges_use_only_evidence_available_to_verify() {
        let hash = ContentHash::parse_hex(&"a".repeat(64)).unwrap();
        let clock = Clock::new(SOURCE_CLOCK, SampleRate::new(48_000).unwrap()).unwrap();
        let binding = BindingInput {
            work_id: "work".into(),
            track_id: "track".into(),
            source_id: "source".into(),
            sha256: hash.to_hex(),
            clock,
            frame_count: 96_000,
        };
        let script = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: hash.to_hex(),
            lines: vec![Line {
                id: "line".into(),
                line_number: 1,
                kind: LineKind::Dialogue("おはようございます".into()),
            }],
        };
        let ordinary = SourceRange::from_values(clock, 1_000, 2_000).unwrap();
        let archive = Archive {
            dialogue_positions: BTreeMap::from([("line".into(), vec![ordinary])]),
            refined: vec![RefinedRead {
                dialogue_id: "line".into(),
                asr_indices: vec![0],
                coarse: [5_000, 6_000],
                lexical: Some([5_100, 5_900]),
                retained: Some([5_200, 5_800]),
                alignment_observation_id: None,
                marker_recovery: None,
            }],
            ..Archive::fixture(binding)
        };
        let verify_ranges = super::super::v3_dialogue_ranges(
            &script,
            &archive.source,
            &archive.discovery,
            &archive.dialogue_positions,
            &archive.asr,
            &Default::default(),
        )
        .unwrap();
        assert_eq!(
            archive
                .v3_dialogue_ranges(&script, &Default::default())
                .unwrap(),
            verify_ranges
        );
        assert_eq!(
            verify_ranges[&Id::parse("line".into()).unwrap()],
            [ordinary]
        );
    }
}
