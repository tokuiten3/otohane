use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, PartialEq)]
pub struct ScriptLine {
    pub line: usize,
    pub text: String,
    pub kana: String,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NormalizedTranscript {
    pub text: String,
    pub times: Vec<f64>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SourceSegment {
    pub t0: f64,
    pub t1: f64,
    pub off_s: f64,
    pub n: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignmentSummary {
    pub n_win: usize,
    pub n_matched: usize,
    pub n_gated: usize,
    pub ncc_median: f64,
    pub n_segments: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DuplicateItem {
    pub seg_pair: [usize; 2],
    pub overlap_s: f64,
    pub t_a: f64,
    pub t_b: f64,
    pub raw_t: f64,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JunctionItem {
    pub t: f64,
    pub trans_s: [f64; 2],
    pub click_at: f64,
    pub raw_t: f64,
    pub raw_t_after: f64,
    pub jump_s: f64,
    pub click: f64,
    pub level_db: f64,
    pub floor_db: f64,
    pub ncc_a: f64,
    pub ncc_b: f64,
    pub nwin_a: usize,
    pub nwin_b: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LineItem {
    #[serde(rename = "L")]
    pub line: usize,
    pub nkana: usize,
    #[serde(rename = "final")]
    pub final_score: f64,
    #[serde(rename = "raw")]
    pub raw_score: f64,
    pub final_t: Option<[f64; 2]>,
    pub raw_t: Option<[f64; 2]>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_local: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_local: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub final_local_t: Option<Option<[f64; 2]>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_local_t: Option<Option<[f64; 2]>>,
    pub final_s: f64,
    pub raw_s: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_used_by_final_frac: Option<Option<f64>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub raw_take: Option<String>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct TakeBaseline {
    pub answer_id: String,
    pub spans: Vec<[f64; 2]>,
}
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct LineStatistics {
    pub n_lines: usize,
    pub char_match_final: f64,
    pub char_match_raw: f64,
    pub n_low_final: usize,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AlignmentMetrics {
    pub m2: Vec<DuplicateItem>,
    pub m5: Vec<JunctionItem>,
    pub junc: Vec<JunctionItem>,
    pub align: AlignmentSummary,
    pub segments: Vec<SourceSegment>,
}
