use super::resolve_program_point;
use super::spacing::SeTimingEvidence;
use crate::util::invalid;
use otohane_io::{
    script::{CueMode, Line, LineKind},
    work::PreparedTrack,
};
use otohane_plan::{
    decisions::SourcePoint,
    edit_v3::{EditLedgerV3, ReadyEditLedgerV3, SeAnchorRole},
    interval::SourceRange,
    se::Pan,
    timeline::TimelineIr,
};
use std::{collections::BTreeMap, io};

pub(super) struct SeBindings<'a> {
    pub(super) pans: BTreeMap<&'a str, Pan>,
    pub(super) bound: BTreeMap<&'a str, SourcePoint>,
    pub(super) linked_stops: BTreeMap<&'a str, (usize, &'a Line)>,
}

pub(in crate::pass) fn bind_ledger_anchors<'a>(
    track: &'a PreparedTrack,
    ledger: &EditLedgerV3,
    candidates: Option<&BTreeMap<String, Vec<i64>>>,
    positions: &BTreeMap<String, Vec<SourceRange>>,
    pans: &mut BTreeMap<&'a str, Pan>,
) -> io::Result<BTreeMap<&'a str, SourcePoint>> {
    let mut keys = BTreeMap::new();
    for (line, mode, alias) in track.script.se_cues() {
        let role = match mode {
            CueMode::OneShot => SeAnchorRole::Point,
            CueMode::Start => SeAnchorRole::Start,
            CueMode::Stop => SeAnchorRole::Stop,
        };
        keys.insert(line.id.clone(), (line, role));
        keys.insert(alias, (line, role));
    }
    let mut bound = BTreeMap::new();
    for anchor in ledger.se_anchors() {
        let key = anchor.se_key.as_str();
        let (line, role) = keys
            .get(key)
            .ok_or_else(|| invalid(format!("unknown SE cue {key}")))?;
        if anchor.role != *role {
            return Err(invalid(format!("SE cue {key} requires role {role:?}")));
        }
        if let Some(pan) = anchor.pan {
            pans.insert(line.id.as_str(), pan);
        }
        let point = ledger.retained_anchor(anchor).ok_or_else(|| {
            invalid(format!(
                "SE cue {key}: boundary {} is outside retained voice",
                anchor.boundary_id.as_str()
            ))
        })?;
        if bound.insert(line.id.as_str(), point).is_some() {
            return Err(invalid(format!(
                "duplicate anchors for SE cue on line {}",
                line.line_number
            )));
        }
    }
    for (key, event) in &track.script.events {
        let Some(utterance) = &event.utterance else {
            continue;
        };
        let mut uses = ledger.uses_for_line(utterance);
        if let Some(point) = bound.get(key.as_str()) {
            if !uses.any(|(segment, _)| &segment.id == point.range_id()) {
                return Err(invalid(format!(
                    "unresolved cue {key}: anchor outside retained {utterance}"
                )));
            }
            continue;
        }
        if event.offset.is_some() {
            let cue = format!("{utterance}:{}", event.at);
            let frames = candidates
                .and_then(|all| all.get(&cue))
                .map(Vec::as_slice)
                .unwrap_or_default();
            let otohane_plan::edit_v3::CueAnchor::Resolved(point) =
                ledger.cue_anchor(utterance, frames).map_err(invalid)?
            else {
                return Err(invalid(format!(
                    "unresolved cue {key} at {}: manual source anchor required",
                    event.at
                )));
            };
            bound.insert(key.as_str(), point);
            continue;
        }
        let Some((segment, range)) = uses.next() else {
            return Err(invalid(format!(
                "unresolved cue {key}: missing retained {utterance}"
            )));
        };
        let ambiguous = || {
            invalid(format!(
                "unresolved cue {key}: ambiguous retained {utterance}"
            ))
        };
        if uses.next().is_some() {
            return Err(ambiguous());
        }
        let reading = if matches!(&segment.kind,otohane_plan::edit_v3::SegmentKindV3::Use{lines,..} if lines.len()>1)
        {
            let mut hits = positions
                .get(utterance)
                .into_iter()
                .flatten()
                .filter_map(|r| range.intersection(*r).transpose());
            let hit = hits
                .next()
                .transpose()
                .map_err(invalid)?
                .ok_or_else(ambiguous)?;
            if hits.next().is_some() {
                return Err(ambiguous());
            }
            hit
        } else {
            range
        };
        let sample = match event.at.as_str() {
            "start" => reading.start(),
            "end" => reading.end(),
            cue => {
                return Err(invalid(format!(
                    "unresolved cue {key} at {cue}: manual source anchor required"
                )))
            }
        };
        bound.insert(
            key.as_str(),
            SourcePoint::on_range(sample, segment.id.clone(), range)
                .map_err(|e| invalid(format!("{e:?}")))?,
        );
    }
    Ok(bound)
}

pub(super) fn bind_se_anchors<'a>(
    track: &'a PreparedTrack,
    ready: &'a ReadyEditLedgerV3,
    evidence: SeTimingEvidence<'_>,
    positions: &BTreeMap<String, Vec<SourceRange>>,
) -> io::Result<SeBindings<'a>> {
    let mut pans = BTreeMap::new();
    let bound = bind_ledger_anchors(
        track,
        ready.ledger(),
        evidence.cue_candidates,
        positions,
        &mut pans,
    )?;
    let cues = track
        .script
        .lines
        .iter()
        .enumerate()
        .filter(|(_, line)| matches!(line.kind, LineKind::Se { .. }));
    let mut linked_stops = BTreeMap::new();
    let mut cue_count = 0;
    for (index, line) in cues {
        cue_count += 1;
        if !bound.contains_key(line.id.as_str()) {
            return Err(invalid(format!(
                "SE cue on line {} has no selected source point",
                line.line_number
            )));
        }
        if let LineKind::Se {
            mode: CueMode::Stop,
            linked_start,
            ..
        } = &line.kind
        {
            let start = linked_start
                .as_deref()
                .ok_or_else(|| invalid("SE stop has no linked start"))?;
            if let Some(stop_pan) = pans.remove(line.id.as_str()) {
                if pans
                    .insert(start, stop_pan)
                    .is_some_and(|pan| pan != stop_pan)
                {
                    return Err(invalid(format!(
                        "conflicting start and stop pan for {start}"
                    )));
                }
            }
            if linked_stops.insert(start, (index, line)).is_some() {
                return Err(invalid("SE start has more than one stop"));
            }
        }
    }
    if cue_count != bound.len() {
        return Err(invalid("SE trigger decision names a missing script cue"));
    }
    for (cue_id, &pan) in &track.se_pan_adjustments {
        if !bound.contains_key(cue_id.as_str()) {
            return Err(invalid(format!(
                "SE pan override names an unknown cue: {cue_id}"
            )));
        }
        pans.insert(cue_id.as_str(), pan);
    }
    Ok(SeBindings {
        pans,
        bound,
        linked_stops,
    })
}

pub(super) fn check_continuous_order(
    ir: &TimelineIr,
    line: &Line,
    label: &str,
    start_point: &SourcePoint,
    stop: &Line,
    stop_point: &SourcePoint,
) -> io::Result<()> {
    if let (Some(start), Some(end)) = (
        resolve_program_point(ir, start_point)?,
        resolve_program_point(ir, stop_point)?,
    ) {
        if end <= start {
            return Err(invalid(format!(
                "継続SE「{label}」の停止（行 {}）が開始（行 {}）以前です",
                stop.line_number, line.line_number
            )));
        }
    }
    Ok(())
}

pub(super) fn active_cues(
    script: &[Line],
) -> impl Iterator<Item = (usize, &Line, &String, &CueMode)> {
    script
        .iter()
        .enumerate()
        .filter_map(|(i, line)| match &line.kind {
            LineKind::Se { label, mode, .. } if *mode != CueMode::Stop => {
                Some((i, line, label, mode))
            }
            _ => None,
        })
}

pub(super) fn pan_voice_mismatch(
    path: &std::path::Path,
    range: [i64; 2],
    at: i64,
    pan: Pan,
) -> io::Result<bool> {
    let mut reader = otohane_io::audio::AudioReader::open(path)?;
    let info = reader.info();
    if info.channels != 2 || pan.value() == 0.0 {
        return Ok(false);
    }
    let width = (i64::from(info.sample_rate) / 50).min(range[1] - range[0]);
    let start = at.clamp(range[0], range[1] - width);
    reader.seek_frame(start as u64)?;
    let mut samples = vec![0.; width as usize * 2];
    if reader.read_frames(&mut samples)? != width as usize {
        return Err(invalid("short stereo envelope read"));
    }
    let balance: f64 = samples
        .as_chunks::<2>()
        .0
        .iter()
        .map(|f| f[1] * f[1] - f[0] * f[0])
        .sum();
    Ok(balance * pan.value() < 0.)
}
