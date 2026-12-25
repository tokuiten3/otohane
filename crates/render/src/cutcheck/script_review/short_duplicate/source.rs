use super::matching::{assess, context_lines, ignorable, match_seam, Window};
use super::{
    discontinuous, finding, window_frames, ClipFrames, Evidence, EvidenceKind, Line, ShortDuplicate,
};
use std::collections::BTreeSet;

pub struct Observation<'a> {
    pub id: &'a str,
    pub kana: &'a [char],
    pub source: [i64; 2],
    pub lexical: bool,
    pub line: Option<usize>,
    pub kept: &'a [Option<i64>],
}

struct Retained {
    kana: char,
    program: i64,
    observation: usize,
    line: Option<usize>,
}

fn retained_morae(observations: &[Observation<'_>], clips: &[ClipFrames]) -> Vec<Vec<Retained>> {
    let mut per_clip: Vec<Vec<Retained>> = (0..clips.len()).map(|_| Vec::new()).collect();
    for (index, observation) in observations.iter().enumerate() {
        if !observation.lexical || observation.kana.is_empty() {
            continue;
        }
        for (&kana, &frame) in observation.kana.iter().zip(observation.kept) {
            let Some(program) = frame.filter(|_| !ignorable(kana)) else {
                continue;
            };
            let Some(clip) = clips
                .iter()
                .position(|clip| clip.program[0] <= program && program < clip.program[1])
            else {
                continue;
            };
            per_clip[clip].push(Retained {
                kana,
                program,
                observation: index,
                line: observation.line,
            });
        }
    }
    for morae in &mut per_clip {
        morae.sort_by_key(|mora| (mora.program, mora.observation));
    }
    per_clip
}

pub fn detect_from_source(
    lines: &[Line<'_>],
    observations: &[Observation<'_>],
    clips: &[ClipFrames],
    rate: u32,
) -> Vec<ShortDuplicate> {
    let per_clip = retained_morae(observations, clips);
    let window = window_frames(rate);
    let mut findings = Vec::new();
    for (left_index, pair) in clips.windows(2).enumerate() {
        if !discontinuous(&pair[0], &pair[1]) {
            continue;
        }
        let (left, right) = (&per_clip[left_index], &per_clip[left_index + 1]);
        let left_chars: Vec<_> = left.iter().map(|m| m.kana).collect();
        let right_chars: Vec<_> = right.iter().map(|m| m.kana).collect();
        let start = left.partition_point(|m| pair[0].program[1] - m.program > window);
        let end = right.partition_point(|m| m.program - pair[1].program[0] <= window);
        let classify = |reading: &[char], before: &[char], after: &[char]| {
            let n = reading.len();
            let (lo, hi) = context_lines(
                left[left.len() - n..]
                    .iter()
                    .chain(&right[..n])
                    .map(|m| m.line),
                lines.len(),
            );
            assess(&Window::new(lines, lo, hi), reading, before, after)
        };
        let Some((n, (confidence, position))) =
            match_seam(&left_chars, &right_chars, (start, end), classify)
        else {
            continue;
        };
        let reading = &right_chars[..n];
        let left_tail = &left[left.len() - n..];
        let mut duplicate = finding(lines, pair, confidence, reading, position);
        duplicate.left_source = Some(observations[left_tail[0].observation].source);
        duplicate.right_source = Some(observations[right[0].observation].source);
        let indices: BTreeSet<_> = left_tail
            .iter()
            .chain(&right[..n])
            .map(|m| m.observation)
            .collect();
        let ids: BTreeSet<_> = indices
            .iter()
            .map(|&i| observations[i].id.to_owned())
            .collect();
        duplicate.evidence.push(Evidence {
            kind: EvidenceKind::SourceReadings,
            observations: ids.into_iter().collect(),
        });
        duplicate.observations = indices.into_iter().collect();
        findings.push(duplicate);
    }
    findings
}
