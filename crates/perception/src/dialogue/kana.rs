use otohane_plan::text::is_python_whitespace;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone, Debug, PartialEq)]
pub struct KanaAxes {
    pub surface: String,
    pub pronunciation: String,
}

impl KanaAxes {
    pub(super) fn distances(&self, other: &Self) -> (f64, f64) {
        (
            normalized_distance(&self.surface, &other.surface),
            normalized_distance(&self.pronunciation, &other.pronunciation),
        )
    }

    pub fn mean_distance(&self, other: &Self) -> f64 {
        let (surface, pronunciation) = self.distances(other);
        (surface + pronunciation) / 2.0
    }

    pub(crate) fn max_distance(&self, other: &Self) -> f64 {
        let (surface, pronunciation) = self.distances(other);
        surface.max(pronunciation)
    }
}

#[derive(Clone, PartialEq)]
pub struct CountedAxes {
    axes: KanaAxes,
    surface_len: usize,
    pronunciation_len: usize,
}

impl CountedAxes {
    pub fn new(text: &str) -> Self {
        let axes = kana_axes(text);
        Self {
            surface_len: axes.surface.chars().count(),
            pronunciation_len: axes.pronunciation.chars().count(),
            axes,
        }
    }

    pub fn axes(&self) -> &KanaAxes {
        &self.axes
    }

    pub fn surface_len(&self) -> usize {
        self.surface_len
    }

    pub(super) fn pronunciation_len(&self) -> usize {
        self.pronunciation_len
    }

    pub fn mean_floor(&self, other: &Self) -> f64 {
        fn floor(a: usize, b: usize) -> f64 {
            let longer = a.max(b);
            if longer == 0 {
                0.0
            } else {
                a.abs_diff(b) as f64 / longer as f64
            }
        }
        (floor(self.surface_len, other.surface_len)
            + floor(self.pronunciation_len, other.pronunciation_len))
            / 2.0
    }
}

fn hiragana(c: char) -> char {
    if ('ァ'..='ヶ').contains(&c) {
        char::from_u32(c as u32 - 0x60).unwrap_or(c)
    } else {
        c
    }
}

const PHRASE_PUNCTUATION: &str = "　、。,.!?！？・…〜～♡♥「」『』（）()【】[]<>＜＞-";

fn enlarge_small_kana(c: char) -> char {
    match c {
        'ぁ' => 'あ',
        'ぃ' => 'い',
        'ぅ' => 'う',
        'ぇ' => 'え',
        'ぉ' => 'お',
        'っ' => 'つ',
        'ゃ' => 'や',
        'ゅ' => 'ゆ',
        'ょ' => 'よ',
        'ゎ' => 'わ',
        _ => c,
    }
}

pub fn kana_axes(text: &str) -> KanaAxes {
    let surface: String = text
        .nfkc()
        .filter(|&c| !is_python_whitespace(c) && !PHRASE_PUNCTUATION.contains(c) && c != 'ー')
        .collect();
    let pronunciation = surface
        .chars()
        .map(hiragana)
        .nfd()
        .filter(|c| !matches!(c, '\u{3099}' | '\u{309a}'))
        .nfc()
        .map(enlarge_small_kana)
        .collect();
    KanaAxes {
        surface,
        pronunciation,
    }
}

pub(super) fn sound_form(text: &str) -> String {
    let mut out = String::new();
    for c in text.nfkc().map(hiragana) {
        if c == '\u{3099}' || c == '\u{309a}' {
            if out.ends_with(' ') {
                out.pop();
            }
            continue;
        }
        out.push(c);
    }
    out
}

fn vowel(kana: char) -> Option<char> {
    Some(match kana {
        'あ' | 'ぁ' | 'か' | 'が' | 'さ' | 'ざ' | 'た' | 'だ' | 'な' | 'は' | 'ば' | 'ぱ'
        | 'ま' | 'や' | 'ゃ' | 'ら' | 'わ' | 'ゎ' | 'ゕ' => 'あ',
        'い' | 'ぃ' | 'き' | 'ぎ' | 'し' | 'じ' | 'ち' | 'ぢ' | 'に' | 'ひ' | 'び' | 'ぴ'
        | 'み' | 'り' | 'ゐ' => 'い',
        'う' | 'ぅ' | 'く' | 'ぐ' | 'す' | 'ず' | 'つ' | 'づ' | 'ぬ' | 'ふ' | 'ぶ' | 'ぷ'
        | 'む' | 'ゆ' | 'ゅ' | 'る' | 'ゔ' => 'う',
        'え' | 'ぇ' | 'け' | 'げ' | 'せ' | 'ぜ' | 'て' | 'で' | 'ね' | 'へ' | 'べ' | 'ぺ'
        | 'め' | 'れ' | 'ゑ' | 'ゖ' => 'え',
        'お' | 'ぉ' | 'こ' | 'ご' | 'そ' | 'ぞ' | 'と' | 'ど' | 'の' | 'ほ' | 'ぼ' | 'ぽ'
        | 'も' | 'よ' | 'ょ' | 'ろ' | 'を' => 'お',
        _ => return None,
    })
}

pub fn reading_kana(text: &str) -> Option<String> {
    let mut kana = String::new();
    for c in text.nfkc().map(hiragana) {
        match c {
            'ー' => kana.push(vowel(kana.chars().next_back()?)?),
            'ぁ'..='ゖ' => kana.push(c),
            _ if is_python_whitespace(c)
                || PHRASE_PUNCTUATION.contains(c)
                || "♪―—–".contains(c) => {}
            _ => return None,
        }
    }
    (!kana.is_empty()).then_some(kana)
}

/// Comparison key for coverage only; unlike `kana_axes`, preserves voicing.
pub fn coverage_reading_key(reading: &str) -> String {
    let mut key = String::new();
    let mut previous_vowel = None;
    for c in reading.chars().filter(|&c| c != 'っ') {
        let c = enlarge_small_kana(c);
        if matches!(c, 'あ' | 'い' | 'う' | 'え' | 'お')
            && (previous_vowel == Some(c) || (previous_vowel == Some('お') && c == 'う'))
        {
            continue;
        }
        key.push(c);
        previous_vowel = vowel(c);
    }
    key
}

pub fn fold_text(text: &str) -> String {
    kana_axes(text).pronunciation
}

pub fn normalized_distance(left: &str, right: &str) -> f64 {
    if left == right {
        return 0.0;
    }
    let left: Vec<_> = left.chars().collect();
    let right: Vec<_> = right.chars().collect();
    let size = left.len().max(right.len());
    let mut row: Vec<usize> = (0..=right.len()).collect();
    for (index, a) in left.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = index + 1;
        for (column, b) in right.iter().enumerate() {
            let above = row[column + 1];
            row[column + 1] = (row[column] + 1)
                .min(above + 1)
                .min(diagonal + usize::from(a != b));
            diagonal = above;
        }
    }
    row[right.len()] as f64 / size as f64
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn retake_and_repeat_distances_use_different_axis_rules() {
        let kana = CountedAxes::new("カナ");
        let reading = CountedAxes::new("かな");
        let empty = CountedAxes::new("ー");
        assert_eq!(kana.axes().mean_distance(reading.axes()), 0.5);
        assert_eq!(kana.axes().max_distance(reading.axes()), 1.0);
        assert_eq!(kana.mean_floor(&reading), 0.0);
        assert_eq!(empty.mean_floor(&empty), 0.0);
        assert_eq!(kana.mean_floor(&empty), 1.0);
    }

    #[test]
    fn basics() {
        let a = kana_axes(" 漢字・ガャー ");
        assert_eq!(a.surface, "漢字ガャ");
        assert_eq!(a.pronunciation, "漢字かや");
        assert_eq!(fold_text("ガャー"), "かや");
        assert_eq!(reading_kana("おはよう。"), Some("おはよう".into()));
        assert_eq!(reading_kana("ｺｰﾄ"), reading_kana("こおと"));
        assert_eq!(reading_kana("コート").as_deref(), Some("こおと"));
        assert_ne!(reading_kana("コート"), reading_kana("コト"));
        assert_eq!(
            reading_kana("ティー、キュー").as_deref(),
            Some("てぃいきゅう")
        );
        assert_eq!(reading_kana("ー"), None);
        assert_eq!(reading_kana("漢字"), None);
        assert_eq!(normalized_distance("かな", "かに"), 0.5);
    }
}
