use super::EventAnchor;
use crate::invalid;
use otohane_foundation::config::CastMember;
use otohane_plan::text::is_python_whitespace;
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use unicode_normalization::UnicodeNormalization;

pub const SCRIPT_SCHEMA_VERSION: &str = "otohane.script.v1";
pub const SCRIPT_INSPECT_SCHEMA_VERSION: &str = "otohane.script-inspect.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptMode {
    U2,
    U2m,
}

impl ScriptMode {
    pub(crate) fn for_speaker_count(count: usize) -> Self {
        if count >= 2 {
            Self::U2m
        } else {
            Self::U2
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InspectCastMember {
    pub display_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub acting: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InspectRawLine {
    pub line_no: usize,
    pub kind: &'static str,
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InspectBinaural {
    pub angle: u16,
    pub distance_m: f64,
    pub voice: &'static str,
    pub overlap_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InspectRubySpan {
    pub base_start: usize,
    pub base_end: usize,
    pub reading: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InspectCue {
    pub codepoint_offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum SeAction {
    Once,
    StreamStart { stream: String },
    StreamStop { stream: String },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InspectSeEvent {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    pub label: String,
    #[serde(flatten)]
    pub action: SeAction,
    pub at: EventAnchor,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    pub mode: &'static str,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct InspectUtterance {
    pub id: String,
    pub display_no: usize,
    pub speaker: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binaural: Option<InspectBinaural>,
    pub transition: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_hint_sec: Option<u64>,
    pub ruby_spans: Vec<InspectRubySpan>,
    pub cues: BTreeMap<String, InspectCue>,
    pub role: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    pub se_events: Vec<InspectSeEvent>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ScriptInspectDocument {
    pub schema: String,
    pub mode: ScriptMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub cast: BTreeMap<String, InspectCastMember>,
    pub raw_lines: Vec<InspectRawLine>,
    pub timeline: Vec<Value>,
}

impl ScriptInspectDocument {
    pub fn to_json(&self) -> io::Result<Value> {
        serde_json::to_value(self).map_err(invalid)
    }

    pub(crate) fn into_compiled(self) -> Value {
        let mut compiled = json!({
            "schema": SCRIPT_SCHEMA_VERSION,
            "variant": "recording",
            "track": self.track,
            "title": self.title,
            "cast": self.cast,
        });
        compiled["timeline"] = Value::Array(self.timeline);
        compiled
    }
}

pub fn parse_japanese_binaural_prefix(input: &str) -> Option<(InspectBinaural, &str)> {
    let after_open = input.strip_prefix('【')?;
    let (inner, rest) = after_open.split_once('】')?;
    let parts: Vec<&str> = inner.split('・').collect();
    let (pos_str, dist_str, voice, overlap_ok) = match parts.as_slice() {
        [pos, dist] => (*pos, *dist, "normal", false),
        [pos, dist, "重複可"] => (*pos, *dist, "normal", true),
        [pos, dist, voice_str] => (*pos, *dist, parse_voice_ja(voice_str)?, false),
        [pos, dist, voice_str, "重複可"] => (*pos, *dist, parse_voice_ja(voice_str)?, true),
        _ => return None,
    };
    let angle = match pos_str {
        "正面" => 0u16,
        "やや右" => 20u16,
        "右" => 90u16,
        "やや左" => 340u16,
        "左" => 270u16,
        _ => return None,
    };
    let distance_m = match dist_str {
        "密着" => 0.1,
        "近" => 0.3,
        "中" => 0.8,
        "遠" => 1.5,
        _ => return None,
    };
    Some((
        InspectBinaural {
            angle,
            distance_m,
            voice,
            overlap_ok,
        },
        rest,
    ))
}

fn parse_voice_ja(voice: &str) -> Option<&'static str> {
    match voice {
        "通常発声" => Some("normal"),
        "有声音囁き" => Some("voiced_whisper"),
        "無声音囁き" => Some("unvoiced_whisper"),
        _ => None,
    }
}

pub(crate) enum BracketedNote<'a> {
    TrackHeader,
    Performance,
    InvalidBinaural(&'a str),
}

pub(crate) fn classify_non_binaural_bracketed(line: &str) -> Option<BracketedNote<'_>> {
    let after_open = line.strip_prefix('【')?;
    let (inner, rest) = after_open.split_once('】')?;
    let rest_empty = trim_line(rest).is_empty();
    if rest_empty && inner.starts_with("トラック") {
        return Some(BracketedNote::TrackHeader);
    }
    if inner.contains('・') {
        return Some(BracketedNote::InvalidBinaural(inner));
    }
    if rest_empty {
        return Some(BracketedNote::Performance);
    }
    None
}

fn line_err(line_no: usize, detail: impl std::fmt::Display) -> io::Error {
    invalid(format!("{line_no}行: {detail}"))
}

pub(crate) fn trim_line(text: &str) -> &str {
    otohane_plan::text::trim_python_whitespace(text)
}

pub(crate) fn normalize_inline(text: &str) -> String {
    let mut collapsed = String::with_capacity(text.len());
    let mut in_space = false;
    for ch in text.chars() {
        if ch == ' ' || ch == '\t' {
            if !in_space {
                collapsed.push(' ');
                in_space = true;
            }
        } else {
            in_space = false;
            collapsed.push(ch);
        }
    }
    collapsed.nfc().collect()
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut iter = text.char_indices().peekable();
    while let Some((idx, ch)) = iter.next() {
        let is_break = matches!(
            ch,
            '\n' | '\r' | '\x0b' | '\x0c' | '\x1c'..='\x1e' | '\u{85}' | '\u{2028}' | '\u{2029}'
        );
        if is_break {
            if let Some(slice) = text.get(start..idx) {
                lines.push(slice);
            }
            let mut end = idx + ch.len_utf8();
            if ch == '\r' {
                if let Some(&(next_idx, '\n')) = iter.peek() {
                    iter.next();
                    end = next_idx + '\n'.len_utf8();
                }
            }
            start = end;
        }
    }
    if start < text.len() {
        if let Some(slice) = text.get(start..) {
            lines.push(slice);
        }
    }
    lines
}

pub(crate) fn numbered_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    split_lines(text)
        .into_iter()
        .enumerate()
        .map(|(index, raw)| match index {
            0 => (1, raw.strip_prefix('\u{feff}').unwrap_or(raw)),
            _ => (index + 1, raw),
        })
}

pub(super) enum TxtLine<'a> {
    Blank,
    Rule,
    TrackHeading(String, String),
    Acting(Option<&'a str>, &'a str),
    StandaloneSe(ParsedSe),
    StageDirection(&'a str),
    Section,
    SlashDirection(&'a str),
    Parenthesized(&'a str),
    Speech,
}

pub(super) fn classify_line<'a>(
    line: &'a str,
    cast: &Cast,
    line_no: usize,
    validate_owner: bool,
) -> io::Result<TxtLine<'a>> {
    if line.is_empty() {
        return Ok(TxtLine::Blank);
    }
    if is_rule_line(line) {
        return Ok(TxtLine::Rule);
    }
    if let Some((track, title)) = parse_track_heading(line) {
        return Ok(TxtLine::TrackHeading(track, title));
    }
    if let Some((speaker, body)) = parse_acting_line(line) {
        return Ok(TxtLine::Acting(speaker, body));
    }
    if let Some((se, rest)) = parse_se_tag_prefix(line, cast, line_no, validate_owner)? {
        if trim_line(rest).is_empty() {
            return Ok(TxtLine::StandaloneSe(se));
        }
    }
    if let Some(body) = parse_stage_direction_tag(line) {
        return Ok(TxtLine::StageDirection(body));
    }
    if cast.mode() == ScriptMode::U2 {
        if is_section_tag(line) {
            return Ok(TxtLine::Section);
        }
        if let Some(body) = line
            .strip_prefix("///")
            .or_else(|| line.strip_prefix("／／／"))
        {
            return Ok(TxtLine::SlashDirection(body));
        }
        if let Some(body) = strip_standalone_parenthesized(line) {
            return Ok(TxtLine::Parenthesized(body));
        }
    }
    Ok(TxtLine::Speech)
}

fn is_rule_line(text: &str) -> bool {
    let mut chars = text.chars();
    let is_rule = |c| matches!(c, '━' | '─' | '═' | '=' | '-' | '＝' | '―' | '～');
    chars.next().is_some_and(is_rule) && chars.next().is_some_and(is_rule) && chars.all(is_rule)
}

fn ascii_digits(text: &str) -> Option<String> {
    let digits: String = text
        .chars()
        .map(|c| match c {
            '０'..='９' => char::from(b'0' + (c as u32 - '０' as u32) as u8),
            _ => c,
        })
        .collect();
    (!digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit())).then_some(digits)
}

fn parse_positive_u64(text: &str) -> Option<u64> {
    ascii_digits(text)?.parse::<u64>().ok().filter(|&v| v > 0)
}

fn format_cue_digits(raw: &str) -> Option<String> {
    let digits = ascii_digits(if raw.is_empty() { "1" } else { raw })?;
    Some(format!("{:0>2}", digits.trim_start_matches('0')))
}

pub(crate) fn parse_track_heading(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("トラック")?;
    let (num_raw, title_raw) = rest.split_once(['：', ':'])?;
    let digits = ascii_digits(num_raw)?;
    let title = normalize_inline(trim_line(title_raw));
    if title.is_empty() {
        return None;
    }
    Some((format!("Tr{digits}"), title))
}

fn parse_simultaneous_start(line: &str, line_no: usize) -> io::Result<Option<Option<u64>>> {
    let Some(inner) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) else {
        return Ok(None);
    };
    if inner == "同時" {
        return Ok(Some(None));
    }
    let Some(rest) = inner.strip_prefix("同時") else {
        return Ok(None);
    };
    let trimmed = trim_line(rest);
    if trimmed.len() == rest.len() {
        return Ok(None);
    }
    let Some(dur_raw) = trimmed
        .strip_prefix("尺=")
        .and_then(|s| s.strip_suffix('秒'))
    else {
        return Err(line_err(line_no, "同時タグの尺指定が不正です"));
    };
    let sec = parse_positive_u64(dur_raw)
        .ok_or_else(|| line_err(line_no, "尺は1以上の整数秒で指定してください"))?;
    Ok(Some(Some(sec)))
}

pub(crate) fn parse_acting_line(line: &str) -> Option<(Option<&str>, &str)> {
    let inner = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))?;
    let (head, body) = inner.split_once([':', '：'])?;
    let head = head.trim();
    if head == "演技" {
        return Some((None, body));
    }
    let speaker = head.strip_prefix("演技 ")?.trim();
    if speaker.is_empty() {
        return None;
    }
    Some((Some(speaker), body))
}

pub(crate) fn parse_stage_direction_tag(line: &str) -> Option<&str> {
    let inner = line.strip_prefix('[').and_then(|s| s.strip_suffix(']'))?;
    let (head, body) = inner.split_once([':', '：'])?;
    (head.trim() == "ト書き").then_some(body)
}

pub(crate) fn is_section_tag(line: &str) -> bool {
    line.strip_prefix("[トラック")
        .and_then(|inner| inner.strip_suffix(']'))
        .is_some_and(|body| body.contains('/'))
}

pub(crate) fn strip_standalone_parenthesized(line: &str) -> Option<&str> {
    let (open, close) = if line.starts_with('（') && line.ends_with('）') {
        ('（', '）')
    } else if line.starts_with('(') && line.ends_with(')') {
        ('(', ')')
    } else {
        return None;
    };
    let mut depth = 0usize;
    let last_byte = line.len().saturating_sub(close.len_utf8());
    for (idx, ch) in line.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.checked_sub(1)?;
            if depth == 0 && idx != last_byte {
                return None;
            }
        }
    }
    if depth != 0 {
        return None;
    }
    line.strip_prefix(open)?.strip_suffix(close)
}

#[derive(Clone, Debug)]
pub(crate) struct ParsedSe {
    pub(crate) is_gap: bool,
    pub(crate) anchor_id: Option<String>,
    pub(crate) label: String,
    pub(crate) action: SeAction,
    pub(crate) owner: Option<String>,
}

impl ParsedSe {
    fn into_event(self, at: EventAnchor, mode: &'static str) -> InspectSeEvent {
        InspectSeEvent {
            id: String::new(),
            anchor_id: self.anchor_id,
            label: self.label,
            action: self.action,
            at,
            owner: self.owner,
            pan: None,
            mode,
        }
    }
}

fn split_continuous_suffix<'a>(label: &'a str, suffix: &str) -> Option<&'a str> {
    let rest = label.strip_suffix(suffix)?;
    Some(trim_line(
        rest.trim_end_matches(['、', ',', '，', ' ', '\t']),
    ))
}

fn is_invalid_se_meta_char(c: char) -> bool {
    is_python_whitespace(c)
        || c.is_control()
        || matches!(
            c,
            '@' | '＠' | '#' | '＃' | '(' | ')' | '（' | '）' | '[' | ']' | '{' | '}' | ':' | '：'
        )
}

fn strip_se_keyword(head: &str) -> Option<&str> {
    for fullwidth in ["ＳＥ", "ｓｅ", "Ｓｅ", "ｓＥ"] {
        if let Some(rest) = head.strip_prefix(fullwidth) {
            return Some(rest);
        }
    }
    head.get(..2)
        .filter(|prefix| prefix.eq_ignore_ascii_case("SE"))
        .and_then(|_| head.get(2..))
}

pub(crate) fn is_valid_anchor_id(anchor: &str) -> bool {
    !anchor.is_empty()
        && anchor
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

pub(crate) fn parse_se_tag_prefix<'a>(
    input: &'a str,
    cast: &Cast,
    line_no: usize,
    validate_owner: bool,
) -> io::Result<Option<(ParsedSe, &'a str)>> {
    let Some(after_open) = input.strip_prefix('[') else {
        return Ok(None);
    };
    let Some((inner, after_bracket)) = after_open.split_once(']') else {
        return Ok(None);
    };
    let Some((head_raw, label_part)) = inner.split_once([':', '：']) else {
        return Ok(None);
    };
    let head = trim_line(head_raw);
    let Some(meta) = strip_se_keyword(head) else {
        return Ok(None);
    };
    let (is_gap, meta) = if let Some(rest) = meta
        .strip_prefix("(間)")
        .or_else(|| meta.strip_prefix("（間）"))
    {
        (true, rest)
    } else {
        (false, meta)
    };
    let (raw_owner, raw_stream) = if meta.is_empty() {
        (None, None)
    } else if let Some(after_at) = meta.strip_prefix('@').or_else(|| meta.strip_prefix('＠')) {
        if let Some((owner_part, stream_part)) = after_at.split_once(['#', '＃']) {
            (Some(owner_part), Some(stream_part))
        } else {
            (Some(after_at), None)
        }
    } else if let Some(stream_part) = meta.strip_prefix('#').or_else(|| meta.strip_prefix('＃')) {
        (None, Some(stream_part))
    } else {
        return Err(line_err(line_no, format!("不正な SE タグ見出し: {head}")));
    };
    if raw_owner.is_some_and(|o| o.is_empty() || o.chars().any(is_invalid_se_meta_char)) {
        return Err(line_err(line_no, "SE の @話者 指定が空または不正です"));
    }
    if raw_stream.is_some_and(|s| s.is_empty() || s.chars().any(is_invalid_se_meta_char)) {
        return Err(line_err(line_no, "SE の #stream 指定が空または不正です"));
    }
    let owner = raw_owner
        .map(|raw| match cast.resolve(raw) {
            Some(id) => Ok(id.to_owned()),
            None if validate_owner => Err(line_err(line_no, format!("未登録 SE owner: {raw}"))),
            None => Ok(raw.to_owned()),
        })
        .transpose()?;
    let label = normalize_inline(trim_line(label_part));
    if label.is_empty() {
        return Err(line_err(line_no, "SE ラベルが空です"));
    }
    let (anchor_id, rest) = if let Some(after_brace) = after_bracket.strip_prefix('{') {
        let Some((brace_inner, tail)) = after_brace.split_once('}') else {
            return Err(line_err(line_no, "未閉鎖の SE 属性 {id=...}"));
        };
        let Some(anchor_raw) = brace_inner.strip_prefix("id=") else {
            return Err(line_err(
                line_no,
                format!("未対応の SE 属性 {{{brace_inner}}}"),
            ));
        };
        if !is_valid_anchor_id(anchor_raw) {
            return Err(line_err(
                line_no,
                format!("不正な SE アンカー ID: {anchor_raw}"),
            ));
        }
        (Some(anchor_raw.to_owned()), tail)
    } else {
        (None, after_bracket)
    };
    let continued = if raw_stream.is_some() && label == "停止" {
        Some((label.as_str(), true))
    } else if let Some(base) = split_continuous_suffix(&label, "停止") {
        Some((base, true))
    } else if let Some(base) = split_continuous_suffix(&label, "以降") {
        Some((base, false))
    } else {
        raw_stream.map(|_| (label.as_str(), false))
    };
    let (label, action) = match continued {
        None => (label, SeAction::Once),
        Some(("", _)) => return Err(line_err(line_no, "継続 SE のラベルが空です")),
        Some((base, stops)) => {
            let stream = raw_stream.unwrap_or(base).to_owned();
            let action = if stops {
                SeAction::StreamStop { stream }
            } else {
                SeAction::StreamStart { stream }
            };
            (base.to_owned(), action)
        }
    };
    Ok(Some((
        ParsedSe {
            is_gap,
            anchor_id,
            label,
            action,
            owner,
        },
        rest,
    )))
}

#[derive(Clone)]
enum Voice {
    Solo(String),
    Bed(String),
    Parallel {
        speaker: String,
        role: &'static str,
        cue: Option<String>,
    },
    Unison {
        speakers: Vec<String>,
        spoken: bool,
    },
}

impl Voice {
    fn speakers(&self) -> &[String] {
        match self {
            Self::Solo(speaker) | Self::Bed(speaker) | Self::Parallel { speaker, .. } => {
                std::slice::from_ref(speaker)
            }
            Self::Unison { speakers, .. } => speakers,
        }
    }
}

#[derive(Clone)]
enum Turn {
    Idle,
    Dangling,
    Open(Voice),
}

impl Turn {
    fn awaits_speech(&self) -> bool {
        match self {
            Self::Idle | Self::Open(Voice::Solo(_)) => false,
            Self::Dangling | Self::Open(Voice::Bed(_) | Voice::Parallel { .. }) => true,
            Self::Open(Voice::Unison { spoken, .. }) => !spoken,
        }
    }
}

struct Modifiers {
    transition: &'static str,
    duration_hint_sec: Option<u64>,
}

impl Default for Modifiers {
    fn default() -> Self {
        Self {
            transition: "normal",
            duration_hint_sec: None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BedChange {
    Start,
    Stop,
    Switch,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HeaderPrefix {
    Plain,
    Parallel(&'static str),
    Bed(BedChange),
}

enum Opening {
    Voice(Voice),
    Bed(BedChange, Vec<String>),
}

struct SpeakerHeader {
    opening: Opening,
    modifiers: Modifiers,
}

fn is_speaker_like_header(header: &str) -> bool {
    !header.is_empty()
        && header
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '＋' | '_' | '＆' | '(' | ')' | '・'))
}

fn parse_speaker_header(
    header_raw: &str,
    cast: &Cast,
    line_no: usize,
) -> io::Result<Option<SpeakerHeader>> {
    let header = header_raw.trim_end();
    let (prefix, mut rest) = if let Some(r) = header.strip_prefix("＋(裏・以降)") {
        (HeaderPrefix::Bed(BedChange::Start), r)
    } else if let Some(r) = header.strip_prefix("＋(裏・停止)") {
        (HeaderPrefix::Bed(BedChange::Stop), r)
    } else if let Some(r) = header.strip_prefix("＋(裏・切替)") {
        (HeaderPrefix::Bed(BedChange::Switch), r)
    } else if let Some(r) = header.strip_prefix("＋(裏)") {
        (HeaderPrefix::Parallel("overlay"), r)
    } else if let Some(r) = header.strip_prefix('＋') {
        (HeaderPrefix::Parallel("peer"), r)
    } else {
        (HeaderPrefix::Plain, header)
    };
    let mut cue = None;
    if let Some(after_cue) = rest.strip_prefix("[＊") {
        if let Some((digits_raw, tail)) = after_cue.split_once(']') {
            let number = format_cue_digits(digits_raw)
                .ok_or_else(|| line_err(line_no, "開始アンカー番号が不正です"))?;
            cue = Some(format!("cue_{number}"));
            rest = tail;
        }
    }
    let mut transition: Option<&'static str> = None;
    let mut duration_hint_sec: Option<u64> = None;
    let mut has_modifiers = false;
    while let Some(before_close) = rest.strip_suffix(']') {
        let Some((before_open, tag_inner)) = before_close.rsplit_once('[') else {
            break;
        };
        if let Some(conn) = tag_inner.strip_prefix("接続=") {
            if transition.is_some() {
                return Err(line_err(line_no, "接続指定が重複しています"));
            }
            transition = Some(match conn {
                "被せ" => "overlap",
                "即" => "tight",
                _ => return Err(line_err(line_no, format!("未対応の接続指定: {conn}"))),
            });
            has_modifiers = true;
            rest = before_open;
        } else if let Some(dur_raw) = tag_inner
            .strip_prefix("尺=")
            .and_then(|s| s.strip_suffix('秒'))
        {
            if duration_hint_sec.is_some() {
                return Err(line_err(line_no, "尺指定が重複しています"));
            }
            let sec = parse_positive_u64(dur_raw)
                .ok_or_else(|| line_err(line_no, "尺は1以上の整数秒で指定してください"))?;
            duration_hint_sec = Some(sec);
            has_modifiers = true;
            rest = before_open;
        } else {
            break;
        }
    }
    let name_expr = rest.trim_end();
    let has_header_syntax = prefix != HeaderPrefix::Plain || cue.is_some() || has_modifiers;
    let is_known =
        cast.id_by_name.contains_key(name_expr) || name_expr == "二人" || name_expr.contains('＆');
    if !is_known {
        if has_header_syntax || is_speaker_like_header(name_expr) {
            return Err(line_err(line_no, format!("未登録話者 {header}")));
        }
        return Ok(None);
    }
    let speakers: Vec<String> = if name_expr == "二人" {
        if cast.members.len() != 2 {
            return Err(line_err(line_no, "未登録のユニゾン話者"));
        }
        cast.members.keys().cloned().collect()
    } else {
        name_expr
            .split('＆')
            .map(|part| {
                cast.id_by_name
                    .get(part)
                    .cloned()
                    .ok_or_else(|| line_err(line_no, "未登録のユニゾン話者"))
            })
            .collect::<io::Result<Vec<_>>>()?
    };
    let unique: BTreeSet<&str> = speakers.iter().map(String::as_str).collect();
    if unique.len() != speakers.len() {
        return Err(line_err(line_no, "自己重ね"));
    }
    if cue.is_some() && !matches!(prefix, HeaderPrefix::Parallel(_)) {
        return Err(line_err(line_no, "並走の話者指定が必要です"));
    }
    let opening = match prefix {
        HeaderPrefix::Bed(change) => Opening::Bed(change, speakers),
        HeaderPrefix::Parallel(role) => {
            let Ok([speaker]) = <[String; 1]>::try_from(speakers) else {
                return Err(line_err(line_no, "並走の対象は1話者です"));
            };
            Opening::Voice(Voice::Parallel { speaker, role, cue })
        }
        HeaderPrefix::Plain => Opening::Voice(match <[String; 1]>::try_from(speakers) {
            Ok([speaker]) => Voice::Solo(speaker),
            Err(speakers) => Voice::Unison {
                speakers,
                spoken: false,
            },
        }),
    };
    Ok(Some(SpeakerHeader {
        opening,
        modifiers: Modifiers {
            transition: transition.unwrap_or("normal"),
            duration_hint_sec,
        },
    }))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExplicitRubyAhead {
    None,
    Valid,
    EmptyBase,
    UnclosedTagInBase,
}

fn is_valid_ruby_reading(reading: &str) -> bool {
    !reading.is_empty() && !reading.contains('《')
}

fn strip_escape(cursor: &str) -> Option<(char, &str)> {
    let rest = cursor.strip_prefix('\\')?;
    [':', '：', '[']
        .into_iter()
        .find_map(|escaped| Some((escaped, rest.strip_prefix(escaped)?)))
}

fn classify_explicit_ruby_ahead(rest: &str) -> ExplicitRubyAhead {
    let mut has_base = false;
    let mut cursor = rest;
    while let Some(ch) = cursor.chars().next() {
        if let Some((_, after)) = strip_escape(cursor) {
            has_base = true;
            cursor = after;
        } else if let Some(after_open) = cursor.strip_prefix('《') {
            return match after_open.split_once('》') {
                Some((reading, _)) if is_valid_ruby_reading(reading) => {
                    if has_base {
                        ExplicitRubyAhead::Valid
                    } else {
                        ExplicitRubyAhead::EmptyBase
                    }
                }
                _ => ExplicitRubyAhead::None,
            };
        } else if let Some(after_open) = cursor.strip_prefix('[') {
            let Some((_, after_close)) = after_open.split_once(']') else {
                return if after_open.contains('《') && after_open.contains('》') {
                    ExplicitRubyAhead::UnclosedTagInBase
                } else {
                    ExplicitRubyAhead::None
                };
            };
            cursor = after_close
                .strip_prefix('{')
                .and_then(|attribute| attribute.split_once('}'))
                .map_or(after_close, |(_, after_attribute)| after_attribute);
        } else if matches!(ch, '｜' | '》' | ']') {
            return ExplicitRubyAhead::None;
        } else {
            has_base = true;
            cursor = cursor.get(ch.len_utf8()..).unwrap_or("");
        }
    }
    ExplicitRubyAhead::None
}

fn find_kanji_run_start(text: &str, min_start: usize) -> Option<usize> {
    let total = text.chars().count();
    let clamped_min = min_start.min(total);
    let tail: Vec<char> = text.chars().skip(clamped_min).collect();
    let run = tail
        .iter()
        .rev()
        .take_while(|&&c| matches!(c, '\u{3400}'..='\u{9fff}' | '々'))
        .count();
    (run > 0).then(|| total - run)
}

fn has_embedded_speaker_header(plain: &str, cast: &Cast) -> bool {
    for (idx, ch) in plain.char_indices() {
        if ch != ':' && ch != '：' {
            continue;
        }
        let Some(before) = plain.get(..idx) else {
            continue;
        };
        let trimmed = before.trim_end_matches(is_python_whitespace);
        for name in cast.id_by_name.keys() {
            if let Some(prefix) = trimmed.strip_suffix(name.as_str()) {
                if prefix.is_empty()
                    || prefix
                        .chars()
                        .next_back()
                        .is_some_and(|c| !c.is_alphanumeric() && c != '_')
                {
                    return true;
                }
            }
        }
    }
    false
}

pub(crate) struct ParsedSpeech {
    pub(crate) text: String,
    pub(crate) ruby_spans: Vec<InspectRubySpan>,
    pub(crate) cues: BTreeMap<String, InspectCue>,
    pub(crate) se_events: Vec<InspectSeEvent>,
}

pub(crate) fn build_reading_map(
    text: &str,
    ruby_spans: &[InspectRubySpan],
) -> Option<super::ReadingMap> {
    if ruby_spans.is_empty() {
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut mapped = String::new();
    let mut coordinates = Vec::new();
    let mut cursor = 0usize;
    for span in ruby_spans {
        if span.base_start < cursor
            || span.base_end <= span.base_start
            || span.base_end > chars.len()
        {
            return None;
        }
        for (i, &c) in chars.iter().enumerate().take(span.base_start).skip(cursor) {
            mapped.push(c);
            coordinates.push((i, i + 1));
        }
        for c in span.reading.chars() {
            mapped.push(c);
            coordinates.push((span.base_start, span.base_end));
        }
        cursor = span.base_end;
    }
    for (i, &c) in chars.iter().enumerate().skip(cursor) {
        mapped.push(c);
        coordinates.push((i, i + 1));
    }
    Some((mapped, coordinates))
}

pub(crate) fn parse_speech(
    body: &str,
    cast: &Cast,
    line_no: usize,
    validate_se_owner: bool,
) -> io::Result<ParsedSpeech> {
    let mut text = String::new();
    let mut plain = String::new();
    let mut ruby_start: Option<usize> = None;
    let mut min_implicit_start = 0usize;
    let mut ruby_spans: Vec<InspectRubySpan> = Vec::new();
    let mut cues: BTreeMap<String, InspectCue> = BTreeMap::new();
    let mut raw_events: Vec<(usize, ParsedSe)> = Vec::new();
    let mut cursor = body;

    while let Some(ch) = cursor.chars().next() {
        if let Some((escaped, rest)) = strip_escape(cursor) {
            text.push(escaped);
            plain.push('\0');
            cursor = rest;
            continue;
        }
        if let Some(rest) = cursor.strip_prefix('｜') {
            match classify_explicit_ruby_ahead(rest) {
                ExplicitRubyAhead::Valid => {
                    ruby_start = Some(normalize_inline(&text).chars().count());
                    plain.push('\0');
                    cursor = rest;
                    continue;
                }
                ExplicitRubyAhead::EmptyBase => {
                    return Err(line_err(line_no, "ルビ親文字がありません"));
                }
                ExplicitRubyAhead::UnclosedTagInBase => {
                    return Err(line_err(line_no, "ルビ親文字内の '[' が閉じていません"));
                }
                ExplicitRubyAhead::None => {}
            }
        }
        if let Some((reading, rest)) = cursor
            .strip_prefix('《')
            .and_then(|after_open| after_open.split_once('》'))
            .filter(|(reading, _)| is_valid_ruby_reading(reading))
        {
            let normalized = normalize_inline(&text);
            let offset = normalized.chars().count();
            let start = ruby_start
                .take()
                .or_else(|| find_kanji_run_start(&normalized, min_implicit_start))
                .filter(|&start| start < offset)
                .ok_or_else(|| line_err(line_no, "ルビ親文字がありません"))?;
            ruby_spans.push(InspectRubySpan {
                base_start: start,
                base_end: offset,
                reading: reading.nfc().collect(),
            });
            min_implicit_start = offset;
            plain.push('\0');
            cursor = rest;
            continue;
        }
        if let Some((inner, after_bracket)) = cursor
            .strip_prefix('[')
            .and_then(|after_open| after_open.split_once(']'))
        {
            let offset = normalize_inline(&text).chars().count();
            let unknown_tag = || line_err(line_no, format!("未登録タグ [{inner}]"));
            cursor = if let Some(cue_digits) = inner.strip_prefix('＊') {
                let number = format_cue_digits(cue_digits).ok_or_else(unknown_tag)?;
                let cue = InspectCue {
                    codepoint_offset: offset,
                };
                if cues.insert(format!("cue_{number}"), cue).is_some() {
                    return Err(line_err(line_no, "開始アンカー重複"));
                }
                after_bracket
            } else {
                let (parsed_se, rest) =
                    parse_se_tag_prefix(cursor, cast, line_no, validate_se_owner)?
                        .ok_or_else(unknown_tag)?;
                if parsed_se.is_gap {
                    return Err(line_err(line_no, "間は独立行で指定してください"));
                }
                raw_events.push((offset, parsed_se));
                rest
            };
            min_implicit_start = offset;
            plain.push('\0');
            continue;
        }
        text.push(ch);
        plain.push(ch);
        cursor = cursor.get(ch.len_utf8()..).unwrap_or("");
    }

    if cast.mode() == ScriptMode::U2m && has_embedded_speaker_header(&plain, cast) {
        return Err(line_err(line_no, "台詞内の話者見出し"));
    }
    let normalized = normalize_inline(&text);
    let trimmed_text = trim_line(&normalized);
    if trimmed_text.is_empty() {
        return Err(line_err(line_no, "台詞本文が空です"));
    }
    let leading = normalized
        .chars()
        .take_while(|&c| is_python_whitespace(c))
        .count();
    let length = trimmed_text.chars().count();
    let clamp = |offset: usize| offset.saturating_sub(leading).min(length);
    for cue in cues.values_mut() {
        cue.codepoint_offset = clamp(cue.codepoint_offset);
    }
    for span in &mut ruby_spans {
        span.base_start = clamp(span.base_start);
        span.base_end = clamp(span.base_end);
        if span.base_end <= span.base_start {
            return Err(line_err(line_no, "ルビ親文字がありません"));
        }
    }
    let mut se_events = Vec::with_capacity(raw_events.len());
    for (idx, (offset, parsed)) in raw_events.into_iter().enumerate() {
        let clamped = clamp(offset);
        let at = if clamped == 0 {
            EventAnchor::Start
        } else if clamped == length {
            EventAnchor::End
        } else {
            let key = format!("se_cue_{}", idx + 1);
            cues.insert(
                key.clone(),
                InspectCue {
                    codepoint_offset: clamped,
                },
            );
            EventAnchor::Cue(key)
        };
        se_events.push(parsed.into_event(at, "inline"));
    }
    Ok(ParsedSpeech {
        text: trimmed_text.to_owned(),
        ruby_spans,
        cues,
        se_events,
    })
}

pub(crate) fn track_se_anchors<'a>(
    anchors: impl IntoIterator<Item = &'a String>,
    seen: &mut BTreeSet<String>,
    line_no: usize,
) -> io::Result<()> {
    for anchor in anchors {
        if !seen.insert(anchor.clone()) {
            return Err(line_err(
                line_no,
                format!("SE アンカー ID が重複しています: {anchor}"),
            ));
        }
    }
    Ok(())
}

fn track_se_streams<'a>(
    actions: impl IntoIterator<Item = &'a SeAction>,
    active: &mut BTreeSet<String>,
    line_no: usize,
) -> io::Result<()> {
    for action in actions {
        match action {
            SeAction::Once => {}
            SeAction::StreamStart { stream } => {
                if !active.insert(stream.clone()) {
                    return Err(line_err(
                        line_no,
                        format!("継続 SE ストリームが既に開始されています: {stream}"),
                    ));
                }
            }
            SeAction::StreamStop { stream } => {
                if !active.remove(stream) {
                    return Err(line_err(
                        line_no,
                        format!("未開始の継続 SE ストリーム停止: {stream}"),
                    ));
                }
            }
        }
    }
    Ok(())
}

struct UnisonLine {
    voices: BTreeMap<String, InspectUtterance>,
    se_events: Vec<InspectSeEvent>,
}

enum TxtBlock {
    Speech(InspectUtterance),
    BedStart(InspectUtterance),
    BedStop {
        speaker: String,
    },
    Parallel {
        lead: InspectUtterance,
        concurrent: Vec<InspectUtterance>,
    },
    Unison {
        lines: Vec<UnisonLine>,
        duration_hint_sec: Option<u64>,
    },
    Se(InspectSeEvent),
}

impl TxtBlock {
    fn into_value(self, ids: &mut IdAllocator) -> io::Result<Value> {
        Ok(match self {
            Self::Speech(utterance) => {
                let mut value = ids.utterance(utterance)?;
                value["kind"] = json!("utterance");
                value
            }
            Self::BedStart(utterance) => {
                let mut value = ids.utterance(utterance)?;
                value["kind"] = json!("bed_start");
                value
            }
            Self::BedStop { speaker } => json!({
                "kind": "bed_stop",
                "speaker": speaker,
                "id": ids.block(),
            }),
            Self::Parallel { lead, concurrent } => {
                let id = ids.block();
                let lead = ids.utterance(lead)?;
                let concurrent = concurrent
                    .into_iter()
                    .map(|utterance| ids.utterance(utterance))
                    .collect::<io::Result<Vec<_>>>()?;
                json!({
                    "kind": "parallel_group",
                    "lead": lead,
                    "concurrent": concurrent,
                    "id": id,
                })
            }
            Self::Unison {
                lines,
                duration_hint_sec,
            } => {
                let id = ids.block();
                let lines = lines
                    .into_iter()
                    .map(|line| ids.unison_line(line))
                    .collect::<io::Result<Vec<_>>>()?;
                let mut value = json!({
                    "kind": "unison",
                    "sync": "per_line_speech_onset",
                    "lines": lines,
                });
                if let Some(sec) = duration_hint_sec {
                    value["duration_hint_sec"] = json!(sec);
                }
                value["id"] = json!(id);
                value
            }
            Self::Se(mut event) => {
                let id = ids.block();
                event.id = ids.se();
                json!({
                    "kind": "se_event",
                    "mode": event.mode,
                    "se": event,
                    "id": id,
                })
            }
        })
    }
}

#[derive(Default)]
struct IdAllocator {
    blocks: u64,
    se_events: u64,
    utterances: usize,
}

impl IdAllocator {
    fn block(&mut self) -> String {
        self.blocks += 1;
        format!("b{:04}", self.blocks)
    }

    fn se(&mut self) -> String {
        self.se_events += 1;
        format!("se{:04}", self.se_events)
    }

    fn utterance(&mut self, mut utterance: InspectUtterance) -> io::Result<Value> {
        utterance.id = self.block();
        self.utterances += 1;
        utterance.display_no = self.utterances;
        for event in &mut utterance.se_events {
            event.id = self.se();
        }
        serde_json::to_value(utterance).map_err(invalid)
    }

    fn unison_line(&mut self, mut line: UnisonLine) -> io::Result<Value> {
        let id = self.block();
        let voices = line
            .voices
            .into_iter()
            .map(|(speaker, utterance)| Ok((speaker, self.utterance(utterance)?)))
            .collect::<io::Result<Map<_, _>>>()?;
        let mut value = json!({ "voices": voices });
        if !line.se_events.is_empty() {
            for event in &mut line.se_events {
                event.id = self.se();
            }
            value["se_events"] = serde_json::to_value(line.se_events).map_err(invalid)?;
        }
        value["id"] = json!(id);
        Ok(value)
    }
}

struct SimultaneousGroup {
    duration_hint_sec: Option<u64>,
    series: Vec<(String, Vec<(usize, InspectUtterance)>)>,
}

#[derive(Default)]
pub(crate) struct Cast {
    members: BTreeMap<String, InspectCastMember>,
    id_by_name: BTreeMap<String, String>,
}

impl Cast {
    pub(crate) fn parse(input: Option<&BTreeMap<String, CastMember>>) -> io::Result<Self> {
        let mut cast = Self::default();
        for (id, member) in input.into_iter().flatten() {
            if id.trim().is_empty() || member.name.trim().is_empty() {
                return Err(invalid("cast speaker ID and name must be non-empty"));
            }
            cast.insert(id, &member.name, member.acting.clone())?;
        }
        if cast.members.is_empty() {
            cast.insert("solo", "solo", None)?;
        }
        Ok(cast)
    }

    fn insert(&mut self, id: &str, name: &str, acting: Option<String>) -> io::Result<()> {
        if self
            .id_by_name
            .insert(name.to_owned(), id.to_owned())
            .is_some()
        {
            return Err(invalid(format!("duplicate cast speaker name: {name}")));
        }
        self.members.insert(
            id.to_owned(),
            InspectCastMember {
                display_name: name.to_owned(),
                acting,
            },
        );
        Ok(())
    }

    fn mode(&self) -> ScriptMode {
        ScriptMode::for_speaker_count(self.members.len())
    }

    pub(crate) fn resolve(&self, raw: &str) -> Option<&str> {
        self.id_by_name
            .get(raw)
            .or_else(|| self.members.get_key_value(raw).map(|(id, _)| id))
            .map(String::as_str)
    }

    pub(crate) fn first_id(&self) -> &str {
        self.members.keys().next().map_or("solo", String::as_str)
    }
}

struct TxtParser {
    cast: Cast,
    track: Option<String>,
    title: Option<String>,
    timeline: Vec<TxtBlock>,
    simultaneous: Option<SimultaneousGroup>,
    turn: Turn,
    modifiers: Modifiers,
    direction: Option<String>,
    positions: BTreeMap<String, InspectBinaural>,
    active_beds: BTreeSet<String>,
    active_streams: BTreeSet<String>,
    seen_anchors: BTreeSet<String>,
}

impl TxtParser {
    fn new(cast: Cast) -> Self {
        let turn = match cast.mode() {
            ScriptMode::U2 => Turn::Open(Voice::Solo(cast.first_id().to_owned())),
            ScriptMode::U2m => Turn::Idle,
        };
        Self {
            cast,
            track: None,
            title: None,
            timeline: Vec::new(),
            simultaneous: None,
            turn,
            modifiers: Modifiers::default(),
            direction: None,
            positions: BTreeMap::new(),
            active_beds: BTreeSet::new(),
            active_streams: BTreeSet::new(),
            seen_anchors: BTreeSet::new(),
        }
    }

    fn line(&mut self, line: &str, line_no: usize) -> io::Result<&'static str> {
        let mode = self.cast.mode();
        if mode == ScriptMode::U2m {
            if let Some(duration_hint_sec) = parse_simultaneous_start(line, line_no)? {
                self.open_simultaneous(duration_hint_sec, line_no)?;
                return Ok("parallel_start");
            }
            if line == "[同時終わり]" {
                self.close_simultaneous(line_no)?;
                return Ok("parallel_end");
            }
        }
        Ok(match classify_line(line, &self.cast, line_no, true)? {
            TxtLine::Blank => {
                if let Turn::Open(Voice::Unison { spoken, .. }) = self.turn {
                    self.turn = if spoken { Turn::Idle } else { Turn::Dangling };
                }
                "blank"
            }
            TxtLine::Rule => "rule",
            TxtLine::TrackHeading(track, title) => {
                if self.track.is_some() || !self.timeline.is_empty() {
                    return Err(line_err(line_no, "トラック見出し重複"));
                }
                self.track = Some(track);
                self.title = Some(title);
                "track_heading"
            }
            TxtLine::Acting(speaker, body) => {
                self.acting(speaker, body, line_no)?;
                "acting"
            }
            TxtLine::StandaloneSe(se) => {
                self.standalone_se(se, line_no)?;
                "se_event"
            }
            TxtLine::StageDirection(body) => {
                let direction = normalize_inline(trim_line(body));
                if direction.is_empty() {
                    return Err(line_err(line_no, "ト書きが空です"));
                }
                self.direction = Some(direction);
                "stage_direction"
            }
            TxtLine::Section => "section",
            TxtLine::SlashDirection(body) | TxtLine::Parenthesized(body) => {
                let direction = normalize_inline(trim_line(body));
                if !direction.is_empty() {
                    self.direction = Some(direction);
                }
                "stage_direction"
            }
            TxtLine::Speech => {
                if mode == ScriptMode::U2m {
                    if let Some((header_raw, body)) = line.split_once('：') {
                        if let Some(header) = parse_speaker_header(header_raw, &self.cast, line_no)?
                        {
                            return self.speaker_header(header, trim_line(body), line_no);
                        }
                    }
                }
                return self.speech(line, line_no);
            }
        })
    }

    fn open_simultaneous(
        &mut self,
        duration_hint_sec: Option<u64>,
        line_no: usize,
    ) -> io::Result<()> {
        if self.simultaneous.is_some() {
            return Err(line_err(line_no, "同時のネスト"));
        }
        if self.turn.awaits_speech() {
            return Err(line_err(line_no, "並走・ユニゾンの発話がありません"));
        }
        self.simultaneous = Some(SimultaneousGroup {
            duration_hint_sec,
            series: Vec::new(),
        });
        self.turn = Turn::Idle;
        Ok(())
    }

    fn close_simultaneous(&mut self, line_no: usize) -> io::Result<()> {
        let group = self
            .simultaneous
            .take()
            .ok_or_else(|| line_err(line_no, "対応する [同時] がありません"))?;
        let row_count = group.series.first().map_or(0, |(_, rows)| rows.len());
        if group.series.len() < 2
            || row_count == 0
            || group.series.iter().any(|(_, rows)| rows.len() != row_count)
        {
            return Err(line_err(line_no, "同時発話の行数不一致"));
        }
        let mut rows = vec![BTreeMap::new(); row_count];
        for (speaker, utterances) in group.series {
            for (row, entry) in rows.iter_mut().zip(utterances) {
                row.insert(speaker.clone(), entry);
            }
        }
        let mut lines = Vec::with_capacity(row_count);
        for row in rows {
            let mut voices = BTreeMap::new();
            for (speaker, (spoken_line_no, utterance)) in row {
                track_se_streams(
                    utterance.se_events.iter().map(|event| &event.action),
                    &mut self.active_streams,
                    spoken_line_no,
                )?;
                voices.insert(speaker, utterance);
            }
            lines.push(UnisonLine {
                voices,
                se_events: Vec::new(),
            });
        }
        self.timeline.push(TxtBlock::Unison {
            lines,
            duration_hint_sec: group.duration_hint_sec,
        });
        self.turn = Turn::Idle;
        Ok(())
    }

    fn acting(&mut self, speaker: Option<&str>, body: &str, line_no: usize) -> io::Result<()> {
        let acting = normalize_inline(trim_line(body));
        if acting.is_empty() {
            return Err(line_err(line_no, "演技指示が空です"));
        }
        let actor = match speaker {
            Some(name) => self.cast.resolve(name),
            None if self.cast.mode() == ScriptMode::U2 => Some(self.cast.first_id()),
            None => None,
        }
        .map(str::to_owned);
        let member = actor
            .and_then(|id| self.cast.members.get_mut(&id))
            .ok_or_else(|| {
                line_err(
                    line_no,
                    format!(
                        "演技対象が未登録または未指定です {}",
                        speaker.unwrap_or("None")
                    ),
                )
            })?;
        member.acting = Some(acting);
        Ok(())
    }

    fn standalone_se(&mut self, se: ParsedSe, line_no: usize) -> io::Result<()> {
        if self.simultaneous.is_some() {
            return Err(line_err(line_no, "同時内の独立 SE"));
        }
        track_se_anchors(&se.anchor_id, &mut self.seen_anchors, line_no)?;
        track_se_streams([&se.action], &mut self.active_streams, line_no)?;
        let mode = if se.is_gap {
            "standalone_gap"
        } else {
            "concurrent_next"
        };
        self.timeline
            .push(TxtBlock::Se(se.into_event(EventAnchor::Start, mode)));
        Ok(())
    }

    fn speaker_header(
        &mut self,
        header: SpeakerHeader,
        body: &str,
        line_no: usize,
    ) -> io::Result<&'static str> {
        if self.turn.awaits_speech() {
            return Err(line_err(line_no, "並走・ユニゾンの発話がありません"));
        }
        let (kind, voice) = match header.opening {
            Opening::Voice(voice) => ("speaker_header", voice),
            Opening::Bed(change, speakers) => {
                if self.simultaneous.is_some() {
                    return Err(line_err(line_no, "同時内で裏レーン指定はできません"));
                }
                let Ok([speaker]) = <[String; 1]>::try_from(speakers) else {
                    return Err(line_err(line_no, "裏レーンの対象は1話者です"));
                };
                if change != BedChange::Start {
                    if !self.active_beds.remove(&speaker) {
                        return Err(line_err(line_no, "対応する裏レーン開始がありません"));
                    }
                    self.timeline.push(TxtBlock::BedStop {
                        speaker: speaker.clone(),
                    });
                }
                let kind = match change {
                    BedChange::Start => "bed_start",
                    BedChange::Switch => "bed_switch",
                    BedChange::Stop => {
                        if !body.is_empty() {
                            return Err(line_err(line_no, "裏レーン停止行に本文は書けません"));
                        }
                        self.turn = Turn::Idle;
                        self.direction = None;
                        return Ok("bed_stop");
                    }
                };
                (kind, Voice::Bed(speaker))
            }
        };
        if let Some(group) = &mut self.simultaneous {
            match &voice {
                Voice::Solo(speaker) if group.series.iter().all(|(s, _)| s != speaker) => {
                    group.series.push((speaker.clone(), Vec::new()));
                }
                _ => return Err(line_err(line_no, "同時話者が不正です")),
            }
        }
        self.turn = Turn::Open(voice);
        self.modifiers = header.modifiers;
        if body.is_empty() {
            return Ok(kind);
        }
        match self.speech(body, line_no)? {
            "bed_start" => Ok(kind),
            spoken => Ok(spoken),
        }
    }

    fn speech(&mut self, mut line: &str, line_no: usize) -> io::Result<&'static str> {
        let Turn::Open(voice) = self.turn.clone() else {
            return Err(line_err(line_no, "話者見出しが必要です"));
        };
        if let Some((binaural, rest)) = parse_japanese_binaural_prefix(line) {
            let [speaker] = voice.speakers() else {
                return Err(line_err(line_no, "定位の対象は1話者です"));
            };
            self.positions.insert(speaker.clone(), binaural);
            line = trim_line(rest);
            if line.is_empty() {
                return Ok("binaural");
            }
        } else {
            match classify_non_binaural_bracketed(line) {
                Some(BracketedNote::InvalidBinaural(inner)) => {
                    return Err(line_err(
                        line_no,
                        format!("不正なバイノーラル定位タグ: 【{inner}】"),
                    ));
                }
                Some(BracketedNote::TrackHeader) if self.cast.mode() == ScriptMode::U2 => {
                    return Ok("section");
                }
                Some(BracketedNote::Performance) => return Ok("performance"),
                Some(BracketedNote::TrackHeader) | None => {}
            }
        }

        let parsed = parse_speech(line, &self.cast, line_no, true)?;
        track_se_anchors(
            parsed
                .se_events
                .iter()
                .filter_map(|event| event.anchor_id.as_ref()),
            &mut self.seen_anchors,
            line_no,
        )?;
        if self.simultaneous.is_none() {
            track_se_streams(
                parsed.se_events.iter().map(|event| &event.action),
                &mut self.active_streams,
                line_no,
            )?;
        }
        if !matches!(voice, Voice::Bed(_))
            && voice
                .speakers()
                .iter()
                .any(|speaker| self.active_beds.contains(speaker))
        {
            return Err(line_err(line_no, "裏レーン継続中の自己重ね"));
        }

        let Modifiers {
            transition,
            duration_hint_sec,
        } = std::mem::take(&mut self.modifiers);
        let direction = self.direction.take();
        let positions = &self.positions;
        let utterance = |speaker: &str, role, se_events| InspectUtterance {
            id: String::new(),
            display_no: 0,
            speaker: speaker.to_owned(),
            text: parsed.text.clone(),
            binaural: positions.get(speaker).cloned(),
            transition,
            direction: direction.clone(),
            duration_hint_sec,
            ruby_spans: parsed.ruby_spans.clone(),
            cues: parsed.cues.clone(),
            role,
            anchor: None,
            se_events,
        };
        match voice {
            Voice::Bed(speaker) => {
                let bed = utterance(&speaker, "bed", parsed.se_events);
                if !self.active_beds.insert(speaker) {
                    return Err(line_err(line_no, "裏レーンが既に開始されています"));
                }
                self.timeline.push(TxtBlock::BedStart(bed));
                self.turn = Turn::Idle;
                return Ok("bed_start");
            }
            Voice::Solo(speaker) => {
                let series = self
                    .simultaneous
                    .as_mut()
                    .and_then(|group| group.series.last_mut());
                match series {
                    Some((_, rows)) => {
                        rows.push((line_no, utterance(&speaker, "unison", parsed.se_events)));
                    }
                    None => {
                        let solo = utterance(&speaker, "solo", parsed.se_events);
                        self.timeline.push(TxtBlock::Speech(solo));
                    }
                }
            }
            Voice::Unison { speakers, spoken } => {
                let spoken_line = UnisonLine {
                    voices: speakers
                        .iter()
                        .map(|speaker| (speaker.clone(), utterance(speaker, "unison", Vec::new())))
                        .collect(),
                    se_events: parsed.se_events,
                };
                match self.timeline.last_mut() {
                    Some(TxtBlock::Unison { lines, .. }) if spoken => lines.push(spoken_line),
                    _ => self.timeline.push(TxtBlock::Unison {
                        lines: vec![spoken_line],
                        duration_hint_sec: None,
                    }),
                }
                self.turn = Turn::Open(Voice::Unison {
                    speakers,
                    spoken: true,
                });
            }
            Voice::Parallel { speaker, role, cue } => {
                let (lead, mut concurrent) = match self.timeline.pop() {
                    Some(TxtBlock::Speech(solo)) => {
                        let lead = InspectUtterance {
                            role: "lead",
                            ..solo
                        };
                        (lead, Vec::new())
                    }
                    Some(TxtBlock::Parallel { lead, concurrent }) => (lead, concurrent),
                    _ => return Err(line_err(line_no, "並走の先行発話が必要です")),
                };
                if lead.speaker == speaker || concurrent.iter().any(|u| u.speaker == speaker) {
                    return Err(line_err(line_no, "自己重ね"));
                }
                let anchor = match cue {
                    Some(key) if !lead.cues.contains_key(&key) => {
                        return Err(line_err(line_no, format!("未定義の開始アンカー cue:{key}")));
                    }
                    Some(key) => format!("cue:{key}"),
                    None => lead
                        .cues
                        .keys()
                        .find(|key| key.starts_with("cue_"))
                        .map_or_else(|| "start".to_owned(), |key| format!("cue:{key}")),
                };
                concurrent.push(InspectUtterance {
                    anchor: Some(anchor),
                    ..utterance(&speaker, role, parsed.se_events)
                });
                self.timeline.push(TxtBlock::Parallel { lead, concurrent });
                self.turn = Turn::Idle;
            }
        }
        Ok("dialogue")
    }

    fn finish(mut self, raw_lines: Vec<InspectRawLine>) -> io::Result<ScriptInspectDocument> {
        let last_line_no = raw_lines.last().map_or(1, |raw| raw.line_no);
        if !self.active_beds.is_empty() {
            return Err(line_err(last_line_no, "未停止の裏レーンがあります"));
        }
        if !self.active_streams.is_empty() {
            return Err(line_err(last_line_no, "未停止の継続 SE があります"));
        }
        if self.simultaneous.is_some() {
            return Err(line_err(last_line_no, "未閉鎖の [同時] ブロックがあります"));
        }
        if self.turn.awaits_speech() {
            return Err(line_err(last_line_no, "並走・ユニゾンの発話がありません"));
        }
        for block in self.timeline.iter_mut().rev() {
            match block {
                TxtBlock::Se(event) => event.mode = "standalone_gap",
                TxtBlock::BedStop { .. } => {}
                _ => break,
            }
        }
        let mut ids = IdAllocator::default();
        Ok(ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: self.cast.mode(),
            track: self.track,
            title: self.title,
            cast: self.cast.members,
            raw_lines,
            timeline: self
                .timeline
                .into_iter()
                .map(|block| block.into_value(&mut ids))
                .collect::<io::Result<_>>()?,
        })
    }
}

pub fn parse_script_txt(
    text: &str,
    cast: Option<&BTreeMap<String, CastMember>>,
) -> io::Result<ScriptInspectDocument> {
    let mut parser = TxtParser::new(Cast::parse(cast)?);
    let mut raw_lines = Vec::new();
    for (line_no, raw) in numbered_lines(text) {
        raw_lines.push(InspectRawLine {
            line_no,
            kind: parser.line(trim_line(raw), line_no)?,
            raw: raw.to_owned(),
        });
    }
    parser.finish(raw_lines)
}

fn canonical_dialogue_utterance(node: &Value, referenced_cues: Option<&BTreeSet<&str>>) -> Value {
    let mut recording_cues = Map::new();
    if let Some(cues) = node["cues"].as_object() {
        for (k, v) in cues {
            if !k.starts_with("se_cue_")
                || referenced_cues.is_some_and(|refs| refs.contains(k.as_str()))
            {
                recording_cues.insert(k.clone(), v.clone());
            }
        }
    }
    json!({
        "speaker": node["speaker"],
        "text": node["text"],
        "ruby_spans": node["ruby_spans"],
        "binaural": node["binaural"],
        "role": node["role"],
        "anchor": node["anchor"],
        "cues": recording_cues,
    })
}

fn canonical_dialogue_timeline(timeline: &[Value]) -> Vec<Value> {
    let mut out = Vec::new();
    for block in timeline {
        match block["kind"].as_str() {
            Some("se_event") => continue,
            Some(kind @ ("utterance" | "bed_start")) => {
                out.push(json!({
                    "kind": kind,
                    "voice": canonical_dialogue_utterance(block, None),
                }));
            }
            Some("bed_stop") => {
                out.push(json!({
                    "kind": "bed_stop",
                    "speaker": block["speaker"],
                }));
            }
            Some("parallel_group") => {
                let referenced_cues: BTreeSet<&str> = block["concurrent"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|child| child["anchor"].as_str()?.strip_prefix("cue:"))
                    .collect();
                let concurrent: Vec<Value> = block["concurrent"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|child| canonical_dialogue_utterance(child, None))
                    .collect();
                out.push(json!({
                    "kind": "parallel_group",
                    "lead": canonical_dialogue_utterance(&block["lead"], Some(&referenced_cues)),
                    "concurrent": concurrent,
                }));
            }
            Some("unison") => {
                let lines: Vec<Value> = block["lines"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|line| {
                        let mut voices = Map::new();
                        if let Some(map) = line["voices"].as_object() {
                            for (speaker, voice) in map {
                                voices.insert(
                                    speaker.clone(),
                                    canonical_dialogue_utterance(voice, None),
                                );
                            }
                        }
                        Value::Object(voices)
                    })
                    .collect();
                out.push(json!({
                    "kind": "unison",
                    "lines": lines,
                }));
            }
            _ => {}
        }
    }
    out
}

pub fn dialogue_fingerprint(doc: &ScriptInspectDocument) -> String {
    let cast_ids: Vec<&str> = doc.cast.keys().map(String::as_str).collect();
    let payload = json!({
        "mode": doc.mode,
        "cast_ids": cast_ids,
        "timeline": canonical_dialogue_timeline(&doc.timeline),
    });
    let mut hasher = Sha256::new();
    hasher.update(b"otohane-dialogue-fingerprint-v1\0");
    hasher.update(payload.to_string().as_bytes());
    format!("{:x}", hasher.finalize())
}

pub(crate) fn parse_explicit_display_no(node: &Value) -> io::Result<Option<usize>> {
    let Some(val) = node.get("display_no").filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let raw = val.as_u64().ok_or_else(|| invalid("invalid display_no"))?;
    if raw == 0 {
        return Err(invalid("display_no must be positive"));
    }
    let num = usize::try_from(raw).map_err(|_| invalid("display_no overflow"))?;
    num.checked_add(1)
        .ok_or_else(|| invalid("display_no overflow"))?;
    Ok(Some(num))
}

fn visit_utterances_mut(
    timeline: &mut [Value],
    mut visit: impl FnMut(&mut Value) -> io::Result<()>,
) -> io::Result<()> {
    for block in timeline {
        match block["kind"].as_str() {
            Some("utterance" | "bed_start") => visit(block)?,
            Some("parallel_group") => {
                visit(&mut block["lead"])?;
                for child in block["concurrent"].as_array_mut().into_iter().flatten() {
                    visit(child)?;
                }
            }
            Some("unison") => {
                for line in block["lines"].as_array_mut().into_iter().flatten() {
                    let voices = line["voices"].as_object_mut();
                    for voice in voices.into_iter().flat_map(Map::values_mut) {
                        visit(voice)?;
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn assign_missing_display_nos(timeline: &mut [Value]) -> io::Result<()> {
    let mut claimed = BTreeSet::new();
    visit_utterances_mut(timeline, |node| {
        claimed.extend(parse_explicit_display_no(node)?);
        Ok(())
    })?;
    let mut unclaimed = (1usize..).filter(|number| !claimed.contains(number));
    visit_utterances_mut(timeline, |node| {
        if parse_explicit_display_no(node)?.is_none() {
            node["display_no"] = json!(unclaimed.next());
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::script::tests::two_speaker_cast;

    #[test]
    fn parses_discrete_japanese_binaural_tags() {
        let cases = [
            ("【正面・中】", 0, 0.8, "normal", false),
            ("【やや右・近】", 20, 0.3, "normal", false),
            ("【右・密着・有声音囁き】", 90, 0.1, "voiced_whisper", false),
            (
                "【やや左・遠・無声音囁き・重複可】",
                340,
                1.5,
                "unvoiced_whisper",
                true,
            ),
            ("【左・中・通常発声・重複可】", 270, 0.8, "normal", true),
            ("【正面・近・重複可】", 0, 0.3, "normal", true),
        ];
        for (raw, angle, distance_m, voice, overlap_ok) in cases {
            let binaural = InspectBinaural {
                angle,
                distance_m,
                voice,
                overlap_ok,
            };
            assert_eq!(
                parse_japanese_binaural_prefix(raw),
                Some((binaural, "")),
                "case {raw}"
            );
        }
        for invalid_tag in [
            "【背面・中】",
            "【右・遠い】",
            "【右・中・重複可・有声音囁き】",
            "【トラック1】",
            "【正面】",
        ] {
            assert!(
                parse_japanese_binaural_prefix(invalid_tag).is_none(),
                "expected None for {invalid_tag}"
            );
        }
    }

    #[test]
    fn mode_depends_strictly_on_cast_not_colons() {
        let text = "トラック1：挨拶\n【正面・中】\n注意：これは単一話者の台詞です。\n";
        let doc = parse_script_txt(text, None).expect("parse U2 script");
        assert_eq!(doc.mode, ScriptMode::U2);
        assert_eq!(doc.track.as_deref(), Some("Tr1"));
        assert_eq!(doc.title.as_deref(), Some("挨拶"));
        assert_eq!(doc.timeline.len(), 1);
        assert_eq!(doc.timeline[0]["speaker"], "solo");
        assert_eq!(doc.timeline[0]["text"], "注意：これは単一話者の台詞です。");
        assert_eq!(doc.timeline[0]["binaural"]["angle"], 0);
        assert_eq!(doc.timeline[0]["binaural"]["distance_m"], 0.8);
        assert_eq!(doc.timeline[0]["binaural"]["voice"], "normal");

        let single_cast = BTreeMap::from([(
            "solo_a".to_owned(),
            CastMember {
                name: "葵".to_owned(),
                acting: None,
            },
        )]);
        let doc_single = parse_script_txt(text, Some(&single_cast)).expect("parse single-cast U2");
        assert_eq!(doc_single.mode, ScriptMode::U2);
        assert_eq!(doc_single.timeline[0]["speaker"], "solo_a");
        assert_eq!(
            doc_single.timeline[0]["text"],
            "注意：これは単一話者の台詞です。"
        );
    }

    #[test]
    fn parses_full_u2m_syntax_and_inspect_contract() {
        let cast = two_speaker_cast();
        let text = "\
トラック2：駅前の会話
[演技 葵: 落ち着いた声]
[演技 凛: 明るい声]
[SE(間): ドアが開く音]{id=door-open}
[SE#rain: 雨音、以降]{id=rain-start}
葵：【右・近】
凛：【やや左・密着・有声音囁き・重複可】
[ト書き: 笑顔で]
葵：｜星空《ほしぞら》の夜《よる》だね[＊]きれいだよ。
＋凛：本当にね。
葵：こっちも[＊]見て[＊2]ごらん。
＋(裏)[＊2]凛[尺=5秒]：うん……
＋(裏・以降)凛[尺=15秒]：すー、はー……
葵[接続=即]：歩[SE@葵: 足音]{id=step-1}こうか。
＋(裏・切替)凛：ふー、はー……
葵[接続=被せ]：もうすぐ着くよ。
＋(裏・停止)凛：
二人：ただいま[SE: 鐘の音]{id=bell-1}！
おかえり！
葵＆凛：ありがとう！

[同時 尺=8秒]
葵：
おはよう。
いってきます。
凛：
おはよう！
いってらっしゃい。
[同時終わり]
[SE#rain: 停止]{id=rain-stop}
";
        let doc = parse_script_txt(text, Some(&cast)).expect("parse U2M script");
        assert_eq!(doc.schema, SCRIPT_INSPECT_SCHEMA_VERSION);
        assert_eq!(doc.mode, ScriptMode::U2m);
        assert_eq!(doc.track.as_deref(), Some("Tr2"));
        assert_eq!(doc.title.as_deref(), Some("駅前の会話"));
        assert_eq!(doc.cast["a"].display_name, "葵");
        assert_eq!(doc.cast["a"].acting.as_deref(), Some("落ち着いた声"));
        assert_eq!(doc.cast["b"].acting.as_deref(), Some("明るい声"));
        assert!(!doc.raw_lines.is_empty());

        assert_eq!(doc.timeline[0]["kind"], "se_event");
        assert_eq!(doc.timeline[0]["mode"], "standalone_gap");
        assert_eq!(doc.timeline[0]["se"]["anchor_id"], "door-open");
        assert!(doc.timeline[0]["se"].get("stream").is_none());

        assert_eq!(doc.timeline[1]["kind"], "se_event");
        assert_eq!(doc.timeline[1]["se"]["stream"], "rain");
        assert_eq!(doc.timeline[1]["se"]["anchor_id"], "rain-start");
        assert_eq!(doc.timeline[1]["se"]["action"], "stream_start");
        assert_eq!(doc.timeline[1]["se"]["label"], "雨音");

        assert_eq!(doc.timeline[2]["kind"], "parallel_group");
        let lead = &doc.timeline[2]["lead"];
        assert_eq!(lead["display_no"], 1);
        assert_eq!(lead["direction"], "笑顔で");
        assert_eq!(lead["text"], "星空の夜だねきれいだよ。");
        assert_eq!(lead["ruby_spans"][0]["base_start"], 0);
        assert_eq!(lead["ruby_spans"][0]["base_end"], 2);
        assert_eq!(lead["ruby_spans"][0]["reading"], "ほしぞら");
        assert_eq!(lead["ruby_spans"][1]["base_start"], 3);
        assert_eq!(lead["ruby_spans"][1]["base_end"], 4);
        assert_eq!(lead["ruby_spans"][1]["reading"], "よる");
        assert_eq!(doc.timeline[2]["concurrent"][0]["role"], "peer");
        assert_eq!(doc.timeline[2]["concurrent"][0]["anchor"], "cue:cue_01");

        assert_eq!(doc.timeline[3]["kind"], "parallel_group");
        assert_eq!(doc.timeline[3]["concurrent"][0]["role"], "overlay");
        assert_eq!(doc.timeline[3]["concurrent"][0]["anchor"], "cue:cue_02");
        assert_eq!(doc.timeline[3]["concurrent"][0]["duration_hint_sec"], 5);
        assert_eq!(
            doc.timeline[3]["concurrent"][0]["binaural"]["overlap_ok"],
            true
        );

        assert_eq!(doc.timeline[4]["kind"], "bed_start");
        assert_eq!(doc.timeline[4]["duration_hint_sec"], 15);
        assert_eq!(doc.timeline[5]["kind"], "utterance");
        assert_eq!(doc.timeline[5]["transition"], "tight");
        assert_eq!(doc.timeline[5]["se_events"][0]["owner"], "a");
        assert_eq!(doc.timeline[5]["se_events"][0]["anchor_id"], "step-1");
        assert_eq!(doc.timeline[5]["se_events"][0]["at"], "cue:se_cue_1");

        assert_eq!(doc.timeline[6]["kind"], "bed_stop");
        assert_eq!(doc.timeline[7]["kind"], "bed_start");
        assert_eq!(doc.timeline[8]["kind"], "utterance");
        assert_eq!(doc.timeline[8]["transition"], "overlap");
        assert_eq!(doc.timeline[9]["kind"], "bed_stop");

        assert_eq!(doc.timeline[10]["kind"], "unison");
        assert_eq!(
            doc.timeline[10]["lines"][0]["se_events"][0]["anchor_id"],
            "bell-1"
        );
        assert_eq!(
            doc.timeline[10]["lines"][1]["voices"]["a"]["text"],
            "おかえり！"
        );

        assert_eq!(doc.timeline[11]["kind"], "unison");
        assert_eq!(
            doc.timeline[11]["lines"][0]["voices"]["b"]["text"],
            "ありがとう！"
        );

        assert_eq!(doc.timeline[12]["kind"], "unison");
        assert_eq!(doc.timeline[12]["duration_hint_sec"], 8);
        assert_eq!(
            doc.timeline[12]["lines"][0]["voices"]["a"]["text"],
            "おはよう。"
        );
        assert_eq!(
            doc.timeline[12]["lines"][1]["voices"]["b"]["text"],
            "いってらっしゃい。"
        );

        assert_eq!(doc.timeline[13]["kind"], "se_event");
        assert_eq!(doc.timeline[13]["mode"], "standalone_gap");
        assert_eq!(doc.timeline[13]["se"]["stream"], "rain");
        assert_eq!(doc.timeline[13]["se"]["anchor_id"], "rain-stop");
        assert_eq!(doc.timeline[13]["se"]["action"], "stream_stop");
    }

    #[test]
    fn separates_stream_id_from_placement_anchor() {
        let cast = two_speaker_cast();
        let text = "\
トラック1：分離確認
[SE#wind: 風の音、以降]{id=wind-open}
葵：【正面・中】静かだね。
[SE: 扉]{id=door-1}
凛：【右・近】そうだね。
[SE#wind: 停止]{id=wind-close}
";
        let doc = parse_script_txt(text, Some(&cast)).expect("parse stream vs anchor");
        let first_se = &doc.timeline[0]["se"];
        assert_eq!(first_se["stream"], "wind");
        assert_eq!(first_se["anchor_id"], "wind-open");
        assert_eq!(first_se["action"], "stream_start");

        let mid_se = &doc.timeline[2]["se"];
        assert!(mid_se.get("stream").is_none());
        assert_eq!(mid_se["anchor_id"], "door-1");
        assert_eq!(mid_se["action"], "once");

        let last_se = &doc.timeline[4]["se"];
        assert_eq!(last_se["stream"], "wind");
        assert_eq!(last_se["anchor_id"], "wind-close");
        assert_eq!(last_se["action"], "stream_stop");
    }

    #[test]
    fn dialogue_fingerprint_changes_with_dialogue_but_not_with_se_and_pauses() {
        let cast = two_speaker_cast();
        let original = "\
トラック1：確認
[SE: 扉]{id=door-1}
葵：【正面・中】おはよう。
凛：【右・近】おはよう！
";
        let doc1 = parse_script_txt(original, Some(&cast)).expect("parse original");

        let edited_se_and_pause = "\
トラック1：確認
[SE(間): チャイム]{id=chime-1}
[SE: 扉]{id=door-1}
葵：【正面・中】おは[SE: 鳥の声]{id=bird-1}よう。
凛[接続=即]：【右・近】おはよう！
";
        let doc2 = parse_script_txt(edited_se_and_pause, Some(&cast)).expect("parse edited");
        assert_eq!(dialogue_fingerprint(&doc1), dialogue_fingerprint(&doc2));

        let altered_dialogue = "\
トラック1：確認
[SE: 扉]{id=door-1}
葵：【正面・中】こんばんは。
凛：【右・近】おはよう！
";
        let doc_bad = parse_script_txt(altered_dialogue, Some(&cast)).expect("parse altered");
        assert_ne!(dialogue_fingerprint(&doc1), dialogue_fingerprint(&doc_bad));
    }

    #[test]
    fn ruby_parsing_handles_adjacent_implicit_clamping_and_inline_tags() {
        let cast = two_speaker_cast();
        let text = "\
トラック1：ルビ確認
葵：【正面・中】夜《よる》空《そら》と｜星空《ほしぞら》夜《よる》
葵：｜夜[＊]空《よぞら》と｜夜[SE: 鐘]空《よぞら》
";
        let doc = parse_script_txt(text, Some(&cast)).expect("parse valid ruby");
        let first = &doc.timeline[0];
        assert_eq!(first["text"], "夜空と星空夜");
        assert_eq!(
            first["ruby_spans"],
            json!([
                {"base_start": 0, "base_end": 1, "reading": "よる"},
                {"base_start": 1, "base_end": 2, "reading": "そら"},
                {"base_start": 3, "base_end": 5, "reading": "ほしぞら"},
                {"base_start": 5, "base_end": 6, "reading": "よる"},
            ])
        );
        let second = &doc.timeline[1];
        assert_eq!(second["text"], "夜空と夜空");
        assert_eq!(
            second["ruby_spans"],
            json!([
                {"base_start": 0, "base_end": 2, "reading": "よぞら"},
                {"base_start": 3, "base_end": 5, "reading": "よぞら"},
            ])
        );
        assert_eq!(second["cues"]["cue_01"]["codepoint_offset"], 1);
        assert_eq!(second["cues"]["se_cue_1"]["codepoint_offset"], 4);

        for invalid_case in [
            "トラック1：不正\n葵：【正面・中】夜《よる》《ほし》\n",
            "トラック1：不正\n葵：【正面・中】夜[＊]《よる》\n",
            "トラック1：不正\n葵：【正面・中】夜[SE: 鐘]《よる》\n",
            "トラック1：不正\n葵：【正面・中】｜ 《スペース》あ\n",
            "トラック1：不正\n葵：【正面・中】あ｜ 《スペース》\n",
            "トラック1：不正\n葵：【正面・中】夜｜《よる》\n",
            "トラック1：不正\n葵：【正面・中】｜夜[空《よぞら》\n",
        ] {
            let err = parse_script_txt(invalid_case, Some(&cast))
                .expect_err(&format!("expected error for: {invalid_case}"));
            assert!(
                err.to_string().contains("ルビ親文字"),
                "unexpected error for {invalid_case:?}: {err}"
            );
        }
    }

    #[test]
    fn speaker_header_se_tag_paren_and_escape_edge_cases() {
        let cast = two_speaker_cast();
        let valid = "\
トラック1：境界確認
[ SE : 扉 ]
[se: ベル]
[ＳＥ（間）＠葵＃rain: 雨音、以降]
葵：【正面・中】向日葵：きれい[＊]だね（笑）本当だよ（照）A\\:B\\：C
＋[＊]凛：【右・近】そうだね！
[ｓｅ＃rain: 停止]
";
        let doc = parse_script_txt(valid, Some(&cast)).expect("parse valid edge cases");
        assert_eq!(doc.timeline[0]["se"]["label"], "扉");
        assert_eq!(doc.timeline[1]["se"]["label"], "ベル");
        assert_eq!(doc.timeline[2]["mode"], "standalone_gap");
        assert_eq!(doc.timeline[2]["se"]["owner"], "a");
        assert_eq!(doc.timeline[2]["se"]["stream"], "rain");
        assert_eq!(doc.timeline[2]["se"]["action"], "stream_start");
        let lead = &doc.timeline[3]["lead"];
        assert_eq!(lead["text"], "向日葵：きれいだね（笑）本当だよ（照）A:B：C");
        assert_eq!(doc.timeline[3]["concurrent"][0]["anchor"], "cue:cue_01");
        assert_eq!(doc.timeline[4]["se"]["action"], "stream_stop");

        let u2_paren = "トラック1：括弧\n（静かに（少し）笑う）\n（笑）本当だよ（照）\n(laugh) really (blush)\n";
        let u2_doc = parse_script_txt(u2_paren, None).expect("parse U2 parens");
        assert_eq!(u2_doc.timeline.len(), 2);
        assert_eq!(u2_doc.timeline[0]["direction"], "静かに（少し）笑う");
        assert_eq!(u2_doc.timeline[0]["text"], "（笑）本当だよ（照）");
        assert_eq!(u2_doc.timeline[1]["text"], "(laugh) really (blush)");

        for invalid_case in [
            "トラック1：誤\n葵：おはよう\n＋二人：うん\n",
            "トラック1：誤\n葵：おはよう\n＋(裏)葵＆凛：うん\n",
            "トラック1：誤\n葵[接続=即][尺=5秒][接続=被せ]：おはよう\n",
            "トラック1：誤\n未知[接続=即]：おはよう\n",
            "トラック1：誤\n＋未知：おはよう\n",
            "トラック1：誤\n葵：おはよう\n＋[＊]未知：うん\n",
            "トラック1：誤\n葵：待って、凛：こんにちは\n",
            "トラック1：誤\n[SE: 停止]\n葵：おはよう\n",
            "トラック1：誤\n[SE: 以降]\n葵：おはよう\n",
            "トラック1：誤\n[SE#rain: 以降]\n葵：おはよう\n",
            "トラック1：誤\n[SE#rain@葵: 雨]\n葵：おはよう\n",
            "トラック1：誤\n[SE#rain#2: 雨]\n葵：おはよう\n",
            "トラック1：誤\n[SE#rain(1): 雨]\n葵：おはよう\n",
        ] {
            assert!(
                parse_script_txt(invalid_case, Some(&cast)).is_err(),
                "expected error for: {invalid_case}"
            );
        }
    }

    #[test]
    fn simultaneous_block_validates_se_streams_in_zipped_timeline_order() {
        let cast = two_speaker_cast();
        let zipped_invalid = "\
トラック1：同時ストリーム衝突
[同時]
葵：
一歩[SE#rain: 雨音、以降]
二歩[SE#rain: 停止]
凛：
右[SE#rain: 雨音、以降]
左[SE#rain: 停止]
[同時終わり]
";
        assert!(
            parse_script_txt(zipped_invalid, Some(&cast)).is_err(),
            "zipped order starts #rain twice before stopping"
        );

        let zipped_valid = "\
トラック1：同時ストリーム正常
[同時]
葵：
一歩
二歩[SE#rain: 停止]
凛：
右[SE#rain: 雨音、以降]
左
[同時終わり]
";
        let doc = parse_script_txt(zipped_valid, Some(&cast))
            .expect("zipped order starts on row 0 (b) and stops on row 1 (a)");
        crate::script::compiled::load_value(doc.into_compiled(), "00".to_owned(), true)
            .expect("compiled loader agrees with zipped stream order");
    }

    #[test]
    fn parallel_anchor_cue_shift_changes_dialogue_fingerprint_even_for_se_cue_prefix() {
        let make_doc = |offset: usize| ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2m,
            track: Some("Tr1".to_owned()),
            title: None,
            cast: BTreeMap::from([
                (
                    "a".to_owned(),
                    InspectCastMember {
                        display_name: "葵".to_owned(),
                        acting: None,
                    },
                ),
                (
                    "b".to_owned(),
                    InspectCastMember {
                        display_name: "凛".to_owned(),
                        acting: None,
                    },
                ),
            ]),
            raw_lines: Vec::new(),
            timeline: vec![json!({
                "kind": "parallel_group",
                "id": "b0001",
                "lead": {
                    "id": "b0002",
                    "display_no": 1,
                    "speaker": "a",
                    "text": "あいうえお",
                    "role": "lead",
                    "cues": {
                        "se_cue_1": {"codepoint_offset": offset},
                        "se_cue_2": {"codepoint_offset": 3}
                    }
                },
                "concurrent": [{
                    "id": "b0003",
                    "display_no": 2,
                    "speaker": "b",
                    "text": "うん",
                    "role": "peer",
                    "anchor": "cue:se_cue_1"
                }]
            })],
        };

        let d1 = make_doc(1);
        let d2 = make_doc(2);
        assert_ne!(
            dialogue_fingerprint(&d1),
            dialogue_fingerprint(&d2),
            "moving a cue referenced by a parallel anchor must alter dialogue fingerprint"
        );
    }

    #[test]
    fn u2m_treats_standalone_performance_note_as_non_speech() {
        let cast = two_speaker_cast();
        let text = "トラック1：演技メモ\n葵：こんにちは\n【笑い】\n凛：おはよう\n";
        let doc = parse_script_txt(text, Some(&cast)).expect("parse U2M with performance note");
        let texts: Vec<&str> = doc
            .timeline
            .iter()
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(texts, vec!["こんにちは", "おはよう"]);
        assert!(doc
            .raw_lines
            .iter()
            .any(|r| r.raw == "【笑い】" && r.kind == "performance"));
    }

    #[test]
    fn implicit_and_explicit_ruby_reject_nested_open_bracket() {
        let cast = two_speaker_cast();
        for bad in [
            "トラック1：ルビ\n漢《よ《み》\n",
            "トラック1：ルビ\n｜漢《よ《み》\n",
        ] {
            assert!(
                parse_script_txt(bad, None).is_err(),
                "U2 must reject nested 《 in ruby reading: {bad}"
            );
        }
        for bad in [
            "トラック1：ルビ\n葵：漢《よ《み》\n",
            "トラック1：ルビ\n葵：｜漢《よ《み》\n",
        ] {
            assert!(
                parse_script_txt(bad, Some(&cast)).is_err(),
                "U2M must reject nested 《 in ruby reading: {bad}"
            );
        }
        let nested_kanji = parse_script_txt("トラック1：ルビ\n漢《漢《み》\n", None)
            .expect("outer 《 stays literal when inner kanji has valid ruby");
        let spans = nested_kanji.timeline[0]["ruby_spans"]
            .as_array()
            .expect("ruby_spans");
        assert!(
            spans
                .iter()
                .all(|s| !s["reading"].as_str().unwrap_or("").contains('《')),
            "no ruby reading may contain nested 《"
        );
    }
}
