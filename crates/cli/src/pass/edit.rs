use crate::commands::util::InvalidResultExt;
use otohane_foundation::config::ProjectConfig;
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
    path::Path,
};

use otohane_io::{
    analysis,
    audio::with_verified_audio,
    edit_v3::{decode_edit_v3, encode_edit_v3_without_accepts},
    script::{CueMode, LineKind, Script},
    work::{PreparationContext, PreparedTrack, Track, Work},
};
use otohane_perception::{
    dialogue::performed_sound::has_non_lexical_performance, g2p::hiragana as text_to_hiragana,
};
use otohane_plan::{
    decisions::{Id, ResolvedSpan, SpanAction},
    edit_v3::{
        non_lexical_drops, plan_voice_v3, DropProof, DropReasonV3, EditLedgerV3, NonLexicalDrop,
        ReadyEditLedgerV3, ScriptLineCheck, SegmentKindV3, VoicePlanInput,
    },
    interval::SourceRange,
    snapshot::{ContentHash, InputSnapshot},
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::{
    analysis::load_analysis,
    digest, drop_levels,
    finding::FindingFormat,
    invalid, publication, read, se_program,
    work_gain::{self, GainReceipt, PassCache},
    Reading, VoicePassError, VoicePassOutcome,
};
use crate::{commands::map, workflow::OutcomeReason};

#[derive(Clone, Copy)]
pub(crate) struct EditPaths<'a> {
    pub ledger: &'a Path,
    pub catalog: Option<&'a Path>,
    pub drop_heard: Option<&'a Path>,
}

pub(crate) type ListenedLedger = (EditLedgerV3, BTreeMap<Id, DropProof>, BTreeMap<Id, String>);

impl<'a> EditPaths<'a> {
    pub fn load(self, source_audio: &Path) -> io::Result<(ListenedLedger, &'a Path)> {
        let catalog = self.catalog.ok_or_else(|| {
            invalid("edit.v3 requires the authoritative --map catalog (map.json)")
        })?;
        let ledger = match self.drop_heard {
            Some(heard) => super::facts::apply_to_ledger(&read(self.ledger)?, heard, source_audio)?,
            None => (read_ledger(self.ledger)?, BTreeMap::new(), BTreeMap::new()),
        };
        Ok((ledger, catalog))
    }
}

#[derive(Clone)]
pub struct CheckedEdit {
    pub ready: Option<ReadyEditLedgerV3>,
    pub reasons: Vec<OutcomeReason>,
    pub questions: Vec<map::ReviewQuestion>,
    pub performance_attributions: BTreeMap<String, Value>,
    pub drop_energy: Option<DropEnergyCheck>,
}

#[derive(Clone)]
pub struct DropEnergyCheck {
    drops: Vec<NonLexicalDrop>,
    powers: BTreeMap<Id, drop_levels::Power>,
    quiet_floor_dbfs: f64,
}

pub(super) fn stop_on_non_quiet_drop(
    energy: Option<&DropEnergyCheck>,
    work: &Work,
    snapshot: &InputSnapshot,
    gain: &GainReceipt,
) -> io::Result<Option<VoicePassOutcome>> {
    let Some(energy) = energy else {
        return Ok(None);
    };
    let track = publication::track_in_work(work, snapshot)?;
    let Some(gain_db) = gain
        .tracks
        .get(&track.name)
        .and_then(|track| track.applied_gain_db)
    else {
        return Ok(None);
    };
    let reasons = drop_findings(energy, &track.name, gain_db)?;
    Ok((!reasons.is_empty()).then_some(VoicePassOutcome::incomplete(reasons)))
}

pub(crate) fn drop_findings(
    energy: &DropEnergyCheck,
    track_name: &str,
    gain_db: f64,
) -> io::Result<Vec<OutcomeReason>> {
    let non_quiet =
        evaluate_non_quiet_drops(&energy.powers, energy.quiet_floor_dbfs, Some(gain_db))?;
    Ok(energy
        .drops
        .iter()
        .filter(|drop| drop.is_blocking_at_level(non_quiet.contains(&drop.segment_id)))
        .map(|drop| OutcomeReason::EditFinding {
            track: track_name.to_owned(),
            blocking: true,
            finding: AdjacentNonLexicalLine::from(drop)
                .finding(drop.segment_id.as_str(), Some(true)),
        })
        .collect())
}

pub(crate) fn script_lines_for_check(
    script: &Script,
    project_config: &ProjectConfig,
) -> Vec<ScriptLineCheck> {
    let classify = |kind: &LineKind| match kind {
        LineKind::Dialogue(text) => Some(has_non_lexical_performance(text, project_config)),
        LineKind::Performance(_) => Some(true),
        LineKind::StageDirection(text)
            if has_non_lexical_performance(text, project_config)
                || project_config
                    .settings
                    .nonverbal
                    .cues
                    .iter()
                    .any(|cue| text.contains(cue))
                || [
                    "吐息",
                    "息遣い",
                    "ため息",
                    "溜め息",
                    "息を吐",
                    "息を吸",
                    "深呼吸",
                    "笑い",
                    "笑う",
                    "くすくす",
                    "すすり泣",
                    "泣き声",
                    "嗚咽",
                    "唸り",
                    "唸る",
                    "咳払い",
                    "くしゃみ",
                    "匂いを嗅",
                ]
                .iter()
                .any(|cue| text.contains(cue)) =>
        {
            Some(true)
        }
        _ => None,
    };
    let kinds: Vec<_> = script
        .lines
        .iter()
        .map(|line| classify(&line.kind))
        .collect();
    let id = |s: &str| Id::parse(s.to_owned()).expect("loaded scripts have valid IDs");
    let cue_aliases: BTreeMap<_, _> = script
        .se_cues()
        .filter_map(|(line, mode, alias)| {
            (*mode == CueMode::OneShot).then_some((line.id.as_str(), alias))
        })
        .collect();
    script
        .lines
        .iter()
        .zip(&kinds)
        .enumerate()
        .filter_map(|(index, (line, kind))| {
            let non_lexical = (*kind)?;
            let mut adjacent_se_keys = BTreeSet::new();
            if non_lexical {
                let mut add_cues = |nearby: &mut dyn Iterator<Item = usize>| {
                    for i in nearby.take_while(|&i| kinds[i].is_none()) {
                        let key = &script.lines[i].id;
                        if let Some(alias) = cue_aliases.get(key.as_str()) {
                            adjacent_se_keys.insert(id(key));
                            adjacent_se_keys.extend(Id::parse(alias.clone()).ok());
                        }
                    }
                };
                add_cues(&mut (0..index).rev());
                add_cues(&mut (index + 1..kinds.len()));
            }
            Some(ScriptLineCheck {
                id: id(&line.id),
                non_lexical,
                adjacent_se_keys,
            })
        })
        .collect()
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AdjacentNonLexicalLine {
    pub(super) line_id: String,
    se_anchor_ids: Vec<String>,
    source_audible: bool,
    verified_non_performance: bool,
}

impl From<&NonLexicalDrop> for AdjacentNonLexicalLine {
    fn from(drop: &NonLexicalDrop) -> Self {
        Self {
            line_id: drop.line_id.as_str().into(),
            se_anchor_ids: drop
                .se_anchor_ids
                .iter()
                .map(|id| id.as_str().into())
                .collect(),
            source_audible: drop.source_audible || drop.non_quiet,
            verified_non_performance: drop.verified_non_performance,
        }
    }
}

impl AdjacentNonLexicalLine {
    pub(super) fn finding(&self, segment_id: &str, post_gain_audible: Option<bool>) -> Value {
        json!({
            "kind": "non_lexical_line_adjacent_drop",
            "line_id": self.line_id,
            "segment_id": segment_id,
            "se_anchor_ids": self.se_anchor_ids,
            "source_audible": self.source_audible,
            "post_gain_audible": post_gain_audible,
            "verified_non_performance": self.verified_non_performance,
        })
    }
}

pub(crate) fn check(
    track: &PreparedTrack,
    definition: &Track,
    root: &Path,
    id: ContentHash,
    paths: EditPaths<'_>,
    decisions: Option<&otohane_plan::edit::TrackDecisions>,
    draft: bool,
) -> Result<CheckedEdit, VoicePassError> {
    let (mut ledger, catalog) = paths.load(&definition.audio.edit)?;
    ledger.0 = otohane_io::edit_v3::merge_track_decisions_heard_lines(ledger.0, decisions)?;
    check_voice(track, definition, root, id, ledger, catalog, draft).map(|voice| voice.edit)
}

pub(crate) struct CheckedVoiceEdit {
    pub edit: CheckedEdit,
    pub positions: map::VoicePositions,
    pub cue_candidates: BTreeMap<String, Vec<i64>>,
}

pub(crate) fn check_voice(
    track: &PreparedTrack,
    definition: &Track,
    root: &Path,
    id: ContentHash,
    (ledger, drop_proofs, heard_texts): ListenedLedger,
    catalog: &Path,
    draft: bool,
) -> Result<CheckedVoiceEdit, VoicePassError> {
    let map::MapEditEvidence {
        check: mut evidence,
        quiet_floor_dbfs,
        voice_positions,
        questions,
        cue_candidates,
    } = map::edit_evidence(
        &root.join(id.to_hex()),
        id,
        &track.snapshot,
        definition,
        &track.script,
        &ledger,
        catalog,
        &track.project,
    )?;
    evidence.drop_proofs = drop_proofs;
    augment_verified_retake_ranges(&ledger, &track.script, &heard_texts, &mut evidence);
    let omitted_lines = ledger.omitted_lines().to_vec();
    let drops = non_lexical_drops(&ledger, &evidence);
    let powers = measure_drop_powers(&drops, definition, &track.snapshot)?;
    evidence.non_quiet_drop_segments = evaluate_non_quiet_drops(&powers, quiet_floor_dbfs, None)?;
    let preview = draft.then(|| ledger.clone());
    let (report, mut ready) = ReadyEditLedgerV3::check(ledger, evidence);
    if let Some(ledger) = preview.filter(|_| ready.is_none()) {
        use otohane_plan::edit_v3::CheckFinding;
        if report.findings.iter().all(|finding| {
            !finding.is_blocking()
                || matches!(
                    finding,
                    CheckFinding::MissingHeard { .. }
                        | CheckFinding::UnverifiedHeard { .. }
                        | CheckFinding::MissingDropContent { .. }
                        | CheckFinding::InadequateHeardClip { .. }
                        | CheckFinding::NonLexicalLineAdjacentDrop(_)
                )
        }) {
            ready = ReadyEditLedgerV3::try_from(ledger).ok();
        }
    }
    let mut reasons: Vec<_> = report
        .findings
        .iter()
        .map(|finding| OutcomeReason::EditFinding {
            track: definition.name.clone(),
            blocking: finding.is_blocking(),
            finding: FindingFormat::Edit.finding(finding),
        })
        .collect();
    if !omitted_lines.is_empty() {
        reasons.push(OutcomeReason::EditFinding {
            track: definition.name.clone(),
            blocking: false,
            finding: json!({"kind": "omitted_lines", "lines": omitted_lines}),
        });
    }
    let performance_attributions = report
        .performance_attributions
        .into_iter()
        .map(|(id, attribution)| {
            (
                id.as_str().into(),
                FindingFormat::Edit.attribution(&attribution),
            )
        })
        .collect();
    let checked = CheckedEdit {
        drop_energy: (ready.is_some()
            && report
                .non_lexical_drops
                .iter()
                .any(|drop| drop.reason.is_wait_or_noise()))
        .then_some(DropEnergyCheck {
            drops: report.non_lexical_drops,
            powers,
            quiet_floor_dbfs,
        }),
        ready,
        questions,
        reasons,
        performance_attributions,
    };
    Ok(CheckedVoiceEdit {
        edit: checked,
        positions: voice_positions,
        cue_candidates,
    })
}

fn measure_drop_powers(
    drops: &[NonLexicalDrop],
    track: &Track,
    snapshot: &InputSnapshot,
) -> io::Result<BTreeMap<Id, drop_levels::Power>> {
    let ranges: BTreeMap<_, _> = drops
        .iter()
        .filter(|drop| drop.reason.is_wait_or_noise())
        .map(|drop| (&drop.segment_id, drop.source_range))
        .collect();
    if ranges.is_empty() {
        return Ok(BTreeMap::new());
    }
    let hash = ContentHash::parse_hex(snapshot.source_binding().sha256()).or_invalid()?;
    with_verified_audio(&track.audio.edit, hash, |reader| {
        let mut powers = BTreeMap::new();
        for (id, range) in ranges {
            let range = [range.start().value(), range.end().value()];
            powers.insert(id.clone(), drop_levels::measure_power(reader, range)?);
        }
        Ok(powers)
    })
}

fn evaluate_non_quiet_drops(
    powers: &BTreeMap<Id, drop_levels::Power>,
    quiet_floor_dbfs: f64,
    applied_gain_db: Option<f64>,
) -> io::Result<BTreeSet<Id>> {
    let mut louder = BTreeSet::new();
    for (id, power) in powers {
        let levels = drop_levels::apply_gain_and_floor(
            power,
            applied_gain_db.unwrap_or_default(),
            Some(quiet_floor_dbfs),
        );
        let non_quiet = if applied_gain_db.is_some() {
            levels.non_quiet()
        } else {
            levels.exceeds_floor()
        };
        if non_quiet {
            louder.insert(id.clone());
        }
    }
    Ok(louder)
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validation binds the edit and separate observation and listening inputs"
)]
pub(crate) fn validate_edit_plan_cached(
    track: &PreparedTrack,
    work: &Work,
    root: &Path,
    id: ContentHash,
    edit: &ReadyEditLedgerV3,
    mut plan: VoicePlanInput,
    context: &PreparationContext,
    cache: &PassCache,
) -> Result<(), VoicePassError> {
    let has_se = !edit.ledger().se_anchors().is_empty()
        || track
            .script
            .lines
            .iter()
            .any(|line| matches!(line.kind, LineKind::Se { .. }));
    let has_crossfades = !edit.ledger().seam_crossfades().is_empty();
    if !has_se && !has_crossfades {
        return Ok(());
    }
    let archived = load_analysis(root, &track.snapshot, id)?;
    if has_crossfades {
        return work_gain::validate_crossfade_geometry_cached(
            track,
            work,
            &archived,
            edit,
            plan,
            cache,
            Some(context),
        )
        .map_err(VoicePassError::Io);
    }
    if let Some(acoustics) = &archived.acoustics {
        plan.clean = acoustics.confirmed_clean.clone();
    }
    let timing =
        work_gain::prepare_track_timing(track, work, &archived, edit, cache, Some(context), false)?;
    let evidence = timing.evidence(&archived);
    let ir = plan_voice_v3(&track.snapshot, edit, plan.clone()).map_err(invalid)?;
    let splits = se_program::se_split_points(
        track,
        edit,
        &ir,
        &archived.analysis.dialogue_positions,
        evidence,
    )
    .map_err(VoicePassError::Io)?;
    let ir = if se_program::apply_se_splits(&mut plan, &ir, &splits).map_err(VoicePassError::Io)? {
        plan_voice_v3(&track.snapshot, edit, plan).or_invalid()?
    } else {
        ir
    };
    se_program::validate_for_check(
        track,
        edit,
        &ir,
        &archived.analysis.dialogue_positions,
        evidence,
    )
    .map_err(VoicePassError::Io)
}

pub(super) fn ledger_spans(ledger: &EditLedgerV3) -> Option<Vec<ResolvedSpan>> {
    ledger
        .resolved_segments()
        .map(|(segment, range)| {
            let (action, borrowable) = match segment.kind {
                SegmentKindV3::Use { .. } => (SpanAction::Keep, false),
                SegmentKindV3::Drop {
                    reason, in_place, ..
                } => (
                    SpanAction::Delete,
                    reason == DropReasonV3::Wait && !in_place,
                ),
                SegmentKindV3::Unreviewed { .. } => return None,
            };
            Some(ResolvedSpan::new(range, action, borrowable))
        })
        .collect()
}

pub(crate) const EDIT_FILE: &str = "edit.json";

pub(super) fn encode(ledger: &EditLedgerV3) -> io::Result<Vec<u8>> {
    Ok(encode_edit_v3_without_accepts(ledger)?.into_bytes())
}

pub(crate) fn identity(ledger: &EditLedgerV3) -> io::Result<ContentHash> {
    digest(&encode(ledger)?)
}

pub(super) fn dialogue_lines(
    ledger: &EditLedgerV3,
) -> impl Iterator<Item = (&Id, &Id, SourceRange)> {
    ledger.resolved_segments().flat_map(|(segment, range)| {
        let lines = match &segment.kind {
            SegmentKindV3::Use { lines, .. } => lines.as_slice(),
            _ => &[],
        };
        lines.iter().map(move |line| (line, &segment.id, range))
    })
}

fn readings_in_take(
    adopted: SourceRange,
    readings: &[SourceRange],
) -> io::Result<Vec<SourceRange>> {
    readings
        .iter()
        .filter_map(|&reading| adopted.intersection(reading).transpose())
        .collect::<otohane_plan::Result<_>>()
        .or_invalid()
}

pub(super) fn dialogue_ranges(
    ledger: &EditLedgerV3,
    line: &str,
    ordinary: &BTreeMap<String, Vec<SourceRange>>,
) -> io::Result<Vec<SourceRange>> {
    let adopted =
        dialogue_lines(ledger).find_map(|(id, _, range)| (id.as_str() == line).then_some(range));
    adopted_dialogue_ranges(adopted, line, ordinary)
}

pub(super) fn adopted_dialogue(ledger: &EditLedgerV3) -> HashMap<&str, SourceRange> {
    let mut adopted = HashMap::new();
    for (id, _, range) in dialogue_lines(ledger) {
        adopted.entry(id.as_str()).or_insert(range);
    }
    adopted
}

pub(super) fn adopted_dialogue_ranges(
    adopted: Option<SourceRange>,
    line: &str,
    ordinary: &BTreeMap<String, Vec<SourceRange>>,
) -> io::Result<Vec<SourceRange>> {
    let positioned = ordinary.get(line).map(Vec::as_slice).unwrap_or_default();
    let Some(adopted) = adopted else {
        return Ok(positioned.to_vec());
    };
    let retained = readings_in_take(adopted, positioned)?;
    Ok(if retained.is_empty() {
        vec![adopted]
    } else {
        retained
    })
}

pub(crate) fn resolve_excerpt_readings(
    build: &Path,
    track: &PreparedTrack,
    decisions: ContentHash,
    readings: &mut Vec<Reading>,
) -> io::Result<()> {
    let ledger = read_ledger(&build.join(EDIT_FILE))?;
    if identity(&ledger)? != decisions {
        return Err(invalid("excerpt edit ledger differs from build report"));
    }
    let source = track.snapshot.source_binding();
    let (archived, positions, asr) = analysis::decode_archived_with_dialogue_and_asr(
        &read(&build.join(analysis::FILE))?,
        source,
    )?;
    let confirmed = map::v3_dialogue_positions(
        &track.script,
        source,
        &archived,
        &positions,
        &asr,
        &track.project,
    )?;
    let mut ordinary = BTreeMap::<_, Vec<_>>::new();
    for reading in readings.iter() {
        let [start, end] = reading.range;
        let range = SourceRange::from_values(source.clock(), start, end).or_invalid()?;
        ordinary
            .entry(reading.dialogue_id.as_str())
            .or_default()
            .push(range);
    }
    let mut replacements = BTreeMap::new();
    for (id, _, adopted) in dialogue_lines(&ledger) {
        let line = id.as_str();
        let observed = ordinary.get(line).map(Vec::as_slice).unwrap_or_default();
        let retained = readings_in_take(adopted, observed)?;
        let ranges = if retained.is_empty() {
            dialogue_ranges(&ledger, line, &confirmed)?
        } else {
            retained
        };
        replacements.insert(line, ranges);
    }
    readings.retain(|reading| !replacements.contains_key(reading.dialogue_id.as_str()));
    readings.extend(replacements.into_iter().flat_map(|(line, ranges)| {
        ranges.into_iter().map(move |range| Reading {
            dialogue_id: line.into(),
            range: [range.start().value(), range.end().value()],
        })
    }));
    Ok(())
}

pub(crate) fn read_ledger(path: &Path) -> io::Result<EditLedgerV3> {
    decode_edit_v3(std::str::from_utf8(&read(path)?).map_err(invalid)?)
}

fn shares_retake_kana(heard: &str, line: &str) -> bool {
    let normalize = |text: &str| {
        text_to_hiragana(text)
            .unwrap_or_else(|_| text.to_owned())
            .chars()
            .filter(|c| ('ぁ'..='ゖ').contains(c))
            .collect::<Vec<_>>()
    };
    let heard_chars = normalize(heard);
    let line_chars = normalize(line);
    if heard_chars.len() < 3 || line_chars.len() < 3 {
        return false;
    }
    heard_chars
        .windows(3)
        .any(|needle| line_chars.windows(3).any(|hay| hay == needle))
}

fn augment_verified_retake_ranges(
    ledger: &EditLedgerV3,
    script: &Script,
    heard_texts: &BTreeMap<Id, String>,
    evidence: &mut otohane_plan::edit_v3::CheckEvidence,
) {
    let script_texts: BTreeMap<&str, &str> = script
        .lines
        .iter()
        .filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line.id.as_str(), text.as_str())),
            _ => None,
        })
        .collect();
    let segments: Vec<_> = ledger.resolved_segments().collect();
    let hz = i64::from(ledger.binding().clock().rate().hz());
    let max_aborted_frames = hz * 12;
    let marker_after_frames = hz * 5;
    for (index, (segment, range)) in segments.iter().enumerate() {
        let SegmentKindV3::Drop {
            reason: DropReasonV3::Retake,
            lines,
            replaced_by: Some(target),
            ..
        } = &segment.kind
        else {
            continue;
        };
        if evidence.drop_proofs.get(&segment.id) != Some(&DropProof::LogVerified) {
            continue;
        }
        let next_use = segments[index + 1..]
            .iter()
            .find_map(|(seg, _)| match &seg.kind {
                SegmentKindV3::Use { lines, .. } => Some((&seg.id, lines)),
                _ => None,
            });
        let has_nearby_marker = range.len() <= max_aborted_frames
            && evidence.marker_points.iter().any(|point| {
                let f = point.value();
                f >= range.start().value() && f <= range.end().value() + marker_after_frames
            });
        let heard = heard_texts.get(&segment.id).map(String::as_str);
        for line_id in lines {
            if evidence
                .dialogue_ranges
                .get(line_id)
                .is_some_and(|readings| readings.iter().any(|r| r.intersects(*range) == Ok(true)))
            {
                continue;
            }
            let heard_matches = heard.is_some_and(|h| {
                script_texts
                    .get(line_id.as_str())
                    .is_some_and(|line_text| shares_retake_kana(h, line_text))
            });
            let marker_matches = has_nearby_marker
                && next_use.is_some_and(|(next_id, next_lines)| {
                    next_id == target && next_lines.contains(line_id)
                });
            if heard_matches || marker_matches {
                evidence
                    .dialogue_ranges
                    .entry(line_id.clone())
                    .or_default()
                    .push(*range);
            }
        }
    }
}

#[cfg(test)]
mod retake_range_tests {
    use super::shares_retake_kana;

    #[test]
    fn verified_heard_text_matches_script_kana_across_kanji_and_kana() {
        assert!(shares_retake_kana("ためて", "明日も、貯めて、用意して"));
        assert!(shares_retake_kana("かぞえますよ", "はい、数えますよ。"));
        assert!(shares_retake_kana(
            "自分で扉を開けて、ゆっくり",
            "自分で扉を開けて、ゆっくり入ってください。"
        ));
    }

    #[test]
    fn unrelated_heard_text_does_not_match() {
        assert!(!shares_retake_kana(
            "まったく別の台詞です",
            "明日も、貯めて、用意して"
        ));
        assert!(!shares_retake_kana("あ", "あいうえお"));
    }
}
