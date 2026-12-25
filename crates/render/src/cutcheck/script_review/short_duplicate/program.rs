use super::matching::{
    assess, head_context, kana_reading, longer_repeat, match_seam, morae, tail_context, Window,
};
use super::{
    discontinuous, finding, window_frames, ClipFrames, Confidence, Evidence, EvidenceKind, Line,
    ShortDuplicate, MAX_MORA, MIN_MORA,
};

#[derive(Debug, Clone, Copy)]
pub struct ProgramUtterance<'a> {
    pub kana: &'a [char],
    pub program: [i64; 2],
}

impl ProgramUtterance<'_> {
    fn observation(&self) -> String {
        format!("program-{}-{}", self.program[0], self.program[1])
    }
}

fn intersects_program([start, end]: [i64; 2], other: [i64; 2]) -> bool {
    other[0] < end.max(start + 1) && start < other[1]
}

fn program_finding(
    mut duplicate: ShortDuplicate,
    [left, right]: [[i64; 2]; 2],
    observations: Vec<String>,
) -> ShortDuplicate {
    duplicate.left_program = Some(left);
    duplicate.right_program = Some(right);
    duplicate.evidence.push(Evidence {
        kind: EvidenceKind::ProgramAsr,
        observations,
    });
    duplicate
}

/// 継ぎ目を跨ぐ 1 発話では、反復の切れ目が継ぎ目に一致する位置の裏付けがないため
/// 候補に留める。
pub fn detect_from_program(
    lines: &[Line<'_>],
    utterances: &[ProgramUtterance<'_>],
    clips: &[ClipFrames],
    blind: &[[i64; 2]],
    rate: u32,
) -> Vec<ShortDuplicate> {
    let window = window_frames(rate);
    let script = Window::new(lines, 0, lines.len());
    let blind = |range| blind.iter().any(|&gap| intersects_program(range, gap));
    clips
        .windows(2)
        .filter(|pair| discontinuous(&pair[0], &pair[1]))
        .filter_map(|pair| {
            let spanning: Vec<&ProgramUtterance<'_>> = utterances
                .iter()
                .filter(|u| u.program[0] < pair[0].program[1] && pair[1].program[0] < u.program[1])
                .collect();
            match spanning.as_slice() {
                [] => across_seam(lines, &script, utterances, pair, window, &blind),
                [utterance] => within_utterance(lines, &script, utterance, pair, &blind),
                _ => None,
            }
        })
        .collect()
}

fn within_utterance(
    lines: &[Line<'_>],
    script: &Window,
    utterance: &ProgramUtterance<'_>,
    pair: &[ClipFrames],
    blind: &impl Fn([i64; 2]) -> bool,
) -> Option<ShortDuplicate> {
    if utterance.program[0] < pair[0].program[0]
        || pair[1].program[1] < utterance.program[1]
        || blind(utterance.program)
    {
        return None;
    }
    let morae = morae(utterance.kana);
    let mut found = None;
    for mora in MIN_MORA..=MAX_MORA {
        for at in mora..=morae.len().saturating_sub(mora) {
            let reading = &morae[at - mora..at];
            if reading != &morae[at..at + mora]
                || !kana_reading(reading)
                || longer_repeat(&morae[..at], &morae[at..], |reading, before, after| {
                    assess(script, reading, before, after)
                })
            {
                continue;
            }
            if let Some((Confidence::Confirmed, position)) = assess(
                script,
                reading,
                tail_context(&morae[..at - mora]),
                head_context(&morae[at + mora..]),
            ) {
                if found.is_some() {
                    return None;
                }
                found = Some((reading, position));
            }
        }
    }
    let (reading, position) = found?;
    Some(program_finding(
        finding(lines, pair, Confidence::Candidate, reading, position),
        [
            [utterance.program[0], pair[0].program[1]],
            [pair[1].program[0], utterance.program[1]],
        ],
        vec![utterance.observation()],
    ))
}

fn across_seam(
    lines: &[Line<'_>],
    script: &Window,
    utterances: &[ProgramUtterance<'_>],
    pair: &[ClipFrames],
    window: i64,
    blind: &impl Fn([i64; 2]) -> bool,
) -> Option<ShortDuplicate> {
    let inside = |clip: &ClipFrames, u: &ProgramUtterance<'_>| {
        clip.program[0] <= u.program[0] && u.program[1] <= clip.program[1]
    };
    let (left_index, left) = utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| inside(&pair[0], u))
        .max_by_key(|(_, u)| (u.program[1], u.program[0]))?;
    let (right_index, right) = utterances
        .iter()
        .enumerate()
        .filter(|(_, u)| inside(&pair[1], u))
        .min_by_key(|(_, u)| (u.program[0], u.program[1]))?;
    if pair[0].program[1] - left.program[1] > window
        || right.program[0] - pair[1].program[0] > window
    {
        return None;
    }
    let between = [left.program[1], right.program[0]];
    if blind(left.program)
        || blind(right.program)
        || blind(between)
        || utterances.iter().enumerate().any(|(index, u)| {
            index != left_index && index != right_index && intersects_program(between, u.program)
        })
    {
        return None;
    }
    let (left_morae, right_morae) = (morae(left.kana), morae(right.kana));
    let (n, (confidence, position)) = match_seam(
        &left_morae,
        &right_morae,
        (0, right_morae.len()),
        |reading, before, after| assess(script, reading, before, after),
    )?;
    Some(program_finding(
        finding(lines, pair, confidence, &right_morae[..n], position),
        [left.program, right.program],
        vec![left.observation(), right.observation()],
    ))
}
