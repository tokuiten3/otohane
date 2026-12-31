use super::kana::{kana_axes, normalized_distance, KanaAxes};
use super::performed_sound::{classify_sound, is_nonlexical, SoundKind};
use otohane_foundation::config::ProjectConfig;
use regex::Regex;
use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

pub const REPEAT_MAX_DISTANCE: f64 = 0.30;
const MAX_DISTANCE: f64 = 0.50;

pub struct ScriptLine<'a> {
    pub node_id: String,
    pub text: &'a str,
}

#[derive(Clone, Copy)]
pub struct Utterance<'a> {
    pub index: usize,
    pub start_frame: i64,
    pub end_frame: i64,
    pub text: &'a str,
}

impl Utterance<'_> {
    pub(super) fn order(&self) -> (i64, i64, String) {
        (self.start_frame, self.end_frame, self.index.to_string())
    }
}

#[derive(Clone, Debug)]
pub struct RepeatedScriptMatch {
    pub script_node_id: String,
    pub occurrences: Vec<Vec<usize>>,
}

#[derive(Clone, Debug)]
pub struct AlignmentResult {
    pub bindings: Vec<(usize, String)>,
    pub repeated_matches: Vec<RepeatedScriptMatch>,
}

fn length(text: &str) -> usize {
    text.chars().count()
}

struct WindowKana<'t, 'a> {
    transcript: &'t [Utterance<'a>],
    cache: HashMap<(usize, usize, bool), (KanaAxes, usize, usize)>,
}

impl<'t, 'a> WindowKana<'t, 'a> {
    fn new(transcript: &'t [Utterance<'a>]) -> Self {
        Self {
            transcript,
            cache: HashMap::new(),
        }
    }
    fn get(&mut self, start: usize, end: usize, collapsed: bool) -> &(KanaAxes, usize, usize) {
        let transcript = self.transcript;
        self.cache
            .entry((start, end, collapsed))
            .or_insert_with(|| {
                let text: String = transcript[start..end]
                    .iter()
                    .map(|item| item.text)
                    .collect();
                let text = if collapsed { collapse(&text) } else { text };
                let axes = kana_axes(&text);
                let surface = length(&axes.surface);
                let pronunciation = length(&axes.pronunciation);
                (axes, surface, pronunciation)
            })
    }
}

fn distance_floor(left: usize, right: usize) -> f64 {
    let longer = left.max(right);
    if longer == 0 {
        0.0
    } else {
        left.abs_diff(right) as f64 / longer as f64
    }
}

#[derive(Clone)]
struct Window {
    line: usize,
    start: usize,
    end: usize,
    distance: f64,
    evidence: f64,
    collapsed: bool,
}

fn collapse(text: &str) -> String {
    static DASH: OnceLock<Regex> = OnceLock::new();
    static ELONG: OnceLock<Regex> = OnceLock::new();
    let dash = DASH.get_or_init(|| Regex::new(r"[―—–]+").expect("static dash regex"));
    let elong = ELONG.get_or_init(|| {
        Regex::new(r"[ぁぃぅぇぉァィゥェォ]{2,}|[あいうえおぁぃぅぇぉアイウエオァィゥェォ]{3,}")
            .expect("static elongated vowel regex")
    });
    let no_dash = dash.replace_all(text, "");
    elong
        .replace_all(&no_dash, |caps: &regex::Captures<'_>| {
            caps[0].chars().take(1).collect::<String>()
        })
        .into_owned()
}

fn lexical_clauses(text: &str) -> Vec<String> {
    static SPLIT: OnceLock<Regex> = OnceLock::new();
    let split = SPLIT.get_or_init(|| {
        Regex::new(r"[。！？!?]|…+|、|[\s\x{1c}-\x{1f}　]+").expect("static clause separator regex")
    });
    split
        .split(text)
        .filter_map(|part| {
            let collapsed = collapse(part);
            let value = collapsed
                .trim_matches(|c| " 　「」『』（）()【】[]♡♥…・、。！？!?〜～ーっッ".contains(c));
            if value.is_empty() || is_nonlexical(value) {
                None
            } else {
                Some(value.to_owned())
            }
        })
        .collect()
}
fn whole_line_views(text: &str, clauses: &[String]) -> Vec<KanaAxes> {
    let full = kana_axes(text);
    let words = kana_axes(&clauses.concat());
    if length(&words.surface) < 4 || words == full {
        vec![full]
    } else {
        vec![full, words]
    }
}
fn alignment_axes(whole: &[KanaAxes], clauses: &[String]) -> Vec<KanaAxes> {
    let mut result = whole.to_vec();
    for clause in clauses {
        let axes = kana_axes(clause);
        if length(&axes.surface) >= 4 && !result.contains(&axes) {
            result.push(axes);
        }
    }
    result
}
fn axis_distances(left: &KanaAxes, right: &KanaAxes) -> (f64, f64) {
    (
        normalized_distance(&left.surface, &right.surface),
        normalized_distance(&left.pronunciation, &right.pronunciation),
    )
}

pub fn observed_text_distance(left: &str, right: &str) -> f64 {
    let left = kana_axes(left);
    let right = kana_axes(right);
    let (surface, pronunciation) = axis_distances(&left, &right);
    surface.max(pronunciation)
}

struct Match {
    start: usize,
    end: usize,
    surface: f64,
    pronunciation: f64,
}
struct RepeatSpan {
    start: usize,
    end: usize,
    distance: f64,
}

fn candidate_windows(
    view: &KanaAxes,
    kana: &mut WindowKana<'_, '_>,
    collapsed: bool,
) -> Vec<Match> {
    let mut windows = Vec::new();
    let view_surface = length(&view.surface);
    let view_pronunciation = length(&view.pronunciation);
    for start in 0..kana.transcript.len() {
        for end in start + 1..=kana.transcript.len() {
            let (axes, surface_length, pronunciation_length) = kana.get(start, end, collapsed);
            let floors = (
                distance_floor(view_surface, *surface_length),
                distance_floor(view_pronunciation, *pronunciation_length),
            );
            let floor = (floors.0 + floors.1) / 2.0;
            if floor <= MAX_DISTANCE {
                let (surface, pronunciation) = axis_distances(view, axes);
                let distance = (surface + pronunciation) / 2.0;
                if distance <= MAX_DISTANCE {
                    windows.push(Match {
                        start,
                        end,
                        surface,
                        pronunciation,
                    });
                }
            }
            if *surface_length as f64 > view_surface as f64 / (1.0 - MAX_DISTANCE)
                && *pronunciation_length as f64 > view_pronunciation as f64 / (1.0 - MAX_DISTANCE)
            {
                break;
            }
        }
    }
    windows
}

fn monotonic_windows(mut candidates: Vec<Window>) -> Vec<Window> {
    candidates.sort_by(|a, b| {
        (a.line, a.start, a.end)
            .cmp(&(b.line, b.start, b.end))
            .then_with(|| a.distance.total_cmp(&b.distance))
    });
    let rows: Vec<_> = candidates
        .iter()
        .map(|w| super::text_dp::Candidate {
            line: w.line,
            start: w.start,
            end: w.end,
            score: w.evidence,
        })
        .collect();
    super::text_dp::window_chain(&rows)
        .into_iter()
        .map(|index| candidates[index].clone())
        .collect()
}

fn absorb_adjacent_fragments(
    mut selected: Vec<Window>,
    kana: &mut WindowKana<'_, '_>,
    line_views: &[(Vec<KanaAxes>, Option<KanaAxes>)],
    project_config: &ProjectConfig,
) -> Vec<Window> {
    let transcript = kana.transcript;
    let mut taken = vec![false; transcript.len()];
    for window in &selected {
        taken[window.start..window.end].fill(true);
    }
    let mut distances = |line: usize, start: usize, end: usize, collapsed: bool| -> Vec<f64> {
        let (axes, _, _) = kana.get(start, end, collapsed);
        let (whole, shortened) = &line_views[line];
        let views = match (collapsed, shortened) {
            (true, Some(view)) => std::slice::from_ref(view),
            _ => whole.as_slice(),
        };
        views
            .iter()
            .map(|view| {
                let (surface, pronunciation) = axis_distances(view, axes);
                (surface + pronunciation) / 2.0
            })
            .collect()
    };

    for out in &mut selected {
        let mut current = distances(out.line, out.start, out.end, out.collapsed);
        loop {
            let mut grown = false;
            for before in [true, false] {
                let added = if before {
                    out.start.checked_sub(1)
                } else {
                    Some(out.end).filter(|&end| end < transcript.len())
                };
                let Some(pos) = added else {
                    continue;
                };
                if taken[pos]
                    || classify_sound(transcript[pos].text, project_config) == SoundKind::Cough
                {
                    continue;
                }
                let (start, end) = if before {
                    (pos, out.end)
                } else {
                    (out.start, pos + 1)
                };
                let joined = distances(out.line, start, end, out.collapsed);
                if current
                    .iter()
                    .zip(&joined)
                    .any(|(a, b)| b <= a && *b <= MAX_DISTANCE)
                {
                    out.start = start;
                    out.end = end;
                    current = joined;
                    taken[pos] = true;
                    grown = true;
                }
            }
            if !grown {
                break;
            }
        }
    }
    selected
}

fn select_repeat_windows(
    candidates: Vec<RepeatSpan>,
    transcript: &[Utterance<'_>],
) -> Vec<RepeatSpan> {
    let mut best: BTreeMap<usize, RepeatSpan> = BTreeMap::new();
    for w in candidates {
        let replace = best.get(&w.start).is_none_or(|old| {
            w.distance < old.distance || (w.distance == old.distance && w.end > old.end)
        });
        if replace {
            best.insert(w.start, w);
        }
    }
    let mut ordered: Vec<_> = best.into_values().collect();
    ordered.sort_by(|a, b| {
        a.distance
            .total_cmp(&b.distance)
            .then_with(|| b.end.cmp(&a.end))
            .then_with(|| a.start.cmp(&b.start))
    });

    let mut accepted = Vec::<(i64, i64)>::new();
    let mut selected = Vec::new();
    for w in ordered {
        let start = transcript[w.start].start_frame;
        let Some(end) = transcript[w.start..w.end]
            .iter()
            .map(|item| item.end_frame)
            .max()
        else {
            continue;
        };
        if !accepted.iter().any(|&(s, e)| s < end && start < e) {
            selected.push(w);
            accepted.push((start, end));
        }
    }
    selected.sort_by_key(|w| (w.start, w.end));
    selected
}

pub(super) fn align(
    script: &[ScriptLine<'_>],
    transcript: &[Utterance<'_>],
    project_config: &ProjectConfig,
) -> AlignmentResult {
    let mut transcript = transcript.to_vec();
    transcript.sort_by_cached_key(Utterance::order);
    let mut observed = vec![0usize];
    let mut total = 0;
    for item in &transcript {
        total += length(&kana_axes(item.text).pronunciation);
        observed.push(total);
    }

    let mut kana = WindowKana::new(&transcript);
    let mut candidates = Vec::new();
    let mut repeated_matches = Vec::new();
    let mut line_views = Vec::new();
    for (line, item) in script.iter().enumerate() {
        let clauses = lexical_clauses(item.text);
        let whole = whole_line_views(item.text, &clauses);
        let views = alignment_axes(&whole, &clauses);
        let shortened = if clauses.is_empty() {
            Some(kana_axes(&collapse(item.text))).filter(|view| length(&view.surface) > 0)
        } else {
            None
        };
        let mut repeat_candidates = Vec::new();
        for (view, collapsed) in views
            .iter()
            .map(|v| (v, false))
            .chain(shortened.iter().map(|v| (v, true)))
        {
            let include_repeats = !collapsed && view == &whole[0];
            let view_length = length(&view.pronunciation);
            for Match {
                start,
                end,
                surface,
                pronunciation,
            } in candidate_windows(view, &mut kana, collapsed)
            {
                let worst = surface.max(pronunciation);
                if include_repeats && worst <= REPEAT_MAX_DISTANCE {
                    repeat_candidates.push(RepeatSpan {
                        start,
                        end,
                        distance: worst,
                    });
                }
                let window_length = if collapsed {
                    kana.get(start, end, true).2
                } else {
                    observed[end] - observed[start]
                };
                let comparable = view_length.max(window_length);
                if comparable == 0 {
                    continue;
                }
                let distance = (surface + pronunciation) / 2.0;
                let edits = distance * comparable as f64;
                let surplus = view_length.saturating_sub(window_length) as f64;
                let evidence = MAX_DISTANCE * window_length as f64 - (edits - surplus) + 1e-6;
                candidates.push(Window {
                    line,
                    start,
                    end,
                    distance,
                    evidence,
                    collapsed,
                });
            }
        }
        let repeats = select_repeat_windows(repeat_candidates, &transcript);
        if repeats.len() >= 2 {
            repeated_matches.push(RepeatedScriptMatch {
                script_node_id: item.node_id.clone(),
                occurrences: repeats
                    .iter()
                    .map(|w| {
                        transcript[w.start..w.end]
                            .iter()
                            .map(|utterance| utterance.index)
                            .collect()
                    })
                    .collect(),
            });
        }
        line_views.push((whole, shortened));
    }

    let selected = absorb_adjacent_fragments(
        monotonic_windows(candidates),
        &mut kana,
        &line_views,
        project_config,
    );
    let bindings = selected
        .iter()
        .flat_map(|w| {
            transcript[w.start..w.end]
                .iter()
                .map(|utterance| (utterance.index, script[w.line].node_id.clone()))
        })
        .collect();
    AlignmentResult {
        bindings,
        repeated_matches,
    }
}
