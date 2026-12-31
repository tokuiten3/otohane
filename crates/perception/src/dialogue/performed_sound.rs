use super::kana::sound_form;
use otohane_foundation::config::ProjectConfig;
use otohane_plan::text::is_python_whitespace;

use fancy_regex::Regex;
use std::sync::LazyLock;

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

fn whole(pattern: &str) -> Regex {
    Regex::new(&format!(r"\A(?:{pattern})\z")).expect("static performed sound regex")
}

static VOCALIZATION: LazyLock<Regex> = LazyLock::new(|| {
    whole(
        r"(?:(?:^[くぐ](?=[ひふぅっーゅ])|ん[くぐ]|[んあいうえおはひふへほっぁぃぅぇぉゃゅょー])+|(?:くす[っー]?)+)",
    )
});
static BREATH: LazyLock<Regex> =
    LazyLock::new(|| whole(r"(?:す[ーぅぁ]*|すん)+(?:は[ーぁ]*)?[っー]*"));
static COUGH: LazyLock<Regex> = LazyLock::new(|| whole(r"(?:[けげこご]ほ[っんー]?)+|.*咳.*"));
static SWALLOW: LazyLock<Regex> = LazyLock::new(|| whole(r"(?:ご[っ]?(?:く|きゅ)[っんー]*)+"));
static SOB: LazyLock<Regex> =
    LazyLock::new(|| whole(r"(?:ひっく|ぐす[っん]?|すん|はむ[っぅー]*)+"));
static LAUGHTER: LazyLock<Regex> = LazyLock::new(|| whole(r"ふふ+|あはは+|えへへ+|はは+"));

fn is(pattern: &Regex, text: &str) -> bool {
    pattern.is_match(text).unwrap_or(false)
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
    } else if is(&COUGH, s) {
        SoundKind::Cough
    } else if is(&SWALLOW, s) {
        SoundKind::Swallow
    } else if is(&VOCALIZATION, s) || is(&BREATH, s) || project_sound(s, project_config) {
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
fn is_performed_sound(text: &str, project_config: &ProjectConfig) -> bool {
    classify_sound(text, project_config) == SoundKind::Performed
}

fn performance_tokens<'a>(
    text: &'a str,
    project_config: &'a otohane_foundation::config::ProjectConfig,
) -> impl Iterator<Item = bool> + 'a {
    text.split(|c: char| {
        is_python_whitespace(c) || "、。,.!?！？…‥・♡♥♪～〜「」『』（）()【】[]".contains(c)
    })
    .filter(|token| !token.is_empty())
    .map(move |token| {
        matches!(
            token_kind(token, project_config),
            SoundKind::Performed | SoundKind::Swallow
        ) || is(&SOB, token)
            || (is(&COUGH, token) && !token.contains('咳'))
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
    let marks: Vec<_> = performance_tokens(&text, project_config).collect();
    let sounds = marks.iter().filter(|mark| **mark).count();
    marks.first() == Some(&true) || marks.last() == Some(&true) || sounds * 2 > marks.len()
}
pub fn is_laughter(text: &str) -> bool {
    let t = unheld(&sound_form(text));
    !t.is_empty() && is(&LAUGHTER, &t)
}
fn is_voice_without_words(token: &str) -> bool {
    is(&VOCALIZATION, token) || response(&unheld(token))
}
pub fn is_nonlexical(text: &str) -> bool {
    let t = tokens(text);
    !t.is_empty() && t.iter().all(|s| is_voice_without_words(s))
}
fn is_short_assent(text: &str) -> bool {
    let t = tokens(text);
    !t.is_empty()
        && t.iter()
            .all(|s| ["うん", "うんうん", "ううん"].contains(&unheld(s).as_str()))
}
pub(super) fn has_project_sound(text: &str, project_config: &ProjectConfig) -> bool {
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
    fn classifies_sound_tokens_and_mixed_phrases() {
        use super::{classify_sound, SoundKind};
        let config = Default::default();
        for (text, kind) in [
            ("……", SoundKind::None),
            ("窓を開けよう", SoundKind::Words),
            ("すぅ", SoundKind::Performed),
            ("ふふ", SoundKind::Performed),
            ("けほっ", SoundKind::Cough),
            ("ごくん", SoundKind::Swallow),
            ("はい", SoundKind::Response),
            ("ごくん、けほっ、ふぅ", SoundKind::Cough),
            ("窓を開けよう、けほっ", SoundKind::Words),
        ] {
            assert_eq!(classify_sound(text, &config), kind, "{text}");
        }
    }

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
