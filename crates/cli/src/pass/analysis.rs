use crate::util::{invalid, InvalidResultExt};
use std::collections::BTreeMap;
use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use serde::{Deserialize, Serialize};

use otohane_io::{
    analysis::{self, AnalysisArtifact, RecoveredDialoguePosition, FILE as ANALYSIS_FILE},
    filesystem::{publish_directory, publish_file},
    observations::{observe_edit_envelope, observe_marker},
    work::{PreparedTrack, Work},
};
use otohane_perception::observation::dialogue::DialogueRead;
use otohane_plan::{
    interval::DisjointSpans,
    observation::{AsrTranscript, Observation},
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    time::Source,
    timeline::TimelineIr,
};
use otohane_render::dialogue_qc::DialogueEvidence;

use super::{
    acoustics, dialogue, dialogue_gaps, line_coverage, read, se_boundaries, GapInputs,
    VoicePassError,
};
use crate::workflow::WorkflowError;

const RECEIPT_FILE: &str = "analysis-receipt.json";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct AnalysisReceipt {
    snapshot_sha256: String,
    analysis_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    acoustic_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dialogue_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dialogue_gap_sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    line_coverage_sha256: Option<String>,
}

pub(super) struct FinishedDialogue<'a> {
    pub(super) transcript: &'a AsrTranscript,
    pub(super) coarse: dialogue::CoarseAlignment,
    pub(super) refined: Vec<DialogueRead>,
}

pub(super) fn finished_dialogue<'a>(
    track: &PreparedTrack,
    edit: &Path,
    asr: &'a Observation,
    local: Option<&dialogue::RecordedDialogue>,
) -> io::Result<FinishedDialogue<'a>> {
    let Some(transcript) = asr.asr() else {
        return Err(invalid("finished dialogue needs an ASR observation"));
    };
    let coarse = dialogue::aligned_positions(track, asr, local)?;
    let refined = local
        .map(|local| dialogue::excerpt_reads(track, asr, edit, &coarse, local))
        .transpose()?
        .unwrap_or_default();
    Ok(FinishedDialogue {
        transcript,
        coarse,
        refined,
    })
}

pub(crate) fn excerpt_observations(
    track: &PreparedTrack,
    edit: &Path,
    asr: &Observation,
    local: Option<&dialogue::RecordedDialogue>,
) -> io::Result<GapInputs> {
    let finished = finished_dialogue(track, edit, asr, local)?;
    GapInputs::from_asr(
        track,
        finished.transcript,
        &finished.coarse,
        &finished.refined,
    )
}

pub struct AnalysisInputs<'a> {
    pub asr: &'a Observation,
    pub protected: &'a DisjointSpans<Source>,
    pub confirmed_clean: Option<&'a DisjointSpans<Source>>,
    pub local: Option<&'a dialogue::RecordedDialogue>,
}

pub struct PcmObservations {
    pub marker: Option<Observation>,
    pub envelope: Observation,
    pub audible: DisjointSpans<Source>,
}

pub fn observe_loaded_pcm(track: &PreparedTrack, work: &Work) -> io::Result<PcmObservations> {
    let snapshot = &track.snapshot;
    let binding = snapshot.source_binding();
    if work.work_id != binding.work_id().as_str()
        || work.analysis_config_for_track(binding.track_id().as_str())? != snapshot.config()
    {
        return Err(invalid("work settings do not match the analysis snapshot"));
    }
    let definition = work
        .tracks
        .iter()
        .find(|track| track.name == binding.track_id().as_str())
        .ok_or_else(|| invalid("work does not contain the snapshot track"))?;
    let audio = match &binding.voice().speaker {
        Some(speaker) => definition
            .voices
            .get(speaker.as_str())
            .ok_or_else(|| invalid("snapshot voice absent from work"))?,
        None => &definition.audio,
    };
    let (marker, envelope) = std::thread::scope(|scope| {
        let envelope = scope.spawn(|| observe_edit_envelope(snapshot, &audio.edit));
        (
            observe_marker(snapshot, work, audio.marker.as_deref()),
            envelope.join(),
        )
    });
    let marker = marker?;
    let (envelope, audible) = envelope.unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
    Ok(PcmObservations {
        marker: Some(marker),
        envelope,
        audible,
    })
}

pub(super) fn recovered_positions(reads: &[DialogueRead]) -> Vec<RecoveredDialoguePosition> {
    use super::source_frames as range;
    reads
        .iter()
        .filter_map(|read| {
            let recovery = read.marker_recovery.as_ref()?;
            Some(RecoveredDialoguePosition {
                dialogue_id: read.dialogue_id.clone(),
                kind: recovery.kind,
                lexical: range(recovery.recovered_lexical),
                retained: range(read.retained.unwrap_or(read.coarse)),
                missing: range(recovery.missing_lexical),
                original_coarse: recovery.original_coarse.map(range),
                original_asr_indices: recovery.original_asr_indices.clone(),
                emission_id: recovery.emission_id.clone(),
                alignment_id: recovery.alignment_id.clone(),
                mean_probability_x10000: recovery.mean_probability_x10000,
                supported_tokens: recovery.supported_tokens,
                total_tokens: recovery.total_tokens,
            })
        })
        .collect()
}

pub fn analyze_loaded_pcm(
    track: &PreparedTrack,
    pcm: &PcmObservations,
    inputs: AnalysisInputs<'_>,
    output: &Path,
) -> io::Result<ContentHash> {
    let PcmObservations {
        marker,
        envelope,
        audible,
    } = pcm;
    let marker = marker.as_ref();
    let AnalysisInputs {
        asr,
        protected,
        confirmed_clean,
        local,
    } = inputs;
    let Some(levels) = envelope.envelope() else {
        return Err(invalid("voice analysis needs an envelope observation"));
    };
    let Some(transcript) = asr.asr() else {
        return Err(invalid("voice analysis needs an ASR observation"));
    };
    let mut coarse = dialogue::aligned_positions(track, asr, local)?;
    let tail_pickups = local.and_then(|_| {
        dialogue::discover_tail_pickups(track, asr.id().as_str(), transcript, &coarse)
    });
    if let Some(discovery) = &tail_pickups {
        discovery.bind(track, &mut coarse);
    }
    let mut dialogue_extra = None;
    let refinement = local
        .map(|local| {
            dialogue::refine(
                dialogue::ObservationInputs {
                    track,
                    asr,
                    envelope,
                    marker,
                    audible,
                    protected,
                    coarse: &coarse,
                    recorded: local,
                },
                tail_pickups.as_ref(),
            )
        })
        .transpose()?;
    let gap_inputs = dialogue_gaps::Receipt::from_asr(
        track,
        transcript,
        &coarse,
        refinement
            .as_ref()
            .map_or(&[], |value| value.result.reads.as_slice()),
    )?;
    let candidate_geometry = se_boundaries::measure(
        track,
        &gap_inputs.readings,
        &coarse,
        transcript,
        audible,
        levels,
    )?;
    let mut reads = Vec::new();
    let alignments;
    let refined_protection;
    let (protected, gaps, refinements) = if let Some((local, refined)) = local.zip(refinement) {
        let hash = ContentHash::of(&refined.file);
        dialogue_extra = Some(refined.file);
        let result = refined.result;
        reads = result.reads;
        alignments = result.alignments;
        refined_protection = result.protected;
        let evidence = analysis::AnalysisRefinements {
            candidates: result.candidates,
            candidate_groups: result.candidate_groups,
            observations: std::iter::once(&local.emissions)
                .chain(&alignments)
                .collect(),
            recovered_dialogue_positions: recovered_positions(&reads),
            evidence_sha256: hash,
        };
        (&refined_protection, refined.gaps, Some(evidence))
    } else {
        (
            protected,
            direct_gaps(track, asr, envelope, audible, protected)?,
            None,
        )
    };
    let document = analysis::from_observations(
        track,
        analysis::AnalysisEvidence {
            asr,
            envelope,
            audible,
            protected,
            marker,
            geometry: candidate_geometry,
            lines: &coarse.lines(),
            gaps,
            refinements,
        },
    )?;
    let extra = confirmed_clean
        .map(|clean| {
            let evidence = acoustics::AcousticReceipt::from_recorded(
                &track.snapshot,
                levels,
                audible,
                protected,
                clean,
                (asr.id(), transcript),
                &document.input.candidates,
            )?;
            serde_json::to_vec(&evidence).or_invalid()
        })
        .transpose()?;
    let gaps = serde_json::to_vec(&gap_inputs).or_invalid()?;
    let coverage = line_coverage::measure(track, asr, &coarse, local, &reads)?;
    let coverage = serde_json::to_vec_pretty(&coverage).or_invalid()?;
    let sidecars = BTreeMap::from([
        (Acoustic, extra.as_deref()),
        (Dialogue, dialogue_extra.as_deref()),
        (DialogueGap, Some(gaps.as_slice())),
        (LineCoverage, Some(coverage.as_slice())),
    ]);
    let mut id = document.analysis_id;
    let mut receipt = AnalysisReceipt {
        snapshot_sha256: track.snapshot.identity().to_hex(),
        analysis_id: String::new(),
        acoustic_sha256: None,
        dialogue_sha256: None,
        dialogue_gap_sha256: None,
        line_coverage_sha256: None,
    };
    let mut files = vec![(ANALYSIS_FILE, document.bytes.as_slice())];
    for kind in AnalysisSidecar::ORDER {
        if let Some(bytes) = sidecars[&kind] {
            let hash = ContentHash::of(bytes);
            id = kind.identity(id, hash);
            *kind.recorded_mut(&mut receipt) = Some(hash.to_hex());
            files.push((kind.filename(), bytes));
        }
    }
    receipt.analysis_id = id.to_hex();
    let receipt_bytes = serde_json::to_vec_pretty(&receipt).or_invalid()?;
    files.push((RECEIPT_FILE, &receipt_bytes));
    publish_revision(output, id, &files)?;
    if let Some(discovery) = tail_pickups {
        publish_tail_pickups(output, id, discovery)?;
    }
    Ok(id)
}

fn publish_tail_pickups(
    output: &Path,
    id: ContentHash,
    discovery: dialogue::TailPickupDiscovery<'_>,
) -> io::Result<()> {
    #[derive(Serialize)]
    struct DiscoveryArtifact<'a> {
        analysis_id: String,
        #[serde(flatten)]
        discovery: dialogue::TailPickupDiscovery<'a>,
    }
    let bytes = serde_json::to_vec_pretty(&DiscoveryArtifact {
        analysis_id: id.to_hex(),
        discovery,
    })
    .or_invalid()?;
    let path = dialogue::tail_pickup_path(output, id);
    fs::create_dir_all(
        path.parent()
            .ok_or_else(|| invalid("tail pickup path has no parent directory"))?,
    )?;
    match publish_file(&path, |file| file.write_all(&bytes)) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && read(&path)? == bytes => {
            Ok(())
        }
        result => result,
    }
}

fn publish_revision(root: &Path, id: ContentHash, files: &[(&str, &[u8])]) -> io::Result<()> {
    fs::create_dir_all(root)?;
    let path = root.join(id.to_hex());
    match publish_directory(&path, |stage| {
        for (name, bytes) in files {
            fs::write(stage.join(name), bytes)?;
        }
        Ok(())
    }) {
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            for (name, bytes) in files {
                if read(&path.join(name))? != *bytes {
                    return Err(invalid(format!("published analysis differs: {name}")));
                }
            }
            Ok(())
        }
        result => result,
    }
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum AnalysisSidecar {
    Acoustic,
    Dialogue,
    DialogueGap,
    LineCoverage,
}

use AnalysisSidecar::{Acoustic, Dialogue, DialogueGap, LineCoverage};

impl AnalysisSidecar {
    const ORDER: [Self; 4] = [Acoustic, Dialogue, DialogueGap, LineCoverage];

    fn filename(self) -> &'static str {
        match self {
            Acoustic => acoustics::FILE,
            Dialogue => dialogue::FILE,
            DialogueGap => dialogue_gaps::FILE,
            LineCoverage => line_coverage::FILE,
        }
    }

    fn recorded_mut(self, receipt: &mut AnalysisReceipt) -> &mut Option<String> {
        match self {
            Acoustic => &mut receipt.acoustic_sha256,
            Dialogue => &mut receipt.dialogue_sha256,
            DialogueGap => &mut receipt.dialogue_gap_sha256,
            LineCoverage => &mut receipt.line_coverage_sha256,
        }
    }

    fn recorded(self, receipt: &AnalysisReceipt) -> Option<&str> {
        match self {
            Acoustic => receipt.acoustic_sha256.as_deref(),
            Dialogue => receipt.dialogue_sha256.as_deref(),
            DialogueGap => receipt.dialogue_gap_sha256.as_deref(),
            LineCoverage => receipt.line_coverage_sha256.as_deref(),
        }
    }

    fn identity(self, analysis: ContentHash, evidence: ContentHash) -> ContentHash {
        let domain: &[u8] = match self {
            Acoustic => b"otohane.analysis.v3.cal10\0",
            Dialogue => b"otohane.dialogue-analysis.v2\0",
            DialogueGap => b"otohane.dialogue-gap-analysis.v1\0",
            LineCoverage => b"otohane.line-coverage-analysis.v1\0",
        };
        super::identity::bound_hash(domain, &[analysis.as_bytes(), evidence.as_bytes()])
    }
}

pub(crate) struct SealedRevision {
    pub(crate) id: ContentHash,
    pub(crate) snapshot: ContentHash,
    pub(crate) bytes: Vec<u8>,
    sidecars: BTreeMap<AnalysisSidecar, (Vec<u8>, ContentHash)>,
}

impl SealedRevision {
    pub(crate) fn read(path: &Path, expected: Option<ContentHash>) -> io::Result<Self> {
        Self::load(path, expected, |file| {
            invalid(format!("解析の SHA-256 が一致しません: {file}"))
        })
    }

    fn load<E: From<io::Error>>(
        path: &Path,
        expected: Option<ContentHash>,
        stale: impl Fn(&str) -> E,
    ) -> Result<Self, E> {
        let receipt: AnalysisReceipt =
            serde_json::from_slice(&read(&path.join(RECEIPT_FILE))?).or_invalid()?;
        let snapshot = ContentHash::parse_hex(&receipt.snapshot_sha256).or_invalid()?;
        let recorded = ContentHash::parse_hex(&receipt.analysis_id).or_invalid()?;
        if expected.is_some_and(|expected| expected != recorded) {
            return Err(stale(RECEIPT_FILE));
        }
        let bytes = read(&path.join(ANALYSIS_FILE))?;
        let mut id = analysis::analysis_identity(snapshot, &bytes);
        let mut sidecars = BTreeMap::new();
        for kind in AnalysisSidecar::ORDER {
            if let Some(expected) = kind.recorded(&receipt) {
                let bytes = read(&path.join(kind.filename()))?;
                let hash = ContentHash::of(&bytes);
                if expected != hash.to_hex() {
                    return Err(stale(kind.filename()));
                }
                id = kind.identity(id, hash);
                sidecars.insert(kind, (bytes, hash));
            }
        }
        if id != recorded {
            return Err(stale(ANALYSIS_FILE));
        }
        Ok(Self {
            id,
            snapshot,
            bytes,
            sidecars,
        })
    }

    pub(crate) fn evidence(&self, kind: AnalysisSidecar) -> Option<&[u8]> {
        self.sidecars.get(&kind).map(|(bytes, _)| bytes.as_slice())
    }

    pub(crate) fn cue_candidates(&self) -> io::Result<Option<BTreeMap<String, Vec<i64>>>> {
        self.evidence(LineCoverage)
            .map(|bytes| {
                let document: line_coverage::Document =
                    serde_json::from_slice(bytes).or_invalid()?;
                Ok(document.cue_candidates)
            })
            .transpose()
    }

    pub(crate) fn gaps(&self, current: &InputSnapshot) -> io::Result<GapInputs> {
        let bytes = self
            .evidence(DialogueGap)
            .ok_or_else(|| invalid("解析に台詞の範囲がありません"))?;
        let gaps: GapInputs = serde_json::from_slice(bytes).or_invalid()?;
        gaps.clone().bind(current)?;
        Ok(gaps)
    }
}

#[derive(Debug)]
pub struct BoundCoverage {
    pub(super) document: line_coverage::Document,
    pub(super) sha256: ContentHash,
}

fn coverage_ranges(document: &line_coverage::Document, frame_count: i64) -> io::Result<()> {
    for row in &document.rows {
        let takes = row.takes.iter().filter_map(|take| take.source_frames);
        let ctc = row.ctc.iter().flat_map(|ctc| {
            [
                Some(ctc.window_source_frames),
                ctc.matched_source_frames,
                ctc.rejected_source_frames,
            ]
            .into_iter()
            .flatten()
        });
        if takes
            .chain(ctc)
            .any(|[start, end]| start < 0 || end <= start || end > frame_count)
        {
            return Err(invalid("line coverage range is outside the source"));
        }
    }
    Ok(())
}

fn bind_coverage(document: &line_coverage::Document, current: &InputSnapshot) -> io::Result<()> {
    let source = current
        .audio(AudioRole::Edit)
        .ok_or_else(|| invalid("line coverage needs the edit audio identity"))?;
    if document.schema != line_coverage::SCHEMA
        || document.snapshot_sha256 != current.identity().to_hex()
        || document.script_sha256 != current.script().to_hex()
        || document.source_sha256 != source.sha256().to_hex()
        || document.sample_rate != u64::from(source.clock().rate().hz())
    {
        return Err(invalid("line coverage does not match the analysis inputs"));
    }
    coverage_ranges(document, source.media().frames())
}

pub(super) struct LoadedAnalysis {
    pub(super) peaks: Option<Vec<otohane_render::cutcheck::ctc_boundary::Peak>>,
    pub(super) analysis_id: ContentHash,
    pub(super) analysis: AnalysisArtifact,
    pub(super) acoustics: Option<acoustics::LoadedAcoustics>,
    pub(super) dialogue_gaps: Option<dialogue_gaps::Checked>,
    pub(super) coverage: Option<BoundCoverage>,
}

impl LoadedAnalysis {
    pub(super) fn dialogue_evidence(
        &self,
        ir: &TimelineIr,
    ) -> io::Result<Option<DialogueEvidence<'_>>> {
        self.dialogue_gaps
            .as_ref()
            .map(|gaps| gaps.evidence(ir))
            .transpose()
    }

    pub(super) fn cue_candidates(&self) -> Option<&BTreeMap<String, Vec<i64>>> {
        self.coverage.as_ref().map(|c| &c.document.cue_candidates)
    }
}

pub(super) fn load_analysis(
    root: &Path,
    current: &InputSnapshot,
    expected: ContentHash,
) -> Result<LoadedAnalysis, VoicePassError> {
    let stale = || VoicePassError::Workflow(WorkflowError::StaleSnapshot);
    let sealed = SealedRevision::load(&root.join(expected.to_hex()), Some(expected), |_| stale())?;
    if sealed.snapshot != current.identity() {
        return Err(stale());
    }
    let acoustics = sealed
        .evidence(Acoustic)
        .map(|bytes| -> Result<_, VoicePassError> {
            let recorded: acoustics::AcousticReceipt =
                serde_json::from_slice(bytes).or_invalid()?;
            recorded.bind(current)
        })
        .transpose()?;
    let dialogue_gaps = sealed
        .evidence(DialogueGap)
        .map(|bytes| -> io::Result<_> {
            let gaps: GapInputs = serde_json::from_slice(bytes).or_invalid()?;
            gaps.bind(current)
        })
        .transpose()?;
    let coverage = sealed
        .sidecars
        .get(&LineCoverage)
        .map(|(bytes, sha256)| -> io::Result<_> {
            let document: line_coverage::Document = serde_json::from_slice(bytes).or_invalid()?;
            bind_coverage(&document, current)?;
            Ok(BoundCoverage {
                document,
                sha256: *sha256,
            })
        })
        .transpose()?;
    #[derive(serde::Deserialize)]
    struct Peaks {
        ctc_peaks: Option<Vec<otohane_render::cutcheck::ctc_boundary::Peak>>,
    }
    let peaks = sealed
        .evidence(Dialogue)
        .map(serde_json::from_slice::<Peaks>)
        .transpose()
        .or_invalid()?
        .and_then(|p| p.ctc_peaks);
    let analysis = analysis::decode(sealed.bytes, current)?;
    Ok(LoadedAnalysis {
        peaks,
        analysis_id: expected,
        analysis,
        acoustics,
        dialogue_gaps,
        coverage,
    })
}

fn direct_gaps(
    track: &PreparedTrack,
    asr: &Observation,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
) -> io::Result<otohane_plan::gap_discovery::GapDiscovery> {
    use otohane_plan::gap_discovery::{build, GapOptions};
    build(
        &track.snapshot,
        asr,
        envelope,
        audible,
        protected,
        GapOptions {
            long_wait_s: Some(track.project.analysis.long_wait_s),
            ..Default::default()
        },
    )
    .map_err(invalid)
}
#[cfg(test)]
mod direct_gap_tests {
    use super::super::test_support::plan_fixture;
    use super::*;
    use otohane_foundation::config::ProjectConfig;
    use otohane_io::script::{Line, LineKind, Script};
    use otohane_plan::{
        bundle::{Channels, MediaId},
        interval::SourceRange,
        observation::{
            AcousticEnvelope, AsrPositionEvidence, AsrSegment, AsrTranscript, ChannelEnvelope,
            EnvelopeWindow, MethodIdentity, MethodIdentityInput, ObservationInput,
            ObservationOrigin, ObservationState, ObservationSubject, ObservationValue,
        },
        snapshot::{InputSnapshot, InputSnapshotInput, VersionedContent},
        time::{Clock, SampleRate},
    };
    use std::sync::Arc;

    #[test]
    fn independent_gap_evidence_respects_project_long_wait_s() {
        let rate = SampleRate::new(48_000).expect("rate");
        let clock = Clock::new(7, rate).expect("clock");
        let total_frames = 480_000;
        let hash = |c: char| ContentHash::parse_hex(&c.to_string().repeat(64)).expect("hash");
        let binding = plan_fixture::binding(
            "SYNTHETIC",
            "Tr1",
            "raw-Tr1",
            hash('a'),
            clock,
            total_frames,
        );
        let snapshot = InputSnapshot::new(InputSnapshotInput {
            identity: hash('1'),
            config: hash('b'),
            script: hash('c'),
            profile: VersionedContent::new("profile".into(), "1".into(), hash('d')).unwrap(),
            ..plan_fixture::bound_input(binding, Channels::Mono, None)
        })
        .unwrap();
        let extent = snapshot.bundle().extent();
        let range = |a, b| SourceRange::from_values(clock, a, b).unwrap();
        let spans = |items: &[(i64, i64)]| plan_fixture::spans(clock, items);
        let asr_value = ObservationValue::Asr(AsrTranscript {
            unplaced_ranges: None,
            coverage: spans(&[(0, total_frames)]),
            segments: vec![
                AsrSegment {
                    text: "a".into(),
                    range: range(0, 48_000),
                    position: AsrPositionEvidence::ProviderVerified,
                },
                AsrSegment {
                    text: "b".into(),
                    range: range(216_000, 264_000),
                    position: AsrPositionEvidence::ProviderVerified,
                },
            ],
            unaligned: vec![],
        });
        let audible = spans(&[(0, 48_000), (216_000, 264_000)]);
        let protected = spans(&[]);
        let env_value = ObservationValue::Envelope(AcousticEnvelope {
            windows: (0..total_frames)
                .step_by(480)
                .map(|start| {
                    let r = range(start, start + 480);
                    let rms = if audible.intersects(r).expect("intersects") {
                        0.1
                    } else {
                        0.0
                    };
                    EnvelopeWindow {
                        range: r,
                        channels: vec![ChannelEnvelope { rms, peak: rms }],
                    }
                })
                .collect(),
        });
        let make_obs = |id: &str, value: ObservationValue, params: BTreeMap<String, String>| {
            let method = MethodIdentity::new(MethodIdentityInput {
                implementation: VersionedContent::contract(id, "1").expect("impl"),
                runtime: VersionedContent::contract("test", "1").expect("runtime"),
                parameters: params,
                parameters_hash: hash('e'),
                models: BTreeMap::new(),
                provider: "test".into(),
            })
            .expect("method");
            Observation::new(
                ObservationInput {
                    acquisition: Some(otohane_plan::observation::ObservationAcquisition {
                        method,
                        origin: ObservationOrigin::Live,
                        provenance: None,
                    }),
                    id: id.into(),
                    snapshot_id: snapshot.identity(),
                    subject: ObservationSubject {
                        role: AudioRole::Edit,
                        media_id: Some(MediaId::new("raw-Tr1").expect("id")),
                        range: extent,
                    },
                    state: ObservationState::Observed(value),
                },
                &snapshot,
            )
            .expect("observation")
        };
        let asr = make_obs("asr", asr_value, BTreeMap::new());
        let envelope = make_obs(
            "env",
            env_value,
            BTreeMap::from([
                ("window_samples".into(), "480".into()),
                ("hop_samples".into(), "480".into()),
            ]),
        );

        let build_with_wait = |long_wait_s: f64| {
            let mut project = ProjectConfig::default();
            project.analysis.long_wait_s = long_wait_s;
            let track = PreparedTrack {
                project: Arc::new(project),
                edit_audio: Default::default(),
                snapshot: snapshot.clone(),
                script: Script {
                    compiled: None,
                    readings: Default::default(),
                    events: Default::default(),
                    sha256: snapshot.script().to_hex(),
                    lines: vec![Line {
                        id: "line-1".into(),
                        line_number: 1,
                        kind: LineKind::Dialogue("声".into()),
                    }],
                },
                processed_sync: None,
                labels: None,
                continuous_se_onset: Default::default(),
                se_gain_adjustments: Default::default(),
                se_label_gain_adjustments: Default::default(),
                se_pan_adjustments: Default::default(),
                build_settings_sha256: hash('9'),
                config_file_sha256: hash('0'),
            };
            direct_gaps(&track, &asr, &envelope, &audible, &protected).unwrap()
        };
        let default_wait = build_with_wait(5.0);
        assert!(
            default_wait.candidates.is_empty(),
            "3.5 s gap must not be flagged when long_wait_s = 5.0"
        );

        let short_wait = build_with_wait(3.0);
        assert!(
            !short_wait.candidates.is_empty(),
            "3.5 s gap must be flagged when long_wait_s = 3.0"
        );
    }
}
