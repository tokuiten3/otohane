use crate::commands::util::{ensure, InvalidResultExt};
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
use otohane_perception::observation::dialogue::{DialogueRead, MarkerRecoveryKind};
use otohane_plan::{
    gap_discovery::IndependentGapEvidence,
    interval::DisjointSpans,
    observation::{Observation, ObservationState, ObservationValue},
    snapshot::{AudioRole, ContentHash, InputSnapshot},
    time::Source,
};

use super::{
    acoustics, dialogue, dialogue_gaps, digest, invalid, line_coverage, read, se_boundaries,
    GapInputs, VoicePassError,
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

pub(super) struct FinishedDialogueEvidence {
    pub(super) coarse: dialogue::CoarseAlignment,
    pub(super) refined: Vec<otohane_perception::observation::dialogue::DialogueRead>,
    pub(super) gaps: GapInputs,
    pub(super) local_available: bool,
}

pub(super) fn finished_dialogue_evidence(
    track: &PreparedTrack,
    edit: &Path,
    asr: &Observation,
    local: Option<&dialogue::RecordedDialogue>,
) -> io::Result<FinishedDialogueEvidence> {
    let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
        return Err(invalid("finished dialogue needs an ASR observation"));
    };
    let coarse = dialogue::aligned_positions(track, asr, local)?;
    let refined = local
        .map(|local| dialogue::excerpt_reads(track, asr, edit, &coarse, local))
        .transpose()?
        .unwrap_or_default();
    let gaps = GapInputs::from_asr(
        &track.snapshot,
        transcript,
        &coarse.positions,
        &refined,
        &track.project,
    )?;
    Ok(FinishedDialogueEvidence {
        coarse,
        refined,
        gaps,
        local_available: local.is_some(),
    })
}

pub(crate) fn excerpt_observations(
    track: &PreparedTrack,
    edit: &Path,
    asr: &Observation,
    local: Option<&dialogue::RecordedDialogue>,
) -> io::Result<GapInputs> {
    Ok(finished_dialogue_evidence(track, edit, asr, local)?.gaps)
}

pub struct AnalysisInputs<'a> {
    pub asr: &'a Observation,
    pub protected: &'a DisjointSpans<Source>,
    pub confirmed_clean: Option<&'a DisjointSpans<Source>>,
    pub local: Option<&'a dialogue::RecordedDialogue>,
    pub additional: &'a [IndependentGapEvidence],
}

pub fn analyze_measured_pcm(
    track: &PreparedTrack,
    work_root: &Path,
    inputs: AnalysisInputs<'_>,
    output: &Path,
) -> io::Result<ContentHash> {
    let work = Work::load(work_root)?;
    let pcm = observe_loaded_pcm(track, &work)?;
    analyze_loaded_pcm(track, pcm, inputs, output)
}

pub(crate) struct PcmObservations {
    marker: Observation,
    envelope: Observation,
    audible: DisjointSpans<Source>,
}

pub(crate) fn observe_loaded_pcm(
    track: &PreparedTrack,
    work: &Work,
) -> io::Result<PcmObservations> {
    let snapshot = &track.snapshot;
    let binding = snapshot.source_binding();
    if work.config_sha256 != snapshot.config().to_hex()
        || work.work_id != binding.work_id().as_str()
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
        marker,
        envelope,
        audible,
    })
}

pub(crate) fn analyze_loaded_pcm(
    track: &PreparedTrack,
    pcm: PcmObservations,
    inputs: AnalysisInputs<'_>,
    output: &Path,
) -> io::Result<ContentHash> {
    publish_analysis(
        track,
        &pcm.envelope,
        &pcm.audible,
        Some(&pcm.marker),
        inputs,
        output,
    )
}

pub fn analyze_recorded(
    track: &PreparedTrack,
    asr: &Observation,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
    confirmed_clean: Option<&DisjointSpans<Source>>,
    output: &Path,
) -> io::Result<ContentHash> {
    let ObservationState::Observed(ObservationValue::Envelope(levels)) = envelope.state() else {
        return Err(invalid(
            "recorded voice analysis needs an envelope observation",
        ));
    };
    let clock = track.snapshot.bundle().clock();
    ensure!(
        audible.clock() == clock,
        "audible spans use a different source clock"
    );
    let covered = audible.spans();
    for window in &levels.windows {
        if window
            .channels
            .iter()
            .any(|channel| channel.peak > 0.0 || channel.rms > 0.0)
        {
            let index =
                covered.partition_point(|span| span.end().value() <= window.range.start().value());
            if !covered.get(index).is_some_and(|span| {
                span.start().value() <= window.range.start().value()
                    && window.range.end().value() <= span.end().value()
            }) {
                return Err(invalid(
                    "audible spans omit signal measured in the recorded envelope",
                ));
            }
        }
    }
    publish_analysis(
        track,
        envelope,
        audible,
        None,
        AnalysisInputs {
            asr,
            protected,
            confirmed_clean,
            local: None,
            additional: &[],
        },
        output,
    )
}

pub(super) fn recovered_positions(reads: &[DialogueRead]) -> Vec<RecoveredDialoguePosition> {
    use super::source_frames as range;
    reads
        .iter()
        .filter_map(|read| {
            let recovery = read.marker_recovery.as_ref()?;
            Some(RecoveredDialoguePosition {
                dialogue_id: read.dialogue_id.clone(),
                kind: match recovery.kind {
                    MarkerRecoveryKind::Prefix => "prefix".into(),
                    MarkerRecoveryKind::EntireReading => "entire_reading".into(),
                },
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

fn publish_analysis(
    track: &PreparedTrack,
    envelope: &Observation,
    audible: &DisjointSpans<Source>,
    marker: Option<&Observation>,
    inputs: AnalysisInputs<'_>,
    output: &Path,
) -> io::Result<ContentHash> {
    let AnalysisInputs {
        asr,
        protected,
        confirmed_clean,
        local,
        additional,
    } = inputs;
    let ObservationState::Observed(ObservationValue::Envelope(levels)) = envelope.state() else {
        return Err(invalid("voice analysis needs an envelope observation"));
    };
    let ObservationState::Observed(ObservationValue::Asr(transcript)) = asr.state() else {
        return Err(invalid("voice analysis needs an ASR observation"));
    };
    let mut coarse = dialogue::aligned_positions(track, asr, local)?;
    let tail_pickups = local.and_then(|_| {
        dialogue::discover_tail_pickups(track, asr.id().as_str(), transcript, &coarse)
    });
    if let Some(discovery) = &tail_pickups {
        discovery.bind(track, transcript, &mut coarse);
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
                additional,
                tail_pickups.as_ref(),
                &track.project,
            )
        })
        .transpose()?;
    let gap_inputs = dialogue_gaps::Receipt::from_asr(
        &track.snapshot,
        transcript,
        &coarse.positions,
        refinement
            .as_ref()
            .map_or(&[], |value| value.result.reads.as_slice()),
        &track.project,
    )?;
    let candidate_geometry = se_boundaries::measure(
        track,
        &gap_inputs.readings,
        &coarse.positions,
        transcript,
        audible,
        levels,
    )?;
    let mut reads = Vec::new();
    let alignments;
    let refined_protection;
    let (protected, evidence) = if let Some((local, refined)) = local.zip(refinement) {
        let hash = digest(&refined.file)?;
        dialogue_extra = Some(refined.file);
        let result = refined.result;
        reads = result.reads;
        alignments = result.alignments;
        refined_protection = result.protected;
        let evidence = analysis::AnalysisRefinements {
            gaps: refined.gaps,
            candidates: result.candidates,
            candidate_groups: result.candidate_groups,
            observations: std::iter::once(&local.emissions)
                .chain(&alignments)
                .collect(),
            recovered_dialogue_positions: recovered_positions(&reads),
            evidence_sha256: hash,
        };
        (
            &refined_protection,
            analysis::GapEvidence::Refined(Box::new(evidence)),
        )
    } else {
        (protected, analysis::GapEvidence::Independent(additional))
    };
    let document = analysis::from_observations(
        track,
        asr,
        envelope,
        audible,
        protected,
        marker,
        candidate_geometry,
        &coarse.lines,
        evidence,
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
            let hash = digest(bytes)?;
            id = kind.identity(id, hash)?;
            *kind.recorded_mut(&mut receipt) = Some(hash.to_hex());
            files.push((kind.filename(), bytes));
        }
    }
    receipt.analysis_id = id.to_hex();
    let receipt_bytes = serde_json::to_vec_pretty(&receipt).or_invalid()?;
    files.push((RECEIPT_FILE, &receipt_bytes));
    publish_revision(output, id, &files)?;
    if let Some(discovery) = tail_pickups {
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
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists && read(&path)? == bytes => {
            }
            Err(error) => return Err(error),
        }
    }
    Ok(id)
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

    fn read<E: From<io::Error>>(
        self,
        directory: &Path,
        expected: &str,
        mismatch: impl FnOnce(&str) -> E,
    ) -> Result<(Vec<u8>, ContentHash), E> {
        let file = self.filename();
        let bytes = read(&directory.join(file))?;
        let hash = digest(&bytes)?;
        if expected != hash.to_hex() {
            return Err(mismatch(file));
        }
        Ok((bytes, hash))
    }

    fn recorded(self, receipt: &AnalysisReceipt) -> Option<&str> {
        match self {
            Acoustic => receipt.acoustic_sha256.as_deref(),
            Dialogue => receipt.dialogue_sha256.as_deref(),
            DialogueGap => receipt.dialogue_gap_sha256.as_deref(),
            LineCoverage => receipt.line_coverage_sha256.as_deref(),
        }
    }

    fn identity(self, analysis: ContentHash, evidence: ContentHash) -> io::Result<ContentHash> {
        let domain: &[u8] = match self {
            Acoustic => b"otohane.analysis.v3.cal10\0",
            Dialogue => b"otohane.dialogue-analysis.v2\0",
            DialogueGap => b"otohane.dialogue-gap-analysis.v1\0",
            LineCoverage => b"otohane.line-coverage-analysis.v1\0",
        };
        Ok(super::identity::bound_hash(
            domain,
            &[analysis.as_bytes(), evidence.as_bytes()],
        ))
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
        let mut id = analysis::analysis_identity(snapshot, &bytes)?;
        let mut sidecars = BTreeMap::new();
        for kind in AnalysisSidecar::ORDER {
            if let Some(expected) = kind.recorded(&receipt) {
                let evidence = kind.read(path, expected, &stale)?;
                id = kind.identity(id, evidence.1)?;
                sidecars.insert(kind, evidence);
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
    pub(super) work_id: String,
    pub(super) track_id: String,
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
    if document.schema != "otohane.line-coverage.v1"
        || document.snapshot_sha256 != current.identity().to_hex()
        || document.script_sha256 != current.script().to_hex()
        || document.source_sha256 != source.sha256().to_hex()
        || document.sample_rate != u64::from(source.clock().rate().hz())
    {
        return Err(invalid("line coverage does not match the analysis inputs"));
    }
    coverage_ranges(document, source.media().frames())
}

#[derive(Deserialize)]
struct IntakeScope {
    schema: String,
    work_id: String,
    track_id: String,
    source: IntakeSource,
    provenance: IntakeProvenance,
}

#[derive(Deserialize)]
struct IntakeSource {
    sha256: String,
    sample_rate: u32,
    frame_count: i64,
}

#[derive(Deserialize)]
struct IntakeProvenance {
    script_revision: String,
}

pub fn load_intake_coverage(
    root: &Path,
    analysis_id: ContentHash,
    work_id: &str,
    track_id: &str,
    source_sha: ContentHash,
) -> io::Result<BoundCoverage> {
    let sealed = SealedRevision::read(&root.join(analysis_id.to_hex()), Some(analysis_id))?;
    let analysis_bytes = &sealed.bytes;
    let scope: IntakeScope = serde_json::from_slice(analysis_bytes).or_invalid()?;
    if scope.schema != otohane_plan::decisions::ANALYSIS_SCHEMA {
        return Err(invalid(
            "unsupported intake analysis schema; run analyze --intake again",
        ));
    }
    if scope.work_id != work_id || scope.track_id != track_id {
        return Err(invalid(
            "intake analysis belongs to a different work or track",
        ));
    }
    let source = ContentHash::parse_hex(&scope.source.sha256).or_invalid()?;
    ensure!(
        source == source_sha,
        "intake analysis was recorded from a different edit file"
    );
    let (coverage_bytes, actual) = sealed
        .sidecars
        .get(&LineCoverage)
        .ok_or_else(|| invalid("intake analysis has no line coverage"))?;
    let document: line_coverage::Document = serde_json::from_slice(coverage_bytes).or_invalid()?;
    if document.schema != "otohane.line-coverage.v1"
        || document.snapshot_sha256 != sealed.snapshot.to_hex()
        || document.source_sha256 != source_sha.to_hex()
        || document.script_sha256 != scope.provenance.script_revision
        || document.sample_rate != u64::from(scope.source.sample_rate)
    {
        return Err(invalid("intake coverage does not match its analysis"));
    }
    coverage_ranges(&document, scope.source.frame_count)?;
    Ok(BoundCoverage {
        document,
        sha256: *actual,
        work_id: work_id.to_owned(),
        track_id: track_id.to_owned(),
    })
}

pub(super) struct LoadedAnalysis {
    pub(super) peaks: Option<Vec<otohane_render::cutcheck::ctc_boundary::Peak>>,
    pub(super) analysis_id: ContentHash,
    pub(super) analysis: AnalysisArtifact,
    pub(super) acoustics: Option<acoustics::LoadedAcoustics>,
    pub(super) dialogue_gaps: Option<dialogue_gaps::Checked>,
    pub(super) coverage: Option<BoundCoverage>,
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
                work_id: current.source_binding().work_id().as_str().to_owned(),
                track_id: current.source_binding().track_id().as_str().to_owned(),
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
