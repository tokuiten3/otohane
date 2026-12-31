use super::{
    checks::{self, PublishedSeverity::Known},
    script_match, script_review, ScriptMatchSource, VoicePassOptions,
};
use crate::{util::invalid, workflow::OutcomeReason};
use otohane_io::{
    script::Script,
    timeline_v3::{Lane, Timeline},
    work::{PreparedTrack, Work},
};
use otohane_plan::{
    decisions::Severity,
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
    soundcraft::render::ProjectionRender,
    voice_build::{measure_published, VoiceQcInputs},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io,
    path::{Path, PathBuf},
    sync::Arc,
};

pub(crate) struct HeardFacts {
    pub path: PathBuf,
    pub sha256: String,
}

pub(crate) struct LaneEvidence {
    pub archive_root: PathBuf,
    pub map: PathBuf,
    pub map_hash: ContentHash,
    pub script_hash: String,
    pub heard: Option<HeardFacts>,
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
                Arc::clone(body.material()),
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

#[derive(Debug, Serialize, Deserialize)]
struct LaneReview {
    id: String,
    speaker: String,
    reason: String,
    blocks: Value,
    target_pcm: String,
    fingerprint: String,
    acceptance: Value,
}

impl LaneReview {
    fn new(
        speaker: &str,
        id: &str,
        reason: &str,
        scope: Value,
        pcm: &str,
        observation: &str,
    ) -> io::Result<Self> {
        let detail =
            json!({"id":id,"speaker":speaker,"reason":reason,"blocks":scope,"target_pcm":pcm});
        let fingerprint = ContentHash::of(serde_json::to_vec(&(&detail, observation))?).to_hex();
        otohane_plan::decisions::Id::parse(id.into()).map_err(invalid)?;
        Ok(Self {
            id: id.into(),
            speaker: speaker.into(),
            reason: reason.into(),
            blocks: scope,
            target_pcm: pcm.into(),
            fingerprint,
            acceptance: Value::Null,
        })
    }
}

fn spoken_segments(
    lane: &Lane,
    m: &otohane_render::cutcheck::script::ScriptMatch,
    clock: u32,
) -> Vec<(i64, i64, String)> {
    let chars: Vec<_> = m
        .output
        .text
        .chars()
        .zip(&m.output.times)
        .map(|(ch, t)| (ch, (*t * f64::from(clock)).round() as i64))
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
    parts
}

fn audible(
    pcm: &otohane_io::audio::Pcm24File,
    clips: &[otohane_io::timeline_v3::Clip],
) -> io::Result<bool> {
    let verified = clips.iter().any(|c| !c.speech.is_empty());
    let mut audible = false;
    for clip in clips {
        let spans = if verified {
            &clip.speech
        } else {
            clip.placement_ranges()
        };
        for [start, end] in spans {
            let project = |frame: i64| clip.program_frame(frame) as usize;
            audible |= !pcm.silent(project(*start)..project(*end))?;
        }
    }
    Ok(audible)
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
    pub(super) map_sha256: String,
    pub(super) heard_sha256: Option<String>,
    pub(super) script_match_input_sha256: Option<String>,
    utterances: BTreeMap<String, Value>,
    pub(super) script_short_duplicate:
        Option<Vec<otohane_render::cutcheck::script_review::short_duplicate::ShortDuplicate>>,
    omitted_lines: Vec<otohane_plan::edit_v3::OmittedLineV3>,
    stem_sha256: String,
    stem_pcm_sha256: String,
    timeline_sha256: String,
    reviews: Vec<LaneReview>,
    pub(super) checks: BTreeMap<String, checks::CheckReceipt>,
}

impl LaneMeasurement {
    pub(super) fn review_ids(&self) -> impl Iterator<Item = &str> {
        self.reviews.iter().map(|review| review.id.as_str())
    }
}

pub(crate) fn measure(input: LaneQa<'_>) -> io::Result<(LaneMeasurement, Vec<OutcomeReason>)> {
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
    let dialogue = archive
        .dialogue_gaps
        .as_ref()
        .map(|gaps| gaps.evidence(&ir))
        .transpose()?;
    let script =
        script_match::script_match_inputs(options, &track.script, &takes, &archive.analysis);
    let stem = &render.wavs[&format!("voice_{speaker}")];
    let wav = |key: &str| ContentHash::parse_hex(&render.wavs[key].wav_sha256).map_err(invalid);
    let sha = ContentHash::parse_hex(&render.ir_sha256).map_err(invalid)?;
    let binding = otohane_plan::measurement::RenderBinding::new(&track.snapshot, &ir, sha)
        .map_err(invalid)?;
    let qc = measure_published(
        &binding,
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

    let reviews = script_review::measure(
        track,
        &archive.analysis,
        &ir,
        qc.cutcheck.context().target(),
        evidence.ledger.resolved_spans(),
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
    let mut checks = checks::check_receipts(
        &qc,
        &checks::EditReviews {
            script: reviews,
            notes: vec![boundary],
        },
    );
    let mut issues = Vec::new();
    let mut reviews = Vec::new();
    let mut review =
        |id: &str, reason: &str, scope: Value, observation: &str| -> io::Result<String> {
            let detail =
                LaneReview::new(speaker, id, reason, scope, &stem.pcm_sha256, observation)?;
            let fingerprint = detail.fingerprint.clone();
            reviews.push(detail);
            Ok(fingerprint)
        };
    let seams: BTreeMap<_, _> = ir
        .seams()
        .iter()
        .map(|seam| {
            let index = seam.boundary_index;
            (
                checks::target_name(&otohane_plan::measurement::RenderScope::Seam(index)),
                (index, seam.at.value()),
            )
        })
        .collect();
    for (id, check) in &mut checks {
        let point = seams.get(&check.target).map(|&(index, frame)| {
            check.target = format!("seam-{speaker}-{:03}", index + 1);
            frame
        });
        if check.required && check.state == checks::CheckState::Unmeasured {
            issues.push(OutcomeReason::Stop(format!(
                "{speaker}/{id}: {}",
                check.reason.as_deref().unwrap_or("unmeasured")
            )));
        }
        for f in &mut check.findings {
            if f.severity == Known(Severity::Review) {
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
                f.fingerprint = review(&qualified, &f.reason, json!(blocks), &f.fingerprint)?;
                f.id = qualified;
                issues.push(OutcomeReason::Review(f.id.clone()));
            } else if f.severity == Known(Severity::Stop) {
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
        let parts = spoken_segments(lane, m, timeline.program_clock);
        let segments = parts
            .iter()
            .map(|(a, b, t)| (*a, *b, t.as_str()))
            .collect::<Vec<_>>();
        let mut found = short_repeats(
            lane.clips.iter().map(|c| (c.source, c.program)),
            &track.script,
            timeline.program_clock,
            &segments,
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
            let fingerprint = review(
                &f.id,
                &reason,
                json!({"blocks":blocks,"range":f.seam_program}),
                &serde_json::to_string(f)?,
            )?;
            short_findings.push(checks::CheckFinding {
                id: f.id.clone(),
                fingerprint,
                severity: Known(Severity::Review),
                reason,
            });
            issues.push(OutcomeReason::Review(f.id.clone()));
        }
        repeats = Some(found);
    }
    if !short_findings.is_empty() {
        checks.insert(
            "script.short_duplicate".into(),
            checks::CheckReceipt::advisory(
                "script.short_duplicate",
                format!("voice:{speaker}"),
                track.snapshot.identity().to_hex(),
                render.ir_sha256.clone(),
                stem.pcm_sha256.clone(),
                short_findings,
            ),
        );
    }
    let pcm = otohane_io::audio::Pcm24File::open(
        &root.join(&stem.filename),
        ContentHash::parse_hex(&stem.wav_sha256).map_err(invalid)?,
    )?;
    let mut by_utterance = BTreeMap::new();
    for clips in lane.utterances() {
        let id = &clips[0].utterance_id;
        if !audible(&pcm, clips)? {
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
            heard_sha256: evidence.heard.as_ref().map(|heard| heard.sha256.clone()),
            script_match_input_sha256: options
                .script_match
                .as_ref()
                .map(ScriptMatchSource::input_sha256)
                .transpose()?,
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

pub(super) fn qualify_finding_id(speaker: &str, id: &str) -> String {
    if id.starts_with(&format!("{speaker}.")) || id.starts_with(&format!("short-{speaker}-")) {
        id.to_owned()
    } else {
        format!("{speaker}.{id}")
    }
}

pub(crate) fn short_repeats(
    retained: impl Iterator<Item = ([i64; 2], [i64; 2])>,
    script: &Script,
    rate: u32,
    segments: &[(i64, i64, &str)],
) -> Vec<otohane_render::cutcheck::script_review::short_duplicate::ShortDuplicate> {
    use otohane_perception::dialogue::kana::kana_axes;
    use otohane_render::cutcheck::script_review::{self, short_duplicate};

    let raw_lines: Vec<(&str, &str)> = script
        .dialogue()
        .map(|(line, text)| (line.id.as_str(), text))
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
    short_duplicate::detect_from_program(&lines, &utterances, &clips, rate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::script::{Line, LineKind};

    #[test]
    fn short_repeats_detects_repeated_prefix_across_seam() {
        let empty = Script {
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
            sha256: "a".repeat(64),
            lines: vec![],
        };
        assert!(short_repeats(std::iter::empty(), &empty, 48_000, &[]).is_empty());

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
        let found = short_repeats(clips.into_iter(), &script, 48_000, &segments);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line.as_deref(), Some("L1"));
    }
    #[test]
    fn lane_review_bytes_and_fingerprint_are_stable() {
        let review = LaneReview::new(
            "a",
            "voice.review",
            "observed",
            json!([["b0001", [10, 20]]]),
            "pcm1",
            "measurement",
        )
        .unwrap();
        assert_eq!(
            serde_json::to_string(&review).unwrap(),
            r#"{"id":"voice.review","speaker":"a","reason":"observed","blocks":[["b0001",[10,20]]],"target_pcm":"pcm1","fingerprint":"51b490043cb651ac18a769d0523f67f1623634a27481d538876ef84217b0622c","acceptance":null}"#
        );
    }

    #[test]
    fn first_layer_review_requires_the_same_stem_speaker_block_and_frames() {
        let fingerprint = |speaker, block, range: [i64; 2], pcm| {
            LaneReview::new(
                speaker,
                "voice.review",
                "observed",
                json!([[block, range]]),
                pcm,
                "measurement",
            )
            .unwrap()
            .fingerprint
        };
        let bound = fingerprint("a", "b0001", [10, 20], "pcm1");
        assert_eq!(fingerprint("a", "b0001", [10, 20], "pcm1"), bound);
        for (s, b, r, pcm) in [
            ("b", "b0001", [10, 20], "pcm1"),
            ("a", "b0002", [10, 20], "pcm1"),
            ("a", "b0001", [11, 20], "pcm1"),
            ("a", "b0001", [10, 20], "pcm2"),
        ] {
            assert_ne!(fingerprint(s, b, r, pcm), bound);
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
        let found = short_repeats(clips.into_iter(), &script, 48_000, &segments);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].line.as_deref(), Some("L1"));
    }
}
