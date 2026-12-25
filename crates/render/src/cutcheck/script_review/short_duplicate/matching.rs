use super::{Confidence, Line, MAX_MORA, MIN_MORA};

const CONTEXT_CHARS: usize = 4;
const MIN_CONTEXT_CHARS: usize = 2;
const SCRIPT_CONTEXT_LINES: usize = 2;

pub(super) fn ignorable(c: char) -> bool {
    c.is_whitespace()
        || matches!(c, '\u{1}' | '\u{2}' | '\u{3}')
        || "、。,.!?！？・…〜～「」『』（）()【】[]_-".contains(c)
}

pub(super) fn morae(kana: &[char]) -> Vec<char> {
    kana.iter().copied().filter(|c| !ignorable(*c)).collect()
}

/// 漢字が残る表層読みは文字数がモーラ数にならないので扱わない。
pub(super) fn kana_reading(reading: &[char]) -> bool {
    !reading.is_empty() && reading.iter().all(|c| ('ぁ'..='ゖ').contains(c))
}

pub(super) fn longer_repeat(
    left: &[char],
    right: &[char],
    classify: impl Fn(&[char], &[char], &[char]) -> Option<Match>,
) -> bool {
    (MAX_MORA + 1..=left.len().min(right.len())).any(|k| {
        let (before, reading) = left.split_at(left.len() - k);
        reading == &right[..k]
            && matches!(
                classify(reading, tail_context(before), head_context(&right[k..])),
                Some((Confidence::Confirmed, _))
            )
    })
}

pub(super) fn match_seam(
    left: &[char],
    right: &[char],
    near: (usize, usize),
    classify: impl Fn(&[char], &[char], &[char]) -> Option<Match>,
) -> Option<(usize, Match)> {
    let (start, end) = near;
    if start == left.len() || end == 0 || longer_repeat(&left[start..], &right[..end], &classify) {
        return None;
    }
    let n = (MIN_MORA..=MAX_MORA.min(left.len() - start).min(end))
        .rev()
        .find(|&n| left.ends_with(&right[..n]) && kana_reading(&right[..n]))?;
    let verdict = classify(
        &right[..n],
        tail_context(&left[..left.len() - n]),
        head_context(&right[n..]),
    )?;
    Some((n, verdict))
}

pub(super) fn tail_context(chars: &[char]) -> &[char] {
    &chars[chars.len().saturating_sub(CONTEXT_CHARS)..]
}

pub(super) fn head_context(chars: &[char]) -> &[char] {
    &chars[..CONTEXT_CHARS.min(chars.len())]
}

pub(super) struct Window {
    chars: Vec<char>,
    at: Vec<(usize, usize)>,
    open_start: bool,
    open_end: bool,
}

impl Window {
    pub(super) fn new(lines: &[Line<'_>], lo: usize, hi: usize) -> Self {
        let hi = hi.min(lines.len());
        let mut chars = Vec::new();
        let mut at = Vec::new();
        for (index, line) in lines.iter().enumerate().take(hi).skip(lo) {
            for (pos, &c) in line.kana.iter().enumerate() {
                if ignorable(c) {
                    continue;
                }
                chars.push(c);
                at.push((index, pos));
            }
        }
        Self {
            chars,
            at,
            open_start: lo > 0,
            open_end: hi < lines.len(),
        }
    }

    fn position(&self, start: usize, len: usize) -> Option<(usize, [usize; 2])> {
        let (line, from) = *self.at.get(start)?;
        let (last, to) = *self.at.get(start + len.checked_sub(1)?)?;
        (last == line).then_some((line, [from, to + 1]))
    }

    fn after(&self, at: usize, context: &[char]) -> Option<usize> {
        context_score(self.chars[at..].iter(), context.iter(), self.open_end)
    }
}

fn context_score<'a>(
    mut text: impl Iterator<Item = &'a char>,
    context: impl Iterator<Item = &'a char>,
    open: bool,
) -> Option<usize> {
    let mut score = 0;
    for want in context {
        match text.next() {
            Some(c) if c == want => score += 1,
            None if open => break,
            _ => return None,
        }
    }
    Some(score)
}

type Match = (Confidence, Option<(usize, [usize; 2])>);

pub(super) fn assess(
    window: &Window,
    reading: &[char],
    left: &[char],
    right: &[char],
) -> Option<Match> {
    let n = reading.len();
    if n == 0 || n > window.chars.len() {
        return None;
    }

    let mut duplicate: Option<(usize, usize)> = None;
    let mut intentional: Option<usize> = None;
    for start in 0..=window.chars.len() - n {
        if window.chars[start..start + n] != *reading {
            continue;
        }
        let Some(before) = context_score(
            window.chars[..start].iter().rev(),
            left.iter().rev(),
            window.open_start,
        ) else {
            continue;
        };
        if let Some(after) = window.after(start + n, right) {
            let score = before + after;
            if score > 0 && duplicate.is_none_or(|(best, _)| score > best) {
                duplicate = Some((score, start));
            }
        }
        if window.chars[start + n..].starts_with(reading) {
            intentional = intentional.max(
                window
                    .after(start + 2 * n, right)
                    .map(|after| before + after),
            );
        }
    }
    let evidence = MIN_CONTEXT_CHARS.min(left.len() + right.len());
    if intentional
        .is_some_and(|score| score >= evidence && duplicate.is_none_or(|(best, _)| score >= best))
    {
        return None;
    }
    let (score, start) = duplicate?;
    let confidence = if score >= MIN_CONTEXT_CHARS {
        Confidence::Confirmed
    } else {
        Confidence::Candidate
    };
    Some((confidence, window.position(start, n)))
}

pub(super) fn context_lines(
    centers: impl Iterator<Item = Option<usize>>,
    len: usize,
) -> (usize, usize) {
    let known: Vec<usize> = centers.flatten().collect();
    match (known.iter().min(), known.iter().max()) {
        (Some(&lo), Some(&hi)) => (
            lo.saturating_sub(SCRIPT_CONTEXT_LINES),
            hi + SCRIPT_CONTEXT_LINES + 1,
        ),
        _ => (0, len),
    }
}
