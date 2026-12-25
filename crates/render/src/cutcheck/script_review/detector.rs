use std::collections::{BTreeMap, BTreeSet, HashMap};

use otohane_plan::timeline::TimelineIr;

use super::short_duplicate;
use super::{
    ScriptDialogue, ScriptObservation, ScriptReview, KIND_SCRIPT_DUPLICATE, KIND_SCRIPT_UNBOUND,
};

const MIN_KANA: usize = 4;
const UNBOUND_MIN_KANA: usize = 8;
const MIN_ANCHORED_RUN_KANA: usize = 2;
const WINDOW_LINES: usize = 2;
const CONTEXT_LINES: usize = 3;
const LINE_SEPARATOR: char = '\u{3}';
const READ_MASK: char = '\u{1}';
const UNKEPT: char = '\u{2}';

pub struct Line<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub kana: Vec<char>,
}

pub struct Utterance<'a> {
    pub id: &'a str,
    pub text: &'a str,
    pub kana: Vec<char>,
    pub folded_cue: Vec<char>,
    pub lexical: bool,
    pub speechlike: bool,
    pub start: i64,
    pub end: i64,
    pub line: Option<usize>,
}

use short_duplicate::ClipFrames as Clip;

pub struct Input<'a> {
    pub lines: &'a [Line<'a>],
    pub utterances: &'a [Utterance<'a>],
    pub markers: &'a [Vec<char>],
}

fn anchored_pairs(line: &[char], other: &[char]) -> Vec<(usize, usize)> {
    anchored_pairs_in(line, other, &mut Vec::new())
}

fn anchored_pairs_in(line: &[char], other: &[char], table: &mut Vec<usize>) -> Vec<(usize, usize)> {
    let (n, m) = (line.len(), other.len());
    if n == 0 || m == 0 {
        return Vec::new();
    }
    let width = m + 1;
    table.clear();
    table.resize((n + 1) * width, 0);
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            table[i * width + j] = if line[i] == other[j] && !is_sentinel(line[i]) {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut pairs = Vec::new();
    while i < n && j < m {
        if line[i] == other[j] && !is_sentinel(line[i]) {
            pairs.push((i, j));
            i += 1;
            j += 1;
        } else if table[(i + 1) * width + j] >= table[i * width + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
    let mut out = Vec::new();
    let mut run: Vec<(usize, usize)> = Vec::new();
    for (k, &(a, b)) in pairs.iter().enumerate() {
        if k > 0 && (a, b) != (pairs[k - 1].0 + 1, pairs[k - 1].1 + 1) {
            if run.len() >= MIN_ANCHORED_RUN_KANA {
                out.append(&mut run);
            }
            run.clear();
        }
        run.push((a, b));
    }
    if run.len() >= MIN_ANCHORED_RUN_KANA {
        out.extend(run);
    }
    out
}

fn common_subsequence(a: &[char], b: &[char]) -> usize {
    let mut row = vec![0usize; b.len() + 1];
    for x in a {
        let mut diagonal = 0;
        for (j, y) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = if x == y {
                diagonal + 1
            } else {
                row[j + 1].max(row[j])
            };
            diagonal = above;
        }
    }
    row[b.len()]
}

fn kana_counts(kana: &[char]) -> HashMap<char, usize> {
    let mut counts = HashMap::new();
    for &c in kana.iter().filter(|c| !is_sentinel(**c)) {
        *counts.entry(c).or_insert(0) += 1;
    }
    counts
}

fn shared_count(a: &HashMap<char, usize>, b: &HashMap<char, usize>) -> usize {
    let (small, large) = if a.len() <= b.len() { (a, b) } else { (b, a) };
    small
        .iter()
        .map(|(c, n)| large.get(c).map_or(0, |m| (*n).min(*m)))
        .sum()
}

fn is_sentinel(c: char) -> bool {
    matches!(c, LINE_SEPARATOR | READ_MASK | UNKEPT)
}

struct Check<'a> {
    input: &'a Input<'a>,
    kept: Vec<Vec<Option<i64>>>,
    line_counts: Vec<HashMap<char, usize>>,
}

impl<'a> Check<'a> {
    fn new(input: &'a Input<'a>, clips: &[Clip]) -> Self {
        let kept = input
            .utterances
            .iter()
            .map(|utt| char_positions(utt, utt.kana.len(), clips))
            .collect();
        let line_counts = input.lines.iter().map(|l| kana_counts(&l.kana)).collect();
        Self {
            input,
            kept,
            line_counts,
        }
    }

    fn kept_fraction(&self, u: usize) -> f64 {
        let k = &self.kept[u];
        if k.is_empty() {
            return 0.0;
        }
        k.iter().filter(|x| x.is_some()).count() as f64 / k.len() as f64
    }

    fn kept_kana(&self, u: usize) -> Vec<char> {
        self.input.utterances[u]
            .kana
            .iter()
            .zip(&self.kept[u])
            .map(|(c, k)| if k.is_some() { *c } else { UNKEPT })
            .collect()
    }

    fn window(&self, center: usize) -> Window {
        let lo = center.saturating_sub(WINDOW_LINES);
        let hi = (center + WINDOW_LINES + 1).min(self.input.lines.len());
        let mut chars = Vec::new();
        let mut at = Vec::new();
        for (l, line) in self.input.lines.iter().enumerate().take(hi).skip(lo) {
            if !chars.is_empty() {
                chars.push(LINE_SEPARATOR);
                at.push(None);
            }
            for (p, c) in line.kana.iter().enumerate() {
                chars.push(*c);
                at.push(Some((l, p)));
            }
        }
        Window { chars, at }
    }

    fn best_line(&self, u: usize, expected: Option<usize>) -> Option<usize> {
        let kana = &self.input.utterances[u].kana;
        if kana.len() < 3 || !self.input.utterances[u].lexical {
            return None;
        }
        // 固定した組の数は最長共通部分列の長さを、それは文字数の共通部分を超えない。上界の
        // 大きい台詞から正確に数え、上界が最良の 9 割に届かない台詞は選ばれ得ないので数えない。
        let counts = kana_counts(kana);
        let mut bounds: Vec<(usize, usize)> = self
            .line_counts
            .iter()
            .map(|line| shared_count(line, &counts))
            .enumerate()
            .collect();
        bounds.sort_by_key(|&(l, bound)| (std::cmp::Reverse(bound), l));
        let mut scores = vec![0usize; self.input.lines.len()];
        let mut best_so_far = 0;
        let mut table = Vec::new();
        for (l, bound) in bounds {
            if bound * 10 < best_so_far * 9 {
                break;
            }
            if bound > 0 {
                scores[l] = anchored_pairs_in(&self.input.lines[l].kana, kana, &mut table).len();
                best_so_far = best_so_far.max(scores[l]);
            }
        }
        let best = *scores.iter().max()?;
        if best < MIN_KANA.min(kana.len()) || best * 10 < kana.len() * 6 {
            return None;
        }
        let target = expected.map_or(0, |e| e + 1);
        scores
            .iter()
            .enumerate()
            .filter(|(_, s)| **s * 10 >= best * 9)
            .min_by_key(|(l, _)| (l.abs_diff(target), *l))
            .map(|(l, _)| l)
    }
}

fn retake_cues(c: &Check<'_>, order: &[usize]) -> BTreeSet<usize> {
    const BEFORE: usize = 3;
    let rank: BTreeMap<usize, usize> = order.iter().enumerate().map(|(i, u)| (*u, i)).collect();
    let words: Vec<usize> = order
        .iter()
        .copied()
        .filter(|&u| c.input.utterances[u].lexical && c.input.utterances[u].kana.len() >= MIN_KANA)
        .collect();
    let mut cues = BTreeSet::new();
    for (i, &u) in order.iter().enumerate() {
        let utterance = &c.input.utterances[u];
        let kana = &utterance.kana;
        if utterance.line.is_some()
            || kana.is_empty()
            || kana.len() >= UNBOUND_MIN_KANA
            || !utterance.speechlike
        {
            continue;
        }
        if !c.input.markers.iter().any(|marker| {
            let n = common_subsequence(&utterance.folded_cue, marker);
            n >= 2 && n * 2 >= marker.len()
        }) {
            continue;
        }
        let at = words.partition_point(|w| rank[w] < i);
        let previous: Vec<usize> = words[..at]
            .iter()
            .rev()
            .copied()
            .filter(|&w| w != u)
            .take(BEFORE)
            .collect();
        let Some(&next) = words[at..].iter().find(|&&w| w != u) else {
            continue;
        };
        let reread = previous.iter().any(|&p| {
            anchored_pairs(&c.input.utterances[p].kana, &c.input.utterances[next].kana).len()
                >= MIN_KANA
        });
        let fragment = previous
            .iter()
            .chain([&next])
            .any(|&p| !anchored_pairs(&c.input.utterances[p].kana, kana).is_empty());
        if reread && !fragment {
            cues.insert(u);
        }
    }
    cues
}

struct Window {
    chars: Vec<char>,
    at: Vec<Option<(usize, usize)>>,
}

fn char_positions(u: &Utterance, n: usize, clips: &[Clip]) -> Vec<Option<i64>> {
    let length = (u.end - u.start).max(1) as i128;
    (0..n)
        .map(|i| {
            let t = u.start as i128 + ((2 * i as i128 + 1) * length) / (2 * n as i128);
            let t = t as i64;
            clips
                .iter()
                .find(|c| c.source[0] <= t && t < c.source[1])
                .map(|c| c.program[0] + (t - c.source[0]))
        })
        .collect()
}

pub(super) fn check(input: &Input<'_>, ir: &TimelineIr) -> Vec<ScriptReview> {
    let clips: Vec<_> = ir
        .items()
        .iter()
        .filter_map(|item| item.voice())
        .map(|clip| Clip {
            source: [clip.source().start().value(), clip.source().end().value()],
            program: [clip.program().start().value(), clip.program().end().value()],
        })
        .collect();
    let c = Check::new(input, &clips);
    let utts = input.utterances;
    let n_lines = input.lines.len();
    let mut order: Vec<usize> = (0..utts.len()).collect();
    order.sort_by_key(|&u| (utts[u].start, utts[u].end, u));
    let mut center: Vec<Option<usize>> = vec![None; utts.len()];
    let mut expected: Option<usize> = None;
    let cues = retake_cues(&c, &order);
    for &u in &order {
        if cues.contains(&u) {
            continue;
        }
        let mapped = match utts[u].line.filter(|l| *l < n_lines) {
            Some(l)
                if c.input.utterances[u].lexical
                    && c.input.utterances[u].kana.len() >= MIN_KANA
                    && anchored_pairs(&input.lines[l].kana, &c.input.utterances[u].kana)
                        .is_empty()
                    && anchored_pairs(&c.window(l).chars, &c.input.utterances[u].kana)
                        .is_empty() =>
            {
                c.best_line(u, expected)
            }
            Some(l) => Some(l),
            None => c.best_line(u, expected),
        };
        center[u] = mapped;
        if mapped.is_some() {
            expected = mapped;
        }
    }
    let mut kept: Vec<usize> = (0..utts.len())
        .filter(|&u| c.kept[u].iter().any(Option::is_some))
        .collect();
    kept.sort_by_key(|&u| {
        (
            c.kept[u]
                .iter()
                .flatten()
                .min()
                .copied()
                .unwrap_or(i64::MAX),
            utts[u].start,
            u,
        )
    });
    let mut owner = BTreeMap::new();
    let mut processed: Vec<usize> = Vec::new();
    type DuplicateEvidence = (BTreeSet<usize>, Vec<usize>, BTreeSet<usize>);
    let mut duplicates: BTreeMap<usize, DuplicateEvidence> = BTreeMap::new();
    let mut findings = Vec::new();
    for &u in &kept {
        let utt = &utts[u];
        if processed.iter().any(|&p| {
            let q = &utts[p];
            (utt.end.min(q.end) - utt.start.max(q.start)).max(0) * 2 > (utt.end - utt.start).max(1)
        }) {
            continue;
        }
        processed.push(u);
        let Some(line) = center[u] else {
            let cue = cues.contains(&u);
            if c.kept_fraction(u) >= 0.5
                && (cue || utt.speechlike && c.input.utterances[u].kana.len() >= UNBOUND_MIN_KANA)
            {
                findings.push(ScriptReview {
                    id: format!("script_unbound.{}.{}", utt.start, utt.id),
                    kind: KIND_SCRIPT_UNBOUND,
                    source: [utt.start, utt.end],
                    dialogue: None,
                    utterances: vec![observation(&c, u)],
                    resolved_spans: vec![],
                    short_duplicate: None,
                    note: if cue {
                        format!("「{}」はリテイクの申告で、出力に残っています", utt.text)
                    } else {
                        format!("「{}」はどの台本の行にも合いません", utt.text)
                    },
                });
            }
            continue;
        };
        let w = c.window(line);
        let mine = c.kept_kana(u);
        let own = &input.lines[line].kana;
        let own_full = anchored_pairs(own, &mine);
        let masked_own: Vec<char> = own
            .iter()
            .enumerate()
            .map(|(p, ch)| {
                if owner.contains_key(&(line, p)) {
                    READ_MASK
                } else {
                    *ch
                }
            })
            .collect();
        let own_fresh = anchored_pairs(&masked_own, &mine);
        let repeated: Vec<usize> = own_full
            .iter()
            .map(|(p, _)| *p)
            .filter(|p| owner.contains_key(&(line, *p)))
            .collect();
        if own_full.len().saturating_sub(own_fresh.len()) >= MIN_KANA && repeated.len() >= MIN_KANA
        {
            let masked: Vec<char> = w
                .chars
                .iter()
                .zip(&w.at)
                .map(|(ch, at)| match at {
                    Some(key) if owner.contains_key(key) => READ_MASK,
                    _ => *ch,
                })
                .collect();
            if anchored_pairs(&masked, &mine).len() + MIN_KANA <= own_full.len() {
                let entry = duplicates.entry(line).or_default();
                entry.0.extend(
                    repeated
                        .iter()
                        .filter_map(|p| owner.get(&(line, *p)))
                        .copied(),
                );
                entry.1.push(u);
                entry.2.extend(repeated.iter().copied());
            }
        }
        for (p, _) in &own_full {
            owner.entry((line, *p)).or_insert(u);
        }
    }
    let at: BTreeMap<usize, usize> = processed.iter().enumerate().map(|(i, u)| (*u, i)).collect();
    let in_context = |u: usize, l: usize| -> bool {
        let i = at[&u];
        let near = |j: usize| center[processed[j]].is_some_and(|x| x.abs_diff(l) <= CONTEXT_LINES);
        let before = (0..i).rev().find(|j| center[processed[*j]].is_some());
        let after = (i + 1..processed.len()).find(|j| center[processed[*j]].is_some());
        before.is_some_and(near) || after.is_some_and(near)
    };
    let mut covered = Vec::new();
    for (l, (owners, later, repeated)) in duplicates {
        let later: Vec<usize> = later.into_iter().filter(|u| in_context(*u, l)).collect();
        let owners: BTreeSet<usize> = owners.into_iter().filter(|u| in_context(*u, l)).collect();
        if later.is_empty() || owners.is_empty() {
            continue;
        }
        let first = later[0];
        let mut us: Vec<usize> = owners.into_iter().chain(later.iter().copied()).collect();
        us.sort_by_key(|&u| (utts[u].start, u));
        us.dedup();
        covered.push(Covered {
            line: l,
            kana: repeated,
            utterances: us.iter().copied().collect(),
        });
        findings.push(ScriptReview {
            id: format!("{KIND_SCRIPT_DUPLICATE}.{}", input.lines[l].id),
            kind: KIND_SCRIPT_DUPLICATE,
            source: [utts[first].start, utts[first].end],
            dialogue: Some(ScriptDialogue {
                id: input.lines[l].id.to_owned(),
                text: input.lines[l].text.to_owned(),
            }),
            utterances: us.iter().map(|&u| observation(&c, u)).collect(),
            resolved_spans: vec![],
            note: format!("台本の同じ範囲を読む発話が {} つ残っています", us.len()),
            short_duplicate: None,
        });
    }
    findings.extend(short_duplicates(&c, &clips, ir, &center, &covered));
    findings.sort_by(|a, b| (a.source, &a.id).cmp(&(b.source, &b.id)));
    findings
}

struct Covered {
    line: usize,
    kana: BTreeSet<usize>,
    utterances: BTreeSet<usize>,
}

impl Covered {
    fn contains(&self, lines: &[Line<'_>], duplicate: &short_duplicate::ShortDuplicate) -> bool {
        duplicate.line.as_deref() == Some(lines[self.line].id)
            && duplicate
                .kana
                .is_some_and(|[start, end]| (start..end).all(|p| self.kana.contains(&p)))
            && duplicate
                .observations
                .iter()
                .all(|u| self.utterances.contains(u))
    }
}

fn short_duplicates(
    check: &Check<'_>,
    clips: &[Clip],
    ir: &TimelineIr,
    center: &[Option<usize>],
    covered: &[Covered],
) -> Vec<ScriptReview> {
    let observations: Vec<_> = check
        .input
        .utterances
        .iter()
        .enumerate()
        .map(|(index, utterance)| short_duplicate::Observation {
            id: utterance.id,
            kana: &utterance.kana,
            source: [utterance.start, utterance.end],
            lexical: utterance.lexical,
            line: center[index],
            kept: &check.kept[index],
        })
        .collect();
    let lines = check.input.lines;
    let rate = ir.clock().rate().hz();
    short_duplicate::detect_from_source(lines, &observations, clips, rate)
        .into_iter()
        .filter(|duplicate| !covered.iter().any(|cover| cover.contains(lines, duplicate)))
        .map(|duplicate| ScriptReview {
            id: duplicate.id.clone(),
            kind: duplicate.kind(),
            source: duplicate.source(),
            dialogue: duplicate
                .line
                .as_ref()
                .and_then(|id| lines.iter().find(|line| line.id == id))
                .map(|line| ScriptDialogue {
                    id: line.id.to_owned(),
                    text: line.text.to_owned(),
                }),
            utterances: duplicate
                .observations
                .iter()
                .map(|&index| observation(check, index))
                .collect(),
            resolved_spans: vec![],
            note: duplicate.note(),
            short_duplicate: Some(duplicate),
        })
        .collect()
}

fn observation(check: &Check<'_>, index: usize) -> ScriptObservation {
    let utt = &check.input.utterances[index];
    ScriptObservation {
        id: utt.id.to_owned(),
        text: utt.text.to_owned(),
        source: [utt.start, utt.end],
        retained_fraction: check.kept_fraction(index),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_repeat_inside_an_existing_duplicate_is_not_reported_twice() {
        let lines = [Line {
            id: "line-1",
            text: "さあこれがいいね",
            kana: "さあこれがいいね".chars().collect(),
        }];
        let cover = Covered {
            line: 0,
            kana: (2..8).collect(),
            utterances: [0, 1].into(),
        };
        let short = short_duplicate::ShortDuplicate {
            id: "script_short_duplicate.96000.144000.96000".into(),
            confidence: short_duplicate::Confidence::Confirmed,
            reading: "これ".into(),
            mora: 2,
            line: Some("line-1".into()),
            kana: Some([2, 4]),
            seam_source: [96_000, 144_000],
            seam_program: [96_000, 96_000],
            left_source: None,
            right_source: None,
            left_program: None,
            right_program: None,
            evidence: Vec::new(),
            observations: vec![0, 1],
        };
        assert!(cover.contains(&lines, &short));
        let other_utterance = short_duplicate::ShortDuplicate {
            observations: vec![0, 2],
            ..short.clone()
        };
        assert!(!cover.contains(&lines, &other_utterance));
        let outside = short_duplicate::ShortDuplicate {
            kana: Some([0, 2]),
            ..short.clone()
        };
        assert!(!cover.contains(&lines, &outside));
        let unplaced = short_duplicate::ShortDuplicate {
            kana: None,
            line: None,
            ..short
        };
        assert!(!cover.contains(&lines, &unplaced));
    }
}
