mod matching;
mod program;
mod source;
#[cfg(test)]
mod tests;

pub use program::{detect_from_program, ProgramUtterance};
pub use source::{detect_from_source, Observation};

use serde::{Deserialize, Serialize};

use super::{Line, ReviewKind};

const MIN_MORA: usize = 2;
const MAX_MORA: usize = 3;
const SEAM_WINDOW_MS: u32 = 2_000;

fn window_frames(rate: u32) -> i64 {
    i64::from(rate) * i64::from(SEAM_WINDOW_MS) / 1000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confidence {
    Confirmed,
    Candidate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceKind {
    SourceReadings,
    ProgramAsr,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Evidence {
    pub kind: EvidenceKind,
    pub observations: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShortDuplicate {
    pub id: String,
    pub confidence: Confidence,

    pub reading: String,
    pub mora: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kana: Option<[usize; 2]>,
    pub seam_source: [i64; 2],
    pub seam_program: [i64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_source: Option<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_source: Option<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub left_program: Option<[i64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub right_program: Option<[i64; 2]>,
    pub evidence: Vec<Evidence>,
    #[serde(skip)]
    pub observations: Vec<usize>,
}

impl ShortDuplicate {
    pub fn kind(&self) -> ReviewKind {
        match self.confidence {
            Confidence::Confirmed => ReviewKind::ShortDuplicate,
            Confidence::Candidate => ReviewKind::ShortDuplicateCandidate,
        }
    }

    pub fn note(&self) -> String {
        match self.confidence {
            Confidence::Confirmed => format!(
                "不連続な継ぎ目の前後で台本の同じ {} モーラ「{}」が重複しています",
                self.mora, self.reading
            ),
            Confidence::Candidate => format!(
                "不連続な継ぎ目の前後で同じ {} モーラ「{}」の反復が疑われます。継ぎ目の前後を聴いて台本と照合してください",
                self.mora, self.reading
            ),
        }
    }

    pub fn source(&self) -> [i64; 2] {
        self.right_source
            .or(self.left_source)
            .unwrap_or(self.seam_source)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ClipFrames {
    pub source: [i64; 2],
    pub program: [i64; 2],
}

fn discontinuous(left: &ClipFrames, right: &ClipFrames) -> bool {
    left.source[1] != right.source[0]
        && (left.source[0] >= right.source[1] || right.source[0] >= left.source[1])
}

fn finding(
    lines: &[Line<'_>],
    pair: &[ClipFrames],
    confidence: Confidence,
    reading: &[char],
    position: Option<(usize, [usize; 2])>,
) -> ShortDuplicate {
    let mora = reading.len();
    let reading: String = reading.iter().collect();
    let source = [pair[0].source[1], pair[1].source[0]];
    let program = [pair[0].program[1], pair[1].program[0]];
    ShortDuplicate {
        id: format!(
            "{}.{}.{}.{}",
            ReviewKind::ShortDuplicate.as_str(),
            source[0],
            source[1],
            program[0]
        ),
        confidence,
        reading,
        mora,
        line: position.map(|(line, _)| lines[line].id.to_owned()),
        kana: position.map(|(_, kana)| kana),
        seam_source: source,
        seam_program: program,
        left_source: None,
        right_source: None,
        left_program: None,
        right_program: None,
        evidence: Vec::new(),
        observations: Vec::new(),
    }
}
