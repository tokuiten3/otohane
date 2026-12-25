use otohane_foundation::config::ProjectConfig;
use std::collections::BTreeMap;
use std::io;

use otohane_io::analysis::SourceAsrSegment;
use otohane_io::script::{LineKind, Script};
use otohane_perception::dialogue::kana::{kana_axes, normalized_distance, KanaAxes};
use otohane_perception::dialogue::looks_nonverbal;
use otohane_perception::dialogue::performed_sound::is_nonlexical;
use otohane_plan::decisions::{
    AnalysisSet, CandidateInput, DiscoveryGroupKindInput, Id, SourceBinding,
};
use otohane_plan::interval::SourceRange;

use super::Span;
use crate::commands::invalid;
use crate::commands::util::InvalidResultExt;

pub(crate) fn v3_dialogue_ranges(
    script: &Script,
    source: &SourceBinding,
    discovery: &AnalysisSet,
    ordinary: &BTreeMap<String, Vec<SourceRange>>,
    asr: &[SourceAsrSegment],
    project_config: &ProjectConfig,
) -> io::Result<BTreeMap<Id, Vec<SourceRange>>> {
    let clock = source.clock();
    let rate = i64::from(clock.rate().hz());
    let mut out = v3_dialogue_positions(script, source, discovery, ordinary, asr, project_config)?;
    bridge_mid_line_retake_gaps(&mut out, clock, rate)?;
    out.into_iter()
        .map(|(line, ranges)| {
            Ok((
                Id::parse(line).map_err(|error| invalid(format!("{error:?}")))?,
                ranges,
            ))
        })
        .collect()
}

pub(crate) fn v3_dialogue_positions(
    script: &Script,
    source: &SourceBinding,
    discovery: &AnalysisSet,
    ordinary: &BTreeMap<String, Vec<SourceRange>>,
    asr: &[SourceAsrSegment],
    project_config: &ProjectConfig,
) -> io::Result<BTreeMap<String, Vec<SourceRange>>> {
    let mut out = ordinary.clone();
    let clock = source.clock();
    let rate = i64::from(clock.rate().hz());
    for (line, takes) in dialogue_take_ranges(discovery) {
        let ranges = out.entry(line.to_owned()).or_default();
        for [start, end] in takes {
            ranges.push(SourceRange::from_values(clock, start, end).or_invalid()?);
        }
    }
    add_retake_positions(&mut out, script, asr, rate, project_config);
    for ranges in out.values_mut() {
        ranges.sort_unstable_by_key(|range| (range.start().value(), range.end().value()));
        ranges.dedup();
    }
    Ok(out)
}

const MAX_MID_LINE_RETAKE_GAP_SEC: i64 = 15;

fn bridge_mid_line_retake_gaps(
    out: &mut BTreeMap<String, Vec<SourceRange>>,
    clock: otohane_plan::time::Clock<otohane_plan::time::Source>,
    rate: i64,
) -> io::Result<()> {
    let max_gap = rate.saturating_mul(MAX_MID_LINE_RETAKE_GAP_SEC);
    let snapshot: Vec<(String, Vec<SourceRange>)> = out
        .iter()
        .map(|(line, ranges)| (line.clone(), ranges.clone()))
        .collect();
    for (line, ranges) in &snapshot {
        let mut bridged = Vec::new();
        for pair in ranges.windows(2) {
            let gap_start = pair[0].end().value();
            let gap_end = pair[1].start().value();
            if gap_end <= gap_start || gap_end - gap_start > max_gap {
                continue;
            }
            let gap = SourceRange::from_values(clock, gap_start, gap_end).or_invalid()?;
            let other_line_intervenes = snapshot.iter().any(|(other, other_ranges)| {
                other != line && other_ranges.iter().any(|r| r.intersects(gap) == Ok(true))
            });
            if !other_line_intervenes {
                bridged.push(gap);
            }
        }
        if !bridged.is_empty() {
            let entry = out.get_mut(line).expect("line in snapshot");
            entry.extend(bridged);
            entry.sort_unstable_by_key(|range| (range.start().value(), range.end().value()));
            entry.dedup();
        }
    }
    Ok(())
}

pub(super) fn dialogue_take_ranges(discovery: &AnalysisSet) -> BTreeMap<&str, Vec<Span>> {
    let mut by_line = BTreeMap::<_, Vec<_>>::new();
    let candidates: BTreeMap<_, _> = discovery
        .candidates
        .iter()
        .map(|CandidateInput { id, start, end }| (id, [*start, *end]))
        .collect();
    for group in &discovery.candidate_groups {
        let (line, ids) = match &group.kind {
            DiscoveryGroupKindInput::Take {
                dialogue_id,
                candidate_ids,
            }
            | DiscoveryGroupKindInput::DialogueKeep {
                dialogue_id,
                candidate_ids,
            } => (dialogue_id, candidate_ids),
            _ => continue,
        };
        by_line
            .entry(line.as_str())
            .or_default()
            .extend(ids.iter().filter_map(|id| candidates.get(id).copied()));
    }
    by_line
}

fn lexical_clauses<'a>(text: &'a str, rate: i64, project_config: &ProjectConfig) -> Vec<&'a str> {
    text.split(|c: char| c.is_whitespace() || "、。,.!?！？…・♡♥♪～〜「」『』（）()".contains(c))
        .filter(|part| {
            !part.is_empty()
                && !is_nonlexical(part)
                && !looks_nonverbal(part, rate, rate, project_config)
        })
        .collect()
}

struct Counted {
    axes: KanaAxes,
    surface: usize,
    pronunciation: usize,
}

impl Counted {
    fn new(axes: KanaAxes) -> Self {
        Self {
            surface: axes.surface.chars().count(),
            pronunciation: axes.pronunciation.chars().count(),
            axes,
        }
    }
}

const RETAKE_MATCH_LIMIT: f64 = 0.44;

fn axes_distance(a: &KanaAxes, b: &KanaAxes) -> f64 {
    (normalized_distance(&a.surface, &b.surface)
        + normalized_distance(&a.pronunciation, &b.pronunciation))
        / 2.0
}

fn length_bound(a: &Counted, b: &Counted) -> f64 {
    let part = |x: usize, y: usize| {
        let longest = x.max(y);
        if longest == 0 {
            0.0
        } else {
            x.abs_diff(y) as f64 / longest as f64
        }
    };
    (part(a.surface, b.surface) + part(a.pronunciation, b.pronunciation)) / 2.0
}

fn match_score(views: &[Counted], joined: &Counted, query: &Counted) -> Option<f64> {
    if joined.axes.pronunciation.is_empty() || query.axes.pronunciation.is_empty() {
        return None;
    }
    if joined.surface < 4 || query.surface < 4 {
        return (joined.axes == query.axes).then_some(0.0);
    }
    let best = views
        .iter()
        .filter(|view| length_bound(view, query) <= RETAKE_MATCH_LIMIT)
        .map(|view| axes_distance(&view.axes, &query.axes))
        .fold(f64::INFINITY, f64::min);
    (best <= RETAKE_MATCH_LIMIT).then_some(best)
}

fn add_retake_positions(
    out: &mut BTreeMap<String, Vec<SourceRange>>,
    script: &Script,
    asr: &[SourceAsrSegment],
    rate: i64,
    project_config: &ProjectConfig,
) {
    let lines: BTreeMap<_, _> = script
        .lines
        .iter()
        .filter_map(|line| {
            let LineKind::Dialogue(text) = &line.kind else {
                return None;
            };
            let clauses = lexical_clauses(text, rate, project_config);
            let views = (0..clauses.len())
                .flat_map(|start| (start + 1..=clauses.len()).map(move |end| (start, end)))
                .map(|(start, end)| Counted::new(kana_axes(&clauses[start..end].concat())))
                .collect::<Vec<_>>();
            Some((
                line.id.as_str(),
                (views, Counted::new(kana_axes(&clauses.concat()))),
            ))
        })
        .collect();
    let lexical_asr = asr.iter().filter(|segment| {
        !looks_nonverbal(&segment.text, segment.range.len(), rate, project_config)
            && !is_nonlexical(&segment.text)
    });
    for segment in lexical_asr {
        let clauses = lexical_clauses(&segment.text, rate, project_config);
        let queries = std::iter::once(Counted::new(kana_axes(&clauses.concat()))).chain(
            clauses
                .iter()
                .map(|clause| Counted::new(kana_axes(clause)))
                .filter(|query| query.surface >= 4),
        );
        if let Some(id) = segment.raw_dialogue_id.as_deref() {
            if let (Some((views, joined)), Some(ranges)) = (
                lines.get(id),
                out.get_mut(id).filter(|ranges| !ranges.is_empty()),
            ) {
                if !ranges.contains(&segment.range)
                    && queries
                        .into_iter()
                        .any(|query| match_score(views, joined, &query).is_some())
                {
                    ranges.push(segment.range);
                }
            }
            continue;
        }
        for query in queries {
            let mut hits: Vec<_> = lines
                .iter()
                .filter_map(|(&id, (views, joined))| {
                    match_score(views, joined, &query).map(|score| (score, id))
                })
                .collect();
            hits.sort_unstable_by(|(a, _), (b, _)| a.total_cmp(b));
            let Some(&(best, winner)) = hits.first() else {
                continue;
            };
            if hits.get(1).is_none_or(|(second, _)| best + 0.05 < *second) {
                if let Some(ranges) = out.get_mut(winner).filter(|ranges| !ranges.is_empty()) {
                    ranges.push(segment.range);
                }
            }
        }
    }
}
