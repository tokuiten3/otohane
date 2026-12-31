use super::kana::sound_form;
use crate::whitespace::is_python_whitespace;
use otohane_foundation::config::ProjectConfig;

use fancy_regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SoundKind {
    None,
    Words,
    Performed,
    Cough,
    Swallow,
    Response,
}

fn project_sound(token: &str, project_config: &ProjectConfig) -> bool {
    project_config
        .nonverbal_patterns
        .iter()
        .any(|p| p.is_match(token).unwrap_or(false))
}

fn patterns() -> &'static Vec<Regex> {
    static P: OnceLock<Vec<Regex>> = OnceLock::new();
    P.get_or_init(|| [
        r"(?:(?:^[くぐ](?=[ひふぅっーゅ])|ん[くぐ]|[んあいうえおはひふへほっぁぃぅぇぉゃゅょー])+|(?:くす[っー]?)+)",
        r"(?:す[ーぅぁ]*|すん)+(?:は[ーぁ]*)?[っー]*",
        r"(?:[けげこご]ほ[っんー]?)+|.*咳.*",
        r"(?:ご[っ]?(?:く|きゅ)[っんー]*)+",
    ].iter().map(|p| Regex::new(&format!(r"\A(?:{})\z", p)).expect("static performed sound regex")).collect())
}
fn matches(i: usize, s: &str) -> bool {
    patterns()[i].is_match(s).unwrap_or(false)
}
fn held(c: char) -> bool {
    "ぁぃぅぇぉー〜っ".contains(c)
}
fn unheld(s: &str) -> String {
    s.chars().filter(|c| !held(*c)).collect()
}
fn response(s: &str) -> bool {
    [
        "はい",
        "はいはい",
        "うん",
        "うんうん",
        "ううん",
        "いい",
        "いいえ",
        "いえ",
        "ええ",
        "へえ",
        "えい",
        "おい",
    ]
    .contains(&s)
}
fn tokens(text: &str) -> Vec<String> {
    sound_form(text)
        .split(|c: char| {
            is_python_whitespace(c) || "、。,.!?！？…・♡♥～〜「」『』（）()".contains(c)
        })
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .collect()
}
fn token_kind(s: &str, project_config: &ProjectConfig) -> SoundKind {
    if response(&unheld(s)) {
        SoundKind::Response
    } else if matches(2, s) {
        SoundKind::Cough
    } else if matches(3, s) {
        SoundKind::Swallow
    } else if (0..2).any(|i| matches(i, s)) || project_sound(s, project_config) {
        SoundKind::Performed
    } else {
        SoundKind::Words
    }
}
pub fn classify_sound(text: &str, project_config: &ProjectConfig) -> SoundKind {
    let kinds: Vec<_> = tokens(text)
        .iter()
        .map(|s| token_kind(s, project_config))
        .collect();
    if kinds.is_empty() {
        SoundKind::None
    } else if kinds.contains(&SoundKind::Words) {
        SoundKind::Words
    } else if kinds.iter().all(|k| *k == SoundKind::Performed) {
        SoundKind::Performed
    } else if kinds.contains(&SoundKind::Cough) {
        SoundKind::Cough
    } else if kinds.contains(&SoundKind::Swallow) {
        SoundKind::Swallow
    } else {
        SoundKind::Response
    }
}
pub fn is_performed_sound(text: &str, project_config: &ProjectConfig) -> bool {
    classify_sound(text, project_config) == SoundKind::Performed
}

fn performance_tokens<'a>(
    text: &'a str,
    project_config: &'a otohane_foundation::config::ProjectConfig,
) -> impl DoubleEndedIterator<Item = bool> + 'a {
    static SOB: OnceLock<Regex> = OnceLock::new();
    let sob = SOB.get_or_init(|| {
        Regex::new(r"\A(?:ひっく|ぐす[っん]?|すん|はむ[っぅー]*)+\z").expect("static sob regex")
    });
    text.split(|c: char| {
        is_python_whitespace(c) || "、。,.!?！？…‥・♡♥♪～〜「」『』（）()【】[]".contains(c)
    })
    .filter(|token| !token.is_empty())
    .map(move |token| {
        matches!(
            token_kind(token, project_config),
            SoundKind::Performed | SoundKind::Swallow
        ) || sob.is_match(token).unwrap_or(false)
            || (matches(2, token) && !token.contains('咳'))
            || project_config
                .analysis
                .nonverbal
                .tokens
                .iter()
                .any(|t| t == token)
            || ["匂いを嗅ぐ", "咳", "咳払い"].contains(&token)
    })
}

pub fn allows_se_overlap(text: &str, project_config: &ProjectConfig) -> bool {
    let normalized = sound_form(text);
    let mut sounds = performance_tokens(&normalized, project_config);
    sounds.next() == Some(true) && sounds.all(|sound| sound)
}

pub fn has_non_lexical_performance(text: &str, project_config: &ProjectConfig) -> bool {
    let text = sound_form(text);
    let mut performed = performance_tokens(&text, project_config);
    let Some(first) = performed.next() else {
        return false;
    };
    let (last, sounds, words) = performed.fold(
        (first, usize::from(first), usize::from(!first)),
        |(_, sounds, words), sound| {
            (
                sound,
                sounds + usize::from(sound),
                words + usize::from(!sound),
            )
        },
    );
    first || last || sounds > words
}
pub fn is_laughter(text: &str) -> bool {
    static LAUGHTER: OnceLock<Regex> = OnceLock::new();
    let pattern = LAUGHTER.get_or_init(|| {
        Regex::new(r"\A(?:ふふ+|あはは+|えへへ+|はは+)\z").expect("static laughter regex")
    });
    let t = unheld(&sound_form(text));
    !t.is_empty() && pattern.is_match(&t).unwrap_or(false)
}
pub fn is_voice_without_words(token: &str) -> bool {
    matches(0, token) || response(&unheld(token))
}
pub fn is_nonlexical(text: &str) -> bool {
    let t = tokens(text);
    !t.is_empty() && t.iter().all(|s| is_voice_without_words(s))
}
pub fn is_short_assent(text: &str) -> bool {
    let t = tokens(text);
    !t.is_empty()
        && t.iter()
            .all(|s| ["うん", "うんうん", "ううん"].contains(&unheld(s).as_str()))
}
pub fn has_project_sound(text: &str, project_config: &ProjectConfig) -> bool {
    tokens(text)
        .iter()
        .any(|s| project_sound(s, project_config))
}

pub fn looks_nonverbal(
    text: &str,
    duration_frames: i64,
    sample_rate: i64,
    project_config: &ProjectConfig,
) -> bool {
    let normalized: String = text.chars().filter(|c| !is_python_whitespace(*c)).collect();
    let normalized = normalized.trim_matches(|c| "[]【】()（）".contains(c));
    let lower: String = normalized
        .chars()
        .flat_map(|ch| {
            match ch {
                'İ' | 'ı' => 'i',
                'K' => 'k',
                'ſ' => 's',
                other => other,
            }
            .to_lowercase()
        })
        .collect();
    if project_config
        .analysis
        .nonverbal
        .labels
        .iter()
        .any(|label| lower.contains(label))
        || [
            "吐息",
            "息遣い",
            "笑い",
            "微笑",
            "咳",
            "くしゃみ",
            "泣き",
            "すすり",
            "ため息",
            "唸り",
            "breath",
            "laugh",
            "cough",
            "sigh",
        ]
        .iter()
        .any(|label| lower.contains(label))
    {
        return true;
    }
    let rounded = (sample_rate as f64 * 1.5).round_ties_even() as i128;
    i128::from(duration_frames) <= rounded
        && (is_performed_sound(normalized, project_config) || is_short_assent(normalized))
}

#[cfg(test)]
mod tests {
    use super::has_non_lexical_performance;

    #[test]
    fn se_overlap_requires_only_nonverbal_tokens() {
        let mut project = otohane_foundation::config::ProjectConfig::default();
        project.analysis.nonverbal.tokens = vec!["とん".into()];
        for text in ["ふふ", "咳払い", "すぅ", "とん"] {
            assert!(super::allows_se_overlap(text, &project), "{text}");
            assert!(has_non_lexical_performance(text, &project));
        }
        assert!(!super::allows_se_overlap("窓を開けよう、ふぅ", &project));
        assert!(has_non_lexical_performance("窓を開けよう、ふぅ", &project));
    }

    #[test]
    fn recognizes_non_lexical_script_performance() {
        for text in [
            "ふぅ……。",
            "窓を開けよう……ふぅ",
            "（咳払い）",
            "ふふ、えへへ、くすっ",
            "はぁ、すぅ、んふ、ふぁ",
            "ひっく、ぐすっ、うっ、ぅぅ",
            "ふふ、窓を開けよう。",
            "ねえ、ふぅ、はぁ、すぅ、またね",
        ] {
            assert!(
                has_non_lexical_performance(text, &Default::default()),
                "{text}"
            );
        }
        for text in [
            "こんにちは。今日はいい天気だね。",
            "うん、分かった",
            "はい。",
            "すぐ行くよ。",
            "咳は治りましたか。",
            "ねえ、ふぅ、またね",
        ] {
            assert!(
                !has_non_lexical_performance(text, &Default::default()),
                "{text}"
            );
        }
    }
}
