use super::{checks, digest, edit, script_match, script_review, VoicePassOptions};
use crate::util::invalid;
use otohane_foundation::config::ProjectConfig;
use otohane_io::{
    timeline_v3::{Lane, Timeline},
    work::{PreparedTrack, Work},
};
use otohane_plan::{
    edit_v3::ReadyEditLedgerV3,
    interval::SourceRange,
    se::GainDb,
    snapshot::ContentHash,
    timeline::{
        ClipRequest, FadeLaw, GapPurpose, ItemRequest, SeamRequest, SilentGap, TimelineIr,
        TransitionRequest,
    },
};
use otohane_render::{
    soundcraft::native::render::ProjectionRender,
    voice_build::{measure_published, VoiceQcInputs},
};
use serde_json::{json, Value};
use std::{collections::BTreeMap, io, path::Path, sync::Arc};

pub(crate) struct LaneEvidence {
    pub archive_root: PathBuf,
    pub map: PathBuf,
    pub map_hash: ContentHash,
    pub script_hash: String,
    pub decisions: ContentHash,
    pub heard: Option<PathBuf>,
    pub heard_hash: Option<String>,
    pub ledger: ReadyEditLedgerV3,
    pub ir: TimelineIr,
}

fn placed_ir(
    lane: &Lane,
    timeline: &Timeline,
    evidence: &LaneEvidence,
    gain: GainDb,
) -> io::Result<TimelineIr> {
    let length = timeline.program_frames;
    let ir = &evidence.ir;
    let mut items = Vec::new();
    let mut seams = Vec::new();
    let mut cursor = 0;
    for (index, clip) in lane.clips.iter().enumerate() {
        let body = ir
            .items()
            .iter()
            .filter_map(|i| i.voice())
            .find(|c| {
                c.source().start().value() <= clip.source[0]
                    && clip.source[1] <= c.source().end().value()
            })
            .ok_or_else(|| invalid("placed clip is outside retained audio"))?;
        if cursor < clip.program[0] {
            let end = clip.program[0];
            let mut ranges: Vec<_> = timeline
                .lanes
                .values()
                .filter(|other| other.source != lane.source)
                .flat_map(|l| {
                    l.clips
                        .iter()
                        .map(|c| c.program)
                        .chain(l.crossfades.values().map(|f| f.program))
                })
                .map(|[a, b]| ([cursor.max(a), end.min(b)], GapPurpose::InactiveSpeaker))
                .chain(
                    timeline
                        .spacing_blocks
                        .iter()
                        .filter_map(|id| timeline.blocks.get(id).copied())
                        .map(|[a, b]| ([cursor.max(a), end.min(b)], GapPurpose::SeSpacing)),
                )
                .filter(|(r, _)| r[0] < r[1])
                .collect();
            ranges.sort_unstable_by_key(|(r, p)| {
                (r[0], usize::from(*p == GapPurpose::InactiveSpeaker))
            });
            let mut gap = |n, purpose| -> io::Result<()> {
                if n > 0 {
                    items.push(ItemRequest::Silence(
                        SilentGap::new(n, purpose, &clip.block_id).map_err(invalid)?,
                    ));
                }
                Ok(())
            };
            let mut ranges = ranges.into_iter().peekable();
            while let Some(([a, mut b], purpose)) = ranges.next() {
                if b <= cursor {
                    continue;
                }
                let start = a.max(cursor);
                while let Some(([_, next_end], _)) =
                    ranges.next_if(|([next_start, _], p)| *p == purpose && *next_start <= b)
                {
                    b = b.max(next_end);
                }
                gap(start - cursor, GapPurpose::DeclaredPause)?;
                gap(b - start, purpose)?;
                cursor = cursor.max(b);
            }
            gap(end - cursor, GapPurpose::DeclaredPause)?;
        }
        if let Some(f) = lane.crossfades.get(&index) {
            if !evidence.ledger.ledger().seam_crossfades().iter().any(|s| {
                s.left_segment.as_str() == clip.segment
                    && s.right_segment.as_str() == lane.clips[index + 1].segment
            }) {
                seams.push(SeamRequest::new(
                    items.len(),
                    TransitionRequest::Crossfade {
                        before: clip.program[1] - f.program[0],
                        after: f.program[1] - clip.program[1],
                        law: FadeLaw::EqualPower,
                    },
                ));
            }
        } else if let Some(next) = lane.clips.get(index + 1) {
            if clip.program[1] == next.program[0] && (clip.fade_out > 0 || next.fade_in > 0) {
                seams.push(SeamRequest::new(
                    items.len(),
                    TransitionRequest::Ramps {
                        left_out: clip.fade_out,
                        right_in: next.fade_in,
                        law: FadeLaw::Linear,
                    },
                ));
            }
        }
        let range = SourceRange::from_values(body.source().clock(), clip.source[0], clip.source[1])
            .map_err(invalid)?;
        items.push(ItemRequest::Voice(
            ClipRequest::new(
                format!("{}-{index}", clip.utterance_id),
                Arc::new(body.material().clone()),
                range,
                gain,
            )
            .map_err(invalid)?,
        ));
        cursor = clip.program[1];
    }
    if cursor < length {
        items.push(ItemRequest::Silence(
            SilentGap::new(length - cursor, GapPurpose::Tail, "program end").map_err(invalid)?,
        ));
    }
    TimelineIr::new(ir.clock(), items, seams, vec![])
        .and_then(|ir| ir.with_seam_crossfades(evidence.ledger.ledger().crossfade_overrides()))
        .map_err(invalid)
}

fn review_finding(
    speaker: &str,
    id: &str,
    reason: &str,
    scope: Value,
    pcm: &str,
    observation: &str,
    answers: &[otohane_plan::edit_v3::AcceptedFindingV3],
) -> io::Result<(String, String, Value, bool)> {
    let mut detail =
        json!({"id":id,"speaker":speaker,"reason":reason,"blocks":scope,"target_pcm":pcm});
    let fingerprint = digest(&serde_json::to_vec(&(&detail, observation))?)?.to_hex();
    let registry = vec![otohane_plan::decisions::FindingInput {
        id: id.into(),
        fingerprint: fingerprint.clone(),
        severity: otohane_plan::decisions::Severity::Review,
    }];
    let matching = answers
        .iter()
        .filter(|a| a.finding_id.as_str() == id && a.fingerprint == fingerprint);
    let (accepted, receipts) = super::acceptance::evaluate_findings(registry, matching)
        .map_err(|e| invalid(format!("{e:?}")))?;
    detail["fingerprint"] = json!(fingerprint);
    detail["acceptance"] = json!(receipts.first());
    Ok((id.into(), fingerprint, detail, accepted.contains(id)))
}

pub(crate) struct LaneQa<'a> {
    pub track: &'a PreparedTrack,
    pub work: &'a Work,
    pub speaker: &'a str,
    pub timeline: &'a Timeline,
    pub evidence: &'a LaneEvidence,
    pub gain: GainDb,
    pub render: &'a ProjectionRender,
    pub root: &'a Path,
    pub options: &'a VoicePassOptions<'a>,
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub(crate) struct LaneMeasurement {
    speaker: String,
    map_sha256: String,
    heard_sha256: Option<String>,
    script_match_input_sha256: Option<String>,
    utterances: BTreeMap<String, Value>,
    pub(super) script_short_duplicate:
        Option<Vec<otohane_render::cutcheck::script_review::short_duplicate::ShortDuplicate>>,
    omitted_lines: Vec<otohane_plan::edit_v3::OmittedLineV3>,
    stem_sha256: String,
    stem_pcm_sha256: String,
    timeline_sha256: String,
    reviews: Vec<Value>,
    pub(super) checks: BTreeMap<String, checks::CheckReceipt>,
}

pub(crate) fn measure(
    input: LaneQa<'_>,
    project_config: &ProjectConfig,
) -> io::Result<(LaneMeasurement, Vec<OutcomeReason>)> {
    let LaneQa {
        track,
        work,
        speaker,
        timeline,
        evidence,
        gain,
        render,
        root,
        options,
    } = input;
    let lane = &timeline.lanes[speaker];
    let ir = placed_ir(lane, timeline, evidence, gain)?;
    let archive = super::analysis::load_analysis(
        &evidence.archive_root,
        &track.snapshot,
        ContentHash::parse_hex(&lane.analysis_id).map_err(invalid)?,
    )
    .map_err(invalid)?;
    let takes =
        script_match::script_match_takes(options, track, &evidence.ledger, &archive.analysis)?;
    let pairs = archive
        .dialogue_gaps
        .as_ref()
        .map(|g| g.pairs(&ir))
        .transpose()?;
    let dialogue = archive
        .dialogue_gaps
        .as_ref()
        .zip(pairs.as_ref())
        .map(|(g, p)| g.evidence(p));
    let script =
        script_match::script_match_inputs(options, &track.script, &takes, &archive.analysis);
    let stem = &render.wavs[&format!("voice_{speaker}")];
    let wav = |key: &str| ContentHash::parse_hex(&render.wavs[key].wav_sha256).map_err(invalid);
    let sha = ContentHash::parse_hex(&render.ir_sha256).map_err(invalid)?;
    let qc = measure_published(
        &track.snapshot,
        &ir,
        sha,
        work,
        (&root.join("mix.wav"), wav("mix")?),
        (
            &root.join(&stem.filename),
            wav(&format!("voice_{speaker}"))?,
        ),
        script,
        VoiceQcInputs {
            ledger: Some(evidence.ledger.ledger()),
            dialogue: dialogue.as_ref(),
        },
    )?;
    let spans = edit::ledger_spans(evidence.ledger.ledger())
        .ok_or_else(|| invalid("unresolved speaker ledger"))?;
    let reviews = script_review::measure(
        &track.script,
        &archive.analysis,
        &ir,
        qc.cutcheck.context().target(),
        &spans,
        project_config,
    )?;
    let boundary = otohane_render::cutcheck::ctc_boundary::measure(
        qc.cutcheck.context().target(),
        archive.analysis_id,
        track.snapshot.bundle().extent(),
        ir.items()
            .iter()
            .map(|item| item.voice().map(|clip| clip.source())),
        archive.peaks.as_deref(),
    )
    .map_err(invalid)?;
    let mut checks = checks::check_receipts(&qc, &reviews, &[boundary])?;
    let mut issues = Vec::new();
    let mut reviews = Vec::new();
    let mut review =
        |id: &str, reason: &str, scope: Value, observation: &str| -> io::Result<(String, String)> {
            let (id, fingerprint, detail, _) = review_finding(
                speaker,
                id,
                reason,
                scope,
                &stem.pcm_sha256,
                observation,
                &[],
            )?;
            reviews.push(detail);
            Ok((id, fingerprint))
        };
    let seams: BTreeMap<_, _> = ir
        .seams()
        .iter()
        .map(|seam| {
            let index = seam.boundary_index;
            (format!("seam:{index}"), (index, seam.at.value()))
        })
        .collect();
    for (id, check) in &mut checks {
        let point = seams.get(&check.target).map(|&(index, frame)| {
            check.target = format!("seam-{speaker}-{:03}", index + 1);
            frame
        });
        if check.required && check.state == "unmeasured" {
            issues.push(OutcomeReason::Stop(format!(
                "{speaker}/{id}: {}",
                check.reason.as_deref().unwrap_or("unmeasured")
            )));
        }
        for f in &mut check.findings {
            if f.severity == "review" {
                let utterance = if check.check_id == checks::SCRIPT_MATCH_CHECK {
                    f.id.rsplit_once(".line-")
                        .and_then(|(_, n)| n.parse::<usize>().ok())
                        .and_then(|n| track.script.lines.iter().find(|l| l.line_number == n))
                        .map(|l| l.id.as_str())
                } else {
                    check
                        .value
                        .as_ref()
                        .and_then(Value::as_array)
                        .into_iter()
                        .flatten()
                        .find(|row| {
                            row["id"]
                                .as_str()
                                .is_some_and(|id| f.id == format!("{}.{id}", check.check_id))
                        })
                        .and_then(|row| row["dialogue"]["id"].as_str())
                };
                let blocks = lane
                    .clips
                    .iter()
                    .filter(|c| utterance.is_none_or(|id| c.utterance_id == id))
                    .filter(|c| point.is_none_or(|p| c.program[0] <= p && p <= c.program[1]))
                    .map(|c| json!({"block_id":c.block_id,"program_range":c.program}))
                    .collect::<Vec<_>>();
                let qualified = qualify_finding_id(speaker, &f.id);
                (f.id, f.fingerprint) =
                    review(&qualified, &f.reason, json!(blocks), &f.fingerprint)?;
                issues.push(OutcomeReason::Review(f.id.clone()));
            } else if matches!(f.severity.as_str(), "stop" | "unmeasured") {
                issues.push(OutcomeReason::Stop(format!(
                    "{speaker}/{}: {}",
                    f.id, f.reason
                )));
            }
        }
    }
    let mut repeats = None;
    let mut short_findings = Vec::new();
    if let otohane_plan::measurement::MeasurementState::Measured(m) = qc.cutcheck_script.state() {
        let chars: Vec<_> = m
            .output
            .text
            .chars()
            .zip(&m.output.times)
            .map(|(ch, t)| (ch, (*t * f64::from(timeline.program_clock)).round() as i64))
            .collect();
        let mut parts = Vec::new();
        for c in &lane.clips {
            let tokens: Vec<_> = chars
                .iter()
                .filter(|(_, f)| c.program[0] <= *f && *f < c.program[1])
                .collect();
            if let (Some(a), Some(b)) = (tokens.first(), tokens.last()) {
                parts.push((a.1, b.1 + 1, tokens.iter().map(|x| x.0).collect::<String>()));
            }
        }
        let segments = parts
            .iter()
            .map(|(a, b, t)| (*a, *b, t.as_str()))
            .collect::<Vec<_>>();
        let mut found = short_repeats(
            lane.clips.iter().map(|c| (c.source, c.program)),
            &track.script,
            timeline.program_clock,
            &segments,
            &[],
        );
        for (i, f) in found.iter_mut().enumerate() {
            f.id = format!("short-{speaker}-{:03}", i + 1);
            let blocks = lane
                .clips
                .iter()
                .filter(|c| c.program[0] <= f.seam_program[1] && f.seam_program[0] <= c.program[1])
                .map(|c| json!({"block_id":c.block_id,"program_range":c.program}))
                .collect::<Vec<_>>();
            let reason = f.note();
            let (finding_id, fingerprint) = review(
                &f.id,
                &reason,
                json!({"blocks":blocks,"range":f.seam_program}),
                &serde_json::to_string(f)?,
            )?;
            short_findings.push(checks::CheckFinding {
                id: finding_id.clone(),
                fingerprint,
                severity: "review".into(),
                reason,
            });
            issues.push(OutcomeReason::Review(finding_id));
        }
        repeats = Some(found);
    }
    if !short_findings.is_empty() {
        checks.insert(
            "script.short_duplicate".into(),
            checks::CheckReceipt {
                check_id: "script.short_duplicate".into(),
                target: format!("voice:{speaker}"),
                snapshot_sha256: track.snapshot.identity().to_hex(),
                timeline_sha256: render.ir_sha256.clone(),
                pcm_sha256: stem.pcm_sha256.clone(),
                method: json!({"check": "script.short_duplicate"}),
                required: false,
                conditions: BTreeMap::new(),
                state: "measured".into(),
                reason: None,
                value: None,
                findings: short_findings,
            },
        );
    }
    let pcm = otohane_io::audio::Pcm24File::open(
        &root.join(&stem.filename),
        ContentHash::parse_hex(&stem.wav_sha256).map_err(invalid)?,
    )?;
    let mut by_utterance = BTreeMap::new();
    for clips in lane.utterances() {
        let id = &clips[0].utterance_id;
        let verified = clips.iter().any(|c| !c.speech.is_empty());
        let mut audible = false;
        for clip in clips {
            let spans = if verified {
                &clip.speech
            } else {
                clip.placement_ranges()
            };
            for [start, end] in spans {
                let project = |frame: i64| (clip.program[0] + (frame - clip.source[0])) as usize;
                audible |= !pcm.silent(project(*start)..project(*end))?;
            }
        }
        if !audible {
            issues.push(OutcomeReason::Stop(format!(
                "{speaker}/{id}: missing_active_voice"
            )));
        }
        let ranges = clips.iter().map(|c| c.program).collect::<Vec<_>>();
        let line = track
            .script
            .lines
            .iter()
            .find(|line| &line.id == id)
            .ok_or_else(|| invalid("utterance missing from lane script"))?;
        let seams = ir
            .seams()
            .iter()
            .filter(|seam| {
                ranges.iter().any(|r| {
                    let at = seam.at.value();
                    r[0] <= at && at <= r[1]
                })
            })
            .map(|s| format!("seam-{speaker}-{:03}", s.boundary_index + 1))
            .collect::<std::collections::BTreeSet<_>>();
        let seam_checks = checks
            .iter()
            .filter(|(_, c)| seams.contains(&c.target))
            .map(|(key, check)| json!({"seam_id":check.target,"check":key}))
            .collect::<Vec<_>>();
        let matches = &checks[checks::SCRIPT_MATCH_CHECK];
        let line_findings = matches
            .value
            .as_ref()
            .and_then(|v| v["items"].as_array())
            .into_iter()
            .flatten()
            .filter(|v| v["L"] == line.line_number)
            .collect::<Vec<_>>();
        let duplicates = repeats.as_ref().map(|rows| {
            rows.iter()
                .filter(|f| {
                    f.line.as_ref() == Some(id)
                        || ranges
                            .iter()
                            .any(|r| r[0] <= f.seam_program[1] && f.seam_program[0] <= r[1])
                })
                .collect::<Vec<_>>()
        });
        by_utterance.insert(id.clone(),json!({
            "speaker":speaker, "utterance_id":id, "stem_sha256":stem.wav_sha256,
            "timeline_sha256":render.ir_sha256, "program_ranges":ranges,
            "script_match":{"state":matches.state, "line":line.line_number,"items":line_findings},
            "script_short_duplicate":duplicates, "seam_qc":seam_checks
        }));
    }
    Ok((
        LaneMeasurement {
            speaker: speaker.into(),
            map_sha256: evidence.map_hash.to_hex(),
            heard_sha256: evidence.heard_hash.clone(),
            script_match_input_sha256: script_match::input_hash(
                options.recorded_script_match,
                options.live_script_match.as_ref(),
            )?,
            utterances: by_utterance,
            script_short_duplicate: repeats,
            omitted_lines: evidence.ledger.ledger().omitted_lines().to_vec(),
            stem_sha256: stem.wav_sha256.clone(),
            stem_pcm_sha256: stem.pcm_sha256.clone(),
            timeline_sha256: render.ir_sha256.clone(),
            reviews,
            checks,
        },
        issues,
    ))
}

fn qualify_finding_id(speaker: &str, id: &str) -> String {
    if id.starts_with(&format!("{speaker}.")) || id.starts_with(&format!("short-{speaker}-")) {
        id.to_owned()
    } else {
        format!("{speaker}.{id}")
    }
}

pub(crate) fn persist_gain_reference(
    path: &Path,
    reference: &otohane_plan::edit::GainReference,
) -> Result<(), super::VoicePassError> {
    match otohane_io::work::save_gain_reference(path, reference) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            let existing = otohane_io::work::load_gain_reference(path)?
                .ok_or_else(|| invalid("gain-reference.json disappeared after conflict"))?;
            if existing == *reference {
                Ok(())
            } else {
                Err(super::VoicePassError::Workflow(
                    crate::workflow::WorkflowError::BuildStopped(
                        otohane_render::voice_build::VoiceBuildError::Stopped {
                            stage: otohane_render::voice_build::BuildStage::Gain,
                            source: invalid(format!(
                                "gain-reference.json drifted concurrently (existing: {:?}, rendered: {:?})",
                                existing, reference
                            )),
                        },
                    ),
                ))
            }
        }
        Err(error) => Err(super::VoicePassError::Publication(error)),
    }
}

pub(crate) fn projection(
    script: &otohane_io::script::Script,
    timeline: &Timeline,
) -> io::Result<(String, String)> {
    let mut entries = Vec::new();
    for (speaker, lane) in &timeline.lanes {
        let mut selected = script.clone();
        selected.retain_voice(speaker)?;
        let mut seen = std::collections::BTreeSet::new();
        for clip in &lane.clips {
            if !seen.insert(&clip.utterance_id) {
                continue;
            }
            let (line, text) = selected
                .lines
                .iter()
                .find_map(|l| match &l.kind {
                    otohane_io::script::LineKind::Dialogue(text) if l.id == clip.utterance_id => {
                        Some((l.line_number, text))
                    }
                    _ => None,
                })
                .ok_or_else(|| invalid("missing placed dialogue in script"))?;
            entries.push((
                clip.program[0],
                line,
                speaker,
                &clip.block_id,
                &clip.utterance_id,
                text.clone(),
            ));
        }
    }
    entries.sort();
    let mut output = String::new();
    for (frame, _, speaker, block, id, text) in entries {
        output += &format!(
            "[{frame}/{} {block} {id}] {speaker}：{text}\n",
            timeline.program_clock
        );
    }
    let sha = digest(output.as_bytes())?.to_hex();
    Ok((output, sha))
}

fn normalized_edit(bytes: &[u8], script: &Script) -> io::Result<ContentHash> {
    otohane_persistence::strict_json_loads(bytes)?;
    let ledgers = otohane_io::edit_v4::decode(bytes, &script.voice_slots()?)?;
    digest(&otohane_io::edit_v4::encode_without_accepts(&ledgers)?)
}
pub(crate) fn decision_hash(path: &Path, script: &Script) -> io::Result<ContentHash> {
    normalized_edit(&super::read(path)?, script)
}

#[derive(Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SpeakerBuild {
    pub project: String,
    pub projection_sha256: String,
    pub settings: BTreeMap<String, String>,
    pub measurements: BTreeMap<String, LaneMeasurement>,
    pub ears: Vec<Value>,
    pub gains: BTreeMap<String, Value>,
}

use super::build_report::{BuildReceipt, EXECUTABLE_FILE, REPORT_DIGEST, REPORT_FILE};
use crate::workflow::{OutcomeReason, Status};
use otohane_foundation::config::CastMember;
use otohane_io::{
    build_artifacts::{
        inspect_build, publish_build, BuildArtifacts, BuildCheckout, BuildId, BuildInputs,
    },
    script::Script,
    snapshot::hash_path,
    work::Track,
};
use std::{fs, path::PathBuf};

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct GainTrack {
    pub ledger: PathBuf,
    pub decisions: ContentHash,
    pub lanes: BTreeMap<String, GainLane>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct GainLane {
    pub archive_root: PathBuf,
    pub analysis_id: ContentHash,
    pub settings: ContentHash,
    pub snapshot: ContentHash,
    pub map: PathBuf,
    pub map_sha256: ContentHash,
    pub heard: Option<PathBuf>,
    pub heard_sha256: Option<String>,
    pub session: String,
    pub reference_lufs: Option<f64>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct GainTrackIdentity {
    pub decisions: ContentHash,
    pub lanes: BTreeMap<String, GainLaneIdentity>,
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct GainLaneIdentity {
    pub analysis_id: ContentHash,
    pub settings: ContentHash,
    pub snapshot: ContentHash,
    pub map_sha256: ContentHash,
    pub heard_sha256: Option<String>,
    pub session: String,
    pub reference_lufs: Option<f64>,
}

impl From<&GainTrack> for GainTrackIdentity {
    fn from(track: &GainTrack) -> Self {
        Self {
            decisions: track.decisions,
            lanes: track
                .lanes
                .iter()
                .map(|(speaker, lane)| {
                    (
                        speaker.clone(),
                        GainLaneIdentity {
                            analysis_id: lane.analysis_id,
                            settings: lane.settings,
                            snapshot: lane.snapshot,
                            map_sha256: lane.map_sha256,
                            heard_sha256: lane.heard_sha256.clone(),
                            session: lane.session.clone(),
                            reference_lufs: lane.reference_lufs,
                        },
                    )
                })
                .collect(),
        }
    }
}

pub(crate) struct Publication<'a> {
    pub out: &'a Path,
    pub staging: Option<&'a Path>,
    pub track: &'a Track,
    pub cast: Option<&'a BTreeMap<String, CastMember>>,
    pub edit: &'a Path,
    pub decisions: ContentHash,
    pub script: &'a Script,
    pub timeline: &'a Timeline,
    pub rendered: &'a Path,
    pub render: &'a ProjectionRender,
    pub projection: &'a str,
    pub speakers: SpeakerBuild,
    pub median_lufs: f64,
    pub common_gain_db: f64,
    pub local_voice_diff_lu: f64,
    pub gain_reference: Option<otohane_plan::edit::GainReference>,
    pub track_decisions: Option<&'a otohane_plan::edit::TrackDecisions>,
    pub ledgers: &'a BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
    pub reasons: &'a [OutcomeReason],
    pub assets: PathBuf,
    pub work_gain: &'a BTreeMap<String, GainTrack>,
}

pub(crate) struct PublishedSpeaker {
    pub build_id: BuildId,
    pub artifact: PathBuf,
    pub reused: bool,
    pub status: Status,
    pub reasons: Vec<OutcomeReason>,
}

fn clone_check_for_speaker(speaker: &str, check: &checks::CheckReceipt) -> checks::CheckReceipt {
    checks::CheckReceipt {
        check_id: check.check_id.clone(),
        target: check.target.clone(),
        snapshot_sha256: check.snapshot_sha256.clone(),
        timeline_sha256: check.timeline_sha256.clone(),
        pcm_sha256: check.pcm_sha256.clone(),
        method: check.method.clone(),
        required: check.required,
        conditions: check.conditions.clone(),
        state: check.state.clone(),
        reason: check.reason.clone(),
        value: check.value.clone(),
        findings: check
            .findings
            .iter()
            .map(|f| checks::CheckFinding {
                id: qualify_finding_id(speaker, &f.id),
                fingerprint: f.fingerprint.clone(),
                severity: f.severity.clone(),
                reason: f.reason.clone(),
            })
            .collect(),
    }
}

fn build_receipt_checks(
    speakers: &SpeakerBuild,
    snapshot_sha256: &str,
    timeline_sha256: &str,
    mix_pcm_sha256: &str,
) -> io::Result<BTreeMap<String, checks::CheckReceipt>> {
    let mut all = BTreeMap::new();
    for (speaker, qa) in &speakers.measurements {
        for (key, check) in &qa.checks {
            all.insert(
                format!("{speaker}.{key}"),
                clone_check_for_speaker(speaker, check),
            );
        }
    }
    if !speakers.ears.is_empty() {
        let mut ear_findings = Vec::with_capacity(speakers.ears.len());
        let mut seen = std::collections::BTreeSet::new();
        for ear in &speakers.ears {
            let id = ear["id"]
                .as_str()
                .ok_or_else(|| invalid("missing ear finding id"))?
                .to_owned();
            if !seen.insert(id.clone()) {
                continue;
            }
            let fingerprint = ear["fingerprint"]
                .as_str()
                .ok_or_else(|| invalid("missing ear finding fingerprint"))?
                .to_owned();
            let reason = ear["finding"]["check"]
                .as_str()
                .unwrap_or("ear_finding")
                .to_owned();
            ear_findings.push(checks::CheckFinding {
                id,
                fingerprint,
                severity: "review".into(),
                reason,
            });
        }
        all.insert(
            "speakers.ears".into(),
            checks::CheckReceipt {
                check_id: "speakers.ears".into(),
                target: "mix".into(),
                snapshot_sha256: snapshot_sha256.to_owned(),
                timeline_sha256: timeline_sha256.to_owned(),
                pcm_sha256: mix_pcm_sha256.to_owned(),
                method: json!({"check": "speakers.ears"}),
                required: false,
                conditions: BTreeMap::new(),
                state: "measured".into(),
                reason: None,
                value: None,
                findings: ear_findings,
            },
        );
    }
    Ok(all)
}

fn combined_speaker_ledger(
    ledgers: &BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
    speakers: &SpeakerBuild,
) -> io::Result<otohane_plan::edit_v3::EditLedgerV3> {
    let base = ledgers
        .first_key_value()
        .ok_or_else(|| invalid("empty speaker ledger set"))?
        .1
        .edit()
        .clone();
    let mut owners: BTreeMap<String, String> = BTreeMap::new();
    for (speaker, qa) in &speakers.measurements {
        for review in &qa.reviews {
            if let Some(id) = review["id"].as_str() {
                owners.insert(id.to_owned(), speaker.clone());
            }
        }
    }
    for ear in &speakers.ears {
        if let (Some(id), Some(speaker)) = (ear["id"].as_str(), ear["finding"]["speaker"].as_str())
        {
            owners.insert(id.to_owned(), speaker.to_owned());
        }
    }
    let mut accepted = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (speaker, voice) in ledgers {
        for finding in voice.edit().accepted_findings() {
            if owners.get(finding.finding_id.as_str()) == Some(speaker)
                && seen.insert(finding.finding_id.clone())
            {
                accepted.push(finding.clone());
            }
        }
    }
    base.with_accepted_findings(accepted).map_err(invalid)
}

pub(crate) fn publish(input: Publication<'_>) -> Result<PublishedSpeaker, super::VoicePassError> {
    let Publication {
        out,
        staging,
        track,
        cast,
        edit,
        decisions,
        script,
        timeline,
        rendered,
        render,
        projection,
        speakers,
        median_lufs,
        common_gain_db,
        local_voice_diff_lu,
        gain_reference,
        track_decisions,
        ledgers,
        reasons,
        assets,
        work_gain,
    } = input;
    let hash = |v: &str| ContentHash::parse_hex(v).map_err(invalid);
    let pcm = render
        .wavs
        .iter()
        .map(|(name, wav)| (name, &wav.pcm_sha256))
        .collect::<BTreeMap<_, _>>();
    let inputs = speakers.measurements.iter().map(|(speaker,qa)| (speaker,json!({
        "map":qa.map_sha256, "heard":qa.heard_sha256, "script_match":qa.script_match_input_sha256
    }))).collect::<BTreeMap<_,_>>();
    let recording = &script.sha256;
    let work_gain_identity: BTreeMap<&str, GainTrackIdentity> = work_gain
        .iter()
        .map(|(project_id, track)| (project_id.as_str(), GainTrackIdentity::from(track)))
        .collect();
    let local_limit = if local_voice_diff_lu == 0.0 {
        0.0
    } else {
        local_voice_diff_lu
    };
    let analysis_config = json!({
        "contract":"otohane.multi-speaker.v1",
        "speakers":timeline.lanes,
        "script_sha256":script.sha256,
        "recording_sha256":recording,
        "decisions_sha256":decisions.to_hex(),
        "pcm":pcm, "settings":speakers.settings, "gains":speakers.gains,
        "inputs":inputs, "timeline_sha256":render.ir_sha256,
        "work_gain":work_gain_identity,
        "gain_reference":gain_reference,
        "local_voice_diff_lu":local_limit
    });
    let analysis = digest(&serde_json::to_vec(&analysis_config).map_err(invalid)?)?;
    let measured_status = if reasons.iter().all(|reason| {
        matches!(
            reason,
            OutcomeReason::EditFinding {
                blocking: false,
                ..
            }
        )
    }) {
        Status::Complete
    } else {
        Status::Incomplete
    };
    let check_contract = digest(
        &serde_json::to_vec(&(
            "otohane.multi-speaker.check-contract.v2",
            local_limit.to_bits(),
            &speakers,
            reasons,
            measured_status,
        ))
        .map_err(invalid)?,
    )?;
    let build = BuildId::from_inputs_bound_to_decisions(
        BuildInputs {
            snapshot: hash(&render.snapshot_sha256)?,
            timeline: hash(&render.ir_sha256)?,
            renderer: hash(&render.soundcraft.binary_sha256)?,
            product_code_sha: super::ExecutableIdentity::product_code_sha(),
            check_contract,
        },
        analysis,
        decisions,
    );
    let mix_pcm = render
        .wavs
        .get("mix")
        .map(|wav| wav.pcm_sha256.as_str())
        .unwrap_or("");
    let receipt_checks = build_receipt_checks(
        &speakers,
        &render.snapshot_sha256,
        &render.ir_sha256,
        mix_pcm,
    )?;
    let combined_ledger = combined_speaker_ledger(ledgers, &speakers)?;
    let receipt = BuildReceipt {
        build_id: build.to_hex(),
        snapshot_sha256: render.snapshot_sha256.clone(),
        analysis_id: analysis.to_hex(),
        timeline_sha256: render.ir_sha256.clone(),
        decisions_sha256: decisions.to_hex(),
        build_settings_sha256: Some(analysis.to_hex()),
        executable: Some(super::ExecutableIdentity::current()?),
        gain: super::work_gain::GainReceipt {
            median_lufs,
            common_gain_db,
            gain_reference,
            tracks: BTreeMap::new(),
        },
        status: measured_status,
        reasons: reasons.to_vec(),
        checks: receipt_checks,
        output_wav_sha256: render
            .wavs
            .iter()
            .map(|(k, v)| (k.clone(), v.wav_sha256.clone()))
            .collect(),
        acceptance: None,
        se_projection: None,
        input_diagnostics: vec![],
        omitted_lines: vec![],
        edit_clip_ranges: None,
        drop_proofs: BTreeMap::new(),
        acceptance_inspection: None,
        report_sha256: None,
        speakers: Some(speakers),
    };
    let verdict =
        super::acceptance::evaluate_with_decisions(&combined_ledger, track_decisions, &receipt)
            .map_err(|error| {
                super::VoicePassError::Workflow(crate::workflow::WorkflowError::Decision(error))
            })?;
    let final_status = verdict
        .as_ref()
        .map_or(measured_status, |verdict| verdict.status);
    let final_reasons = verdict
        .as_ref()
        .map_or_else(|| reasons.to_vec(), |verdict| verdict.reasons.clone());
    let report_bytes = serde_json::to_vec_pretty(&receipt).map_err(invalid)?;
    let seal = digest(&report_bytes)?.to_hex();
    let existing = out.join(build.to_hex());
    if existing.exists() {
        verify(&existing, track, cast)?;
        let existing_seal = super::build_report::restore_report(&existing, &report_bytes)?;
        super::acceptance::publish(&existing, verdict.as_ref(), &existing_seal)?;
        return Ok(PublishedSpeaker {
            build_id: build,
            artifact: existing,
            reused: true,
            status: final_status,
            reasons: final_reasons,
        });
    }
    let destination = staging.unwrap_or(out);
    let publication = publish_build(
        destination,
        build,
        BuildCheckout::UncommittedOrUnknown,
        |stage| {
            let write = |file: &str, bytes: Vec<u8>| fs::write(stage.join(file), bytes);
            write(REPORT_DIGEST, seal.as_bytes().to_vec())?;
            write(REPORT_FILE, report_bytes.clone())?;
            write(
                EXECUTABLE_FILE,
                serde_json::to_vec_pretty(&receipt.executable)?,
            )?;
            write("timeline.json", serde_json::to_vec(timeline)?)?;
            write(
                "analysis-config.json",
                serde_json::to_vec(&analysis_config)?,
            )?;
            write(
                "work-gain-locators.json",
                serde_json::to_vec_pretty(work_gain)?,
            )?;
            let bytes = super::read(edit)?;
            if normalized_edit(&bytes, script)? != decisions {
                return Err(invalid("edit changed during render"));
            }
            let decoded = otohane_io::edit_v4::decode(&bytes, &script.voice_slots()?)?;
            write(
                "edit.json",
                otohane_io::edit_v4::encode_without_accepts(&decoded)?,
            )?;
            let bytes = super::read(&track.script)?;
            if digest(&bytes)?.to_hex() != script.sha256 {
                return Err(invalid("script changed during render"));
            }
            Script::archive(&track.script, &bytes, stage)?;
            write("projection.txt", projection.as_bytes().to_vec())?;
            if assets.join("se-render.json").is_file() {
                otohane_io::filesystem::clone_or_copy(
                    &assets.join("se-render.json"),
                    &stage.join("se-render.json"),
                    otohane_io::filesystem::CopyStrategy::Auto,
                )?;
            }
            fs::rename(rendered, stage.join("soundcraft"))?;
            fs::rename(stage.join("soundcraft/mix.wav"), stage.join("mix.wav"))?;
            let manifest = stage.join("soundcraft/render-manifest.json");
            let mut doc: Value = serde_json::from_slice(&super::read(&manifest)?)?;
            doc["wavs"]["mix"]["filename"] = json!("../mix.wav");
            fs::write(manifest, serde_json::to_vec_pretty(&doc)?)
        },
    )?;
    let (artifact, active_seal, reused) = match publication {
        otohane_io::build_artifacts::BuildPublication::Published { path } => {
            (path, seal.into_bytes(), false)
        }
        otohane_io::build_artifacts::BuildPublication::Reused(existing) => {
            let existing_seal = super::build_report::restore_report(&existing.path, &report_bytes)?;
            (existing.path, existing_seal, true)
        }
    };
    super::acceptance::publish(&artifact, verdict.as_ref(), &active_seal)?;
    Ok(PublishedSpeaker {
        build_id: build,
        artifact,
        reused,
        status: final_status,
        reasons: final_reasons,
    })
}

pub(crate) struct VerifiedPublication {
    pub outcome: super::VoicePassOutcome,
    pub timeline: Timeline,
    pub config: Value,
    pub work_gain_locators: BTreeMap<String, GainTrack>,
    report: BuildReceipt,
    seal: Vec<u8>,
}

impl VerifiedPublication {
    pub(crate) fn sealed_final_asr_provider(&self, speaker: &str) -> Option<&str> {
        let speakers = self.report.speakers.as_ref()?;
        let qa = speakers.measurements.get(speaker)?;
        qa.checks
            .get(checks::SCRIPT_MATCH_CHECK)
            .filter(|check| {
                check.conditions.get("contract").map(String::as_str) == Some("final-asr.v1")
            })
            .and_then(|check| check.conditions.get("provider").map(String::as_str))
    }

    pub(crate) fn verify_and_update_acceptance(
        &self,
        root: &Path,
        ledgers: &BTreeMap<String, otohane_plan::edit_v4::VoiceLedger>,
        track_decisions: Option<&otohane_plan::edit::TrackDecisions>,
        update: bool,
    ) -> Result<super::VoicePassOutcome, super::VoicePassError> {
        let speakers = self
            .report
            .speakers
            .as_ref()
            .ok_or_else(|| invalid("missing speaker QA"))?;
        let combined = combined_speaker_ledger(ledgers, speakers)?;
        super::acceptance::verify_saved(&self.report, &combined)
            .map_err(super::VoicePassError::InvalidReport)?;
        let verdict =
            super::acceptance::evaluate_with_decisions(&combined, track_decisions, &self.report)
                .map_err(|error| {
                    super::VoicePassError::Workflow(crate::workflow::WorkflowError::Decision(error))
                })?;
        let has_decision_accepts =
            track_decisions.is_some_and(|decisions| !decisions.accepted_findings.is_empty());
        let update_acceptance = update
            && (!combined.accepted_findings().is_empty()
                || has_decision_accepts
                || self.report.acceptance.is_some());
        if update_acceptance {
            super::acceptance::publish(root, verdict.as_ref(), &self.seal).map_err(|error| {
                match error.kind() {
                    io::ErrorKind::InvalidData => super::VoicePassError::InvalidReport(error),
                    _ => super::VoicePassError::Publication(error),
                }
            })?;
        }
        let mut outcome = super::VoicePassOutcome {
            status: self.report.status,
            reasons: self.report.reasons.clone(),
            artifact: self.outcome.artifact.clone(),
            build_id: self.outcome.build_id,
            draft_mix_sha256: None,
        };
        if let Some(verdict) = verdict {
            if update
                || self
                    .report
                    .acceptance
                    .as_ref()
                    .is_some_and(|saved| saved.verdict == verdict)
            {
                outcome.status = verdict.status;
                outcome.reasons = verdict.reasons;
            }
        }
        Ok(outcome)
    }
}

pub(crate) fn verify(
    root: &Path,
    track: &Track,
    cast: Option<&BTreeMap<String, CastMember>>,
) -> io::Result<VerifiedPublication> {
    let (build, _, report, measured_seal) =
        super::build_report::verified_mix_report_sealed(&root.join(REPORT_FILE))?;
    let speakers = report
        .speakers
        .as_ref()
        .ok_or_else(|| invalid("missing speaker QA"))?;
    if speakers.project != track.project_id || speakers.measurements.keys().ne(track.voices.keys())
    {
        return Err(invalid("wrong project or speaker set"));
    }
    let bus = root.join("soundcraft/voice.wav");
    let stems = track
        .voices
        .keys()
        .map(|s| root.join(format!("soundcraft/voice_{s}.wav")))
        .collect::<Vec<_>>();
    use otohane_render::soundcraft::native::render::verify_bus_sum;
    verify_bus_sum(&bus, &stems).map_err(invalid)?;
    verify_bus_sum(
        &root.join("mix.wav"),
        &[bus, root.join("soundcraft/se.wav")],
    )
    .map_err(invalid)?;
    match inspect_build(
        root.parent()
            .ok_or_else(|| invalid("missing build parent"))?,
        build,
        BuildCheckout::UncommittedOrUnknown,
    )? {
        BuildArtifacts::Verified(_) => (),
        other => {
            return Err(invalid(format!(
                "invalid published speaker build: {other:?}"
            )))
        }
    }
    let verified_bytes = |name: &str, expected: &str| -> io::Result<Vec<u8>> {
        let bytes = super::read(&root.join(name))?;
        if digest(&bytes)?.to_hex() != expected {
            return Err(invalid(format!("speaker build digest mismatch: {name}")));
        }
        Ok(bytes)
    };
    verified_bytes("projection.txt", &speakers.projection_sha256)?;
    let timeline = Timeline::decode(&verified_bytes("timeline.json", &report.timeline_sha256)?)?;
    let config: Value = serde_json::from_slice(&verified_bytes(
        "analysis-config.json",
        &report.analysis_id,
    )?)?;
    let archived_script = if Script::is_compiled(&track.script) {
        root.join("script/active/script.yaml")
    } else {
        root.join("script.txt")
    };
    let script = Script::load_with_cast(&archived_script, cast)?;
    if config["script_sha256"].as_str() != Some(script.sha256.as_str()) {
        return Err(invalid("archived speaker script digest mismatch"));
    }
    if decision_hash(&root.join("edit.json"), &script)?.to_hex() != report.decisions_sha256 {
        return Err(invalid("speaker ledger seal mismatch"));
    }
    for (key, sha) in &report.output_wav_sha256 {
        if hash_path(&root.join(super::publication::wav_path(key)))?.to_hex() != *sha {
            return Err(invalid(format!("speaker WAV digest mismatch: {key}")));
        }
    }
    let work_gain_locators = match super::read(&root.join("work-gain-locators.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(invalid)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
        Err(error) => return Err(error),
    };
    Ok(VerifiedPublication {
        outcome: super::VoicePassOutcome {
            status: report.status,
            reasons: report.reasons.clone(),
            artifact: Some(root.to_owned()),
            build_id: Some(build),
            draft_mix_sha256: None,
        },
        timeline,
        config,
        work_gain_locators,
        report,
        seal: measured_seal.to_hex().into_bytes(),
    })
}

pub(crate) fn short_repeats(
    retained: impl Iterator<Item = ([i64; 2], [i64; 2])>,
    script: &Script,
    rate: u32,
    segments: &[(i64, i64, &str)],
    blind: &[[i64; 2]],
) -> Vec<otohane_render::cutcheck::script_review::short_duplicate::ShortDuplicate> {
    use otohane_io::script::LineKind;
    use otohane_perception::dialogue::kana::kana_axes;
    use otohane_render::cutcheck::script_review::{self, short_duplicate};

    let raw_lines: Vec<(&str, &str)> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line.id.as_str(), text.as_str())),
            _ => None,
        })
        .collect();
    if raw_lines.is_empty() {
        return Vec::new();
    }
    let line_texts: Vec<&str> = raw_lines.iter().map(|(_, text)| *text).collect();
    let line_hira = otohane_render::readings::hiragana(&line_texts)
        .unwrap_or_else(|_| line_texts.iter().map(|text| (*text).to_owned()).collect());
    let lines: Vec<script_review::Line<'_>> = raw_lines
        .iter()
        .zip(&line_hira)
        .map(|((id, text), hira)| script_review::Line {
            id,
            text,
            kana: kana_axes(hira).pronunciation.chars().collect(),
        })
        .collect();
    let clips: Vec<short_duplicate::ClipFrames> = retained
        .map(|(source, program)| short_duplicate::ClipFrames { source, program })
        .collect();
    let seg_texts: Vec<&str> = segments.iter().map(|(_, _, text)| *text).collect();
    let seg_hira = otohane_render::readings::hiragana(&seg_texts)
        .unwrap_or_else(|_| seg_texts.iter().map(|text| (*text).to_owned()).collect());
    let readings: Vec<(Vec<char>, [i64; 2])> = segments
        .iter()
        .zip(&seg_hira)
        .map(|((start, end, _), hira)| {
            (
                kana_axes(hira).pronunciation.chars().collect(),
                [*start, *end],
            )
        })
        .collect();
    let utterances: Vec<short_duplicate::ProgramUtterance<'_>> = readings
        .iter()
        .map(|(kana, program)| short_duplicate::ProgramUtterance {
            kana,
            program: *program,
        })
        .collect();
    short_duplicate::detect_from_program(&lines, &utterances, &clips, blind, rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::script::{Line, LineKind};
    use otohane_plan::{decisions::Id, edit_v3::AcceptedFindingV3};

    #[test]
    fn short_repeats_detects_repeated_prefix_across_seam_and_respects_blind_ranges() {
        let empty = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: "a".repeat(64),
            lines: vec![],
        };
        assert!(short_repeats(std::iter::empty(), &empty, 48_000, &[], &[]).is_empty());

        let script = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: "a".repeat(64),
            lines: vec![Line {
                id: "L1".into(),
                line_number: 1,
                kind: LineKind::Dialogue("おはようございます".into()),
            }],
        };
        let clips = [
            ([0, 48_000], [0, 48_000]),
            ([96_000, 192_000], [48_000, 144_000]),
        ];
        let segments = [
            (10_000, 46_000, "おはよ"),
            (50_000, 130_000, "おはようございます"),
        ];
        let found = short_repeats(clips.into_iter(), &script, 48_000, &segments, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line.as_deref(), Some("L1"));

        let suppressed = short_repeats(
            clips.into_iter(),
            &script,
            48_000,
            &segments,
            &[[0, 144_000]],
        );
        assert!(suppressed.is_empty());
    }
    #[test]
    fn first_layer_review_requires_the_same_stem_speaker_block_and_frames() {
        let finding = |speaker, block, range: [i64; 2], pcm, answers: &[AcceptedFindingV3]| {
            review_finding(
                speaker,
                "voice.review",
                "observed",
                json!([[block, range]]),
                pcm,
                "measurement",
                answers,
            )
            .unwrap()
        };
        let (_, fp, _, accepted) = finding("a", "b0001", [10, 20], "pcm1", &[]);
        assert!(!accepted);
        let answers = [AcceptedFindingV3 {
            finding_id: Id::parse("voice.review".into()).unwrap(),
            fingerprint: fp,
            reason: "listened".into(),
        }];
        assert!(finding("a", "b0001", [10, 20], "pcm1", &answers).3);
        for (s, b, r, pcm) in [
            ("b", "b0001", [10, 20], "pcm1"),
            ("a", "b0002", [10, 20], "pcm1"),
            ("a", "b0001", [11, 20], "pcm1"),
            ("a", "b0001", [10, 20], "pcm2"),
        ] {
            assert!(!finding(s, b, r, pcm, &answers).3);
        }
    }

    #[test]
    fn short_repeats_converts_kanji_dialogue_and_asr_to_hiragana() {
        let script = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: "a".repeat(64),
            lines: vec![Line {
                id: "L1".into(),
                line_number: 1,
                kind: LineKind::Dialogue("明日はいい天気ですね".into()),
            }],
        };
        let clips = [
            ([0, 48_000], [0, 48_000]),
            ([96_000, 192_000], [48_000, 144_000]),
        ];
        let segments = [
            (10_000, 46_000, "明日"),
            (50_000, 130_000, "あしたはいい天気ですね"),
        ];
        let found = short_repeats(clips.into_iter(), &script, 48_000, &segments, &[]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line.as_deref(), Some("L1"));
    }

    #[test]
    fn gain_track_identity_excludes_locator_paths() {
        let lane = |archive: &str, map: &str, heard: Option<&str>| GainLane {
            archive_root: PathBuf::from(archive),
            analysis_id: ContentHash::from([1; 32]),
            settings: ContentHash::from([2; 32]),
            snapshot: ContentHash::from([3; 32]),
            map: PathBuf::from(map),
            map_sha256: ContentHash::from([4; 32]),
            heard: heard.map(PathBuf::from),
            heard_sha256: Some("aa".repeat(32)),
            session: "booth".into(),
            reference_lufs: Some(-24.0),
        };
        let first = GainTrack {
            ledger: PathBuf::from("/dir-a/edit.json"),
            decisions: ContentHash::from([5; 32]),
            lanes: BTreeMap::from([(
                "a".into(),
                lane(
                    "/dir-a/analysis",
                    "/dir-a/map.json",
                    Some("/dir-a/facts.json"),
                ),
            )]),
        };
        let second = GainTrack {
            ledger: PathBuf::from("/dir-b/nested/edit.json"),
            decisions: ContentHash::from([5; 32]),
            lanes: BTreeMap::from([(
                "a".into(),
                lane(
                    "/dir-b/analysis",
                    "/dir-b/map.json",
                    Some("/dir-b/facts.json"),
                ),
            )]),
        };
        assert_eq!(
            serde_json::to_vec(&GainTrackIdentity::from(&first)).unwrap(),
            serde_json::to_vec(&GainTrackIdentity::from(&second)).unwrap()
        );
    }

    #[test]
    fn persist_gain_reference_allows_identical_race_and_stops_on_drift() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".otohane/gain-reference.json");
        let first = otohane_plan::edit::GainReference::new(-26.0, -23.0, -1.0).unwrap();
        let drifted = otohane_plan::edit::GainReference::new(-25.0, -23.0, -1.0).unwrap();

        persist_gain_reference(&path, &first).unwrap();
        persist_gain_reference(&path, &first).unwrap();

        let err = persist_gain_reference(&path, &drifted).unwrap_err();
        assert_eq!(err.status(), Status::Incomplete);
        assert_eq!(err.outcome_reason(), OutcomeReason::Stop("gain".into()));
    }
}
