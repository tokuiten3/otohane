use super::{bindings::SeBindings, resolve_program_point};
use crate::util::{invalid, InvalidResultExt};
use otohane_io::{
    script::{CueMode, Line, LineKind},
    se::{Binding, Material},
};
use otohane_plan::{
    interval::{DisjointSpans, SourceRange},
    se::continuous_fade_frames,
    time::{SampleRate, Source},
    timeline::TimelineIr,
};
use std::{collections::BTreeMap, io};

pub(super) fn require_voice_overlap(
    line: &Line,
    ir: &TimelineIr,
    audible: Option<&DisjointSpans<Source>>,
    start: i64,
    end: i64,
) -> io::Result<()> {
    if let Some(audible) = audible {
        let items = ir.items();
        let first = items.partition_point(|item| item.program().end().value() <= start);
        for clip in items[first..]
            .iter()
            .take_while(|item| item.program().start().value() < end)
            .filter_map(|item| item.voice())
        {
            let program = clip.program();
            let source = clip.source();
            let from = start.max(program.start().value()) - program.start().value();
            let to = end.min(program.end().value()) - program.start().value();
            if from < to {
                let window = SourceRange::from_values(
                    source.clock(),
                    source.start().value() + from,
                    source.start().value() + to,
                )
                .or_invalid()?;
                if audible.intersects(window).or_invalid()? {
                    return Ok(());
                }
            }
        }
    }
    Err(missing_overlap(line))
}

pub(super) fn missing_overlap(line: &Line) -> io::Error {
    invalid(format!(
        "継続 SE の行 {} に台詞または演技の重なりが確認できません（continuous_se_onset）",
        line.line_number
    ))
}

pub(super) fn stop_before_start(label: &str, start: &Line, stop: &Line) -> io::Error {
    invalid(format!(
        "継続SE「{label}」の停止（行 {}）が開始（行 {}）以前です",
        stop.line_number, start.line_number
    ))
}

pub(super) struct SwitchPlan {
    pub(super) post_roll: i64,
    pub(super) fade: i64,
}

pub(super) fn switch_plans(
    script: &[Line],
    labels: &BTreeMap<String, Binding>,
    bindings: &SeBindings<'_>,
    ir: &TimelineIr,
) -> io::Result<BTreeMap<usize, SwitchPlan>> {
    let rate = ir.clock().rate();
    let nominal = continuous_fade_frames(rate, i64::MAX);
    let point = |line: &Line| resolve_program_point(ir, &bindings.bound[line.id.as_str()]);
    let limit = |label: &str, start: i64, stop: i64| -> io::Result<i64> {
        let binding = labels
            .get(label)
            .ok_or_else(|| invalid(format!("unbound SE label {label}")))?;
        continuous_fade_limit(binding, rate, start, stop)
    };
    let mut switches = BTreeMap::new();
    for outgoing in script {
        let LineKind::Se {
            mode: CueMode::Start,
            label,
            ..
        } = &outgoing.kind
        else {
            continue;
        };
        let Some(&(stop_index, stop)) = bindings.linked_stops.get(outgoing.id.as_str()) else {
            continue;
        };
        let Some(incoming) = script.get(stop_index + 1) else {
            continue;
        };
        let LineKind::Se {
            mode: CueMode::Start,
            label: next_label,
            ..
        } = &incoming.kind
        else {
            continue;
        };
        let Some(&(_, incoming_stop)) = bindings.linked_stops.get(incoming.id.as_str()) else {
            continue;
        };
        let (Some(start), Some(stop), Some(next), Some(next_stop)) = (
            point(outgoing)?,
            point(stop)?,
            point(incoming)?,
            point(incoming_stop)?,
        ) else {
            continue;
        };
        let gap = next - stop;
        if gap > nominal {
            continue;
        }
        let room = limit(label, start, stop)?.min(limit(next_label, next, next_stop)?);
        let fade = continuous_fade_frames(rate, room.max(0));
        if gap < -fade {
            return Err(invalid(format!(
                "継続 SE の切替（行 {}）が停止前のフェード範囲を超えています",
                incoming.line_number
            )));
        }
        if fade > 0 {
            switches.insert(
                stop_index,
                SwitchPlan {
                    post_roll: gap + fade,
                    fade,
                },
            );
        }
    }
    Ok(switches)
}

pub(super) fn continuous_fade_limit(
    binding: &Binding,
    rate: SampleRate,
    start: i64,
    stop: i64,
) -> io::Result<i64> {
    let Material::Asset(asset) = &binding.material else {
        return Err(invalid("continuous SE requires a single source asset"));
    };
    Ok((stop - start).min(asset.program_frames(rate)?) / 2)
}
