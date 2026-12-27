use crate::invalid;
use otohane_foundation::config::CastMember;
use otohane_plan::edit::ScriptBindings;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use unicode_normalization::UnicodeNormalization;

pub const SCRIPT_SCHEMA_VERSION: &str = "otohane.script.v1";
pub const SCRIPT_INSPECT_SCHEMA_VERSION: &str = "otohane.script-inspect.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptMode {
    U2,
    U2m,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectCastMember {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acting: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectRawLine {
    pub line_no: usize,
    pub kind: String,
    pub raw: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectBinaural {
    pub angle: u16,
    pub distance_m: f64,
    pub voice: String,
    pub overlap_ok: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectRubySpan {
    pub base_start: usize,
    pub base_end: usize,
    pub reading: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct InspectCue {
    pub codepoint_offset: usize,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectSeEvent {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor_id: Option<String>,
    pub label: String,
    pub action: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream: Option<String>,
    pub at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<f64>,
    pub mode: String,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct InspectUtterance {
    pub id: String,
    pub display_no: usize,
    pub speaker: String,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binaural: Option<InspectBinaural>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transition: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_hint_sec: Option<u64>,
    #[serde(default)]
    pub ruby_spans: Vec<InspectRubySpan>,
    #[serde(default)]
    pub cues: BTreeMap<String, InspectCue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub anchor: Option<String>,
    #[serde(default)]
    pub se_events: Vec<InspectSeEvent>,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct ScriptInspectDocument {
    pub schema: String,
    pub mode: ScriptMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub track: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub cast: BTreeMap<String, InspectCastMember>,
    pub raw_lines: Vec<InspectRawLine>,
    pub timeline: Vec<Value>,
}

impl ScriptInspectDocument {
    pub fn to_json(&self) -> io::Result<Value> {
        serde_json::to_value(self).map_err(invalid)
    }
}

pub fn parse_japanese_binaural(input: &str) -> Option<InspectBinaural> {
    let (binaural, rest) = parse_japanese_binaural_prefix(input)?;
    rest.is_empty().then_some(binaural)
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
            voice: voice.to_owned(),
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

fn is_script_whitespace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

pub(crate) fn trim_line(text: &str) -> &str {
    text.trim_matches(is_script_whitespace)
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

pub(crate) fn split_lines(text: &str) -> Vec<&str> {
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

pub(crate) fn is_rule_line(text: &str) -> bool {
    let mut chars = text.chars();
    let is_rule = |c| matches!(c, '━' | '─' | '═' | '=' | '-' | '＝' | '―' | '～');
    chars.next().is_some_and(is_rule) && chars.next().is_some_and(is_rule) && chars.all(is_rule)
}

fn normalize_digits(text: &str) -> String {
    text.chars()
        .map(|c| {
            if ('０'..='９').contains(&c) {
                char::from(b'0' + (c as u32 - '０' as u32) as u8)
            } else {
                c
            }
        })
        .collect()
}

fn parse_positive_u64(text: &str) -> Option<u64> {
    let ascii = normalize_digits(text);
    if ascii.is_empty() || !ascii.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    ascii.parse::<u64>().ok().filter(|&v| v > 0)
}

fn format_cue_digits(input: Option<&str>) -> Option<String> {
    let raw = input.unwrap_or("1");
    let ascii = normalize_digits(raw);
    if ascii.is_empty() || !ascii.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let trimmed = ascii.trim_start_matches('0');
    Some(match trimmed.len() {
        0 => "00".to_owned(),
        1 => format!("0{trimmed}"),
        _ => trimmed.to_owned(),
    })
}

pub(crate) fn parse_track_heading(line: &str) -> Option<(String, String)> {
    let rest = line.strip_prefix("トラック")?;
    let (num_raw, title_raw) = rest.split_once(['：', ':'])?;
    let digits = normalize_digits(num_raw);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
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
    pub(crate) action: String,
    pub(crate) stream: Option<String>,
    pub(crate) owner: Option<String>,
}

fn split_continuous_suffix<'a>(label: &'a str, suffix: &str) -> Option<&'a str> {
    let rest = label.strip_suffix(suffix)?;
    Some(trim_line(
        rest.trim_end_matches(['、', ',', '，', ' ', '\t']),
    ))
}

fn is_invalid_se_meta_char(c: char) -> bool {
    is_script_whitespace(c)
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

fn validate_anchor_id(anchor: &str, line_no: usize) -> io::Result<String> {
    if !is_valid_anchor_id(anchor) {
        return Err(line_err(
            line_no,
            format!("不正な SE アンカー ID: {anchor}"),
        ));
    }
    Ok(anchor.to_owned())
}

fn resolve_actor_id(
    raw: &str,
    name_to_id: &BTreeMap<String, String>,
    cast: &BTreeMap<String, InspectCastMember>,
) -> Option<String> {
    if let Some(id) = name_to_id.get(raw) {
        return Some(id.clone());
    }
    cast.contains_key(raw).then(|| raw.to_owned())
}

pub(crate) fn parse_se_tag_prefix<'a>(
    input: &'a str,
    name_to_id: &BTreeMap<String, String>,
    cast: &BTreeMap<String, InspectCastMember>,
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
    let owner = match raw_owner {
        Some(raw) if validate_owner => Some(
            resolve_actor_id(raw, name_to_id, cast)
                .ok_or_else(|| line_err(line_no, format!("未登録 SE owner: {raw}")))?,
        ),
        Some(raw) => {
            Some(resolve_actor_id(raw, name_to_id, cast).unwrap_or_else(|| raw.to_owned()))
        }
        None => None,
    };
    let normalized_label = normalize_inline(trim_line(label_part));
    if normalized_label.is_empty() {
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
        (Some(validate_anchor_id(anchor_raw, line_no)?), tail)
    } else {
        (None, after_bracket)
    };
    let (action, label, stream) = if let Some(explicit_stream) = raw_stream {
        if normalized_label == "停止" {
            (
                "stream_stop".to_owned(),
                "停止".to_owned(),
                Some(explicit_stream.to_owned()),
            )
        } else if let Some(base) = split_continuous_suffix(&normalized_label, "停止") {
            if base.is_empty() {
                return Err(line_err(line_no, "継続 SE のラベルが空です"));
            }
            (
                "stream_stop".to_owned(),
                base.to_owned(),
                Some(explicit_stream.to_owned()),
            )
        } else if let Some(base) = split_continuous_suffix(&normalized_label, "以降") {
            if base.is_empty() {
                return Err(line_err(line_no, "継続 SE のラベルが空です"));
            }
            (
                "stream_start".to_owned(),
                base.to_owned(),
                Some(explicit_stream.to_owned()),
            )
        } else {
            (
                "stream_start".to_owned(),
                normalized_label,
                Some(explicit_stream.to_owned()),
            )
        }
    } else if let Some(base) = split_continuous_suffix(&normalized_label, "以降") {
        if base.is_empty() {
            return Err(line_err(line_no, "継続 SE のラベルが空です"));
        }
        (
            "stream_start".to_owned(),
            base.to_owned(),
            Some(base.to_owned()),
        )
    } else if let Some(base) = split_continuous_suffix(&normalized_label, "停止") {
        if base.is_empty() {
            return Err(line_err(line_no, "継続 SE のラベルが空です"));
        }
        (
            "stream_stop".to_owned(),
            base.to_owned(),
            Some(base.to_owned()),
        )
    } else {
        ("once".to_owned(), normalized_label, None)
    };
    Ok(Some((
        ParsedSe {
            is_gap,
            anchor_id,
            label,
            action,
            stream,
            owner,
        },
        rest,
    )))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeaderPrefix {
    Normal,
    Peer,
    Overlay,
    BedStart,
    BedStop,
    BedSwitch,
}

#[derive(Clone, Debug)]
struct SpeakerHeader {
    prefix: HeaderPrefix,
    cue_number: Option<String>,
    speakers: Vec<String>,
    transition: &'static str,
    duration_hint_sec: Option<u64>,
}

fn is_speaker_like_header(header: &str) -> bool {
    !header.is_empty()
        && header
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '＋' | '_' | '＆' | '(' | ')' | '・'))
}

fn parse_speaker_header(
    header_raw: &str,
    name_to_id: &BTreeMap<String, String>,
    cast_order: &[String],
    line_no: usize,
) -> io::Result<Option<SpeakerHeader>> {
    let header = header_raw.trim_end();
    let (prefix, mut rest) = if let Some(r) = header.strip_prefix("＋(裏・以降)") {
        (HeaderPrefix::BedStart, r)
    } else if let Some(r) = header.strip_prefix("＋(裏・停止)") {
        (HeaderPrefix::BedStop, r)
    } else if let Some(r) = header.strip_prefix("＋(裏・切替)") {
        (HeaderPrefix::BedSwitch, r)
    } else if let Some(r) = header.strip_prefix("＋(裏)") {
        (HeaderPrefix::Overlay, r)
    } else if let Some(r) = header.strip_prefix('＋') {
        (HeaderPrefix::Peer, r)
    } else {
        (HeaderPrefix::Normal, header)
    };
    let mut cue_number = None;
    if let Some(after_cue) = rest.strip_prefix("[＊") {
        if let Some((digits_raw, tail)) = after_cue.split_once(']') {
            let formatted = format_cue_digits((!digits_raw.is_empty()).then_some(digits_raw))
                .ok_or_else(|| line_err(line_no, "開始アンカー番号が不正です"))?;
            cue_number = Some(formatted);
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
    let has_header_syntax = prefix != HeaderPrefix::Normal || cue_number.is_some() || has_modifiers;
    let is_known =
        name_to_id.contains_key(name_expr) || name_expr == "二人" || name_expr.contains('＆');
    if !is_known {
        if has_header_syntax || is_speaker_like_header(name_expr) {
            return Err(line_err(line_no, format!("未登録話者 {header}")));
        }
        return Ok(None);
    }
    let speakers: Vec<String> = if name_expr == "二人" {
        if cast_order.len() != 2 {
            return Err(line_err(line_no, "未登録のユニゾン話者"));
        }
        cast_order.to_vec()
    } else {
        name_expr
            .split('＆')
            .map(|part| {
                name_to_id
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
    if matches!(prefix, HeaderPrefix::Peer | HeaderPrefix::Overlay) && speakers.len() != 1 {
        return Err(line_err(line_no, "並走の対象は1話者です"));
    }
    if cue_number.is_some() && !matches!(prefix, HeaderPrefix::Peer | HeaderPrefix::Overlay) {
        return Err(line_err(line_no, "並走の話者指定が必要です"));
    }
    Ok(Some(SpeakerHeader {
        prefix,
        cue_number,
        speakers,
        transition: transition.unwrap_or("normal"),
        duration_hint_sec,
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

fn classify_explicit_ruby_ahead(rest: &str) -> ExplicitRubyAhead {
    let mut base_len = 0usize;
    let mut cursor = rest;
    while let Some(ch) = cursor.chars().next() {
        if ch == '\\' {
            if let Some(after) = cursor
                .strip_prefix("\\:")
                .or_else(|| cursor.strip_prefix("\\："))
                .or_else(|| cursor.strip_prefix("\\["))
            {
                base_len += 1;
                cursor = after;
                continue;
            }
        }
        if ch == '《' {
            let after_open = cursor.strip_prefix('《').unwrap_or("");
            let Some((reading, _)) = after_open.split_once('》') else {
                return ExplicitRubyAhead::None;
            };
            if !is_valid_ruby_reading(reading) {
                return ExplicitRubyAhead::None;
            }
            return if base_len == 0 {
                ExplicitRubyAhead::EmptyBase
            } else {
                ExplicitRubyAhead::Valid
            };
        }
        if matches!(ch, '｜' | '》') {
            return ExplicitRubyAhead::None;
        }
        if ch == '[' {
            let after_open = cursor.strip_prefix('[').unwrap_or("");
            let Some((_, after_close)) = after_open.split_once(']') else {
                return if after_open.contains('《') && after_open.contains('》') {
                    ExplicitRubyAhead::UnclosedTagInBase
                } else {
                    ExplicitRubyAhead::None
                };
            };
            if let Some(after_brace) = after_close.strip_prefix('{') {
                if let Some((_, after_attr)) = after_brace.split_once('}') {
                    cursor = after_attr;
                    continue;
                }
            }
            cursor = after_close;
            continue;
        }
        if ch == ']' {
            return ExplicitRubyAhead::None;
        }
        base_len += 1;
        cursor = cursor.get(ch.len_utf8()..).unwrap_or("");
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

fn has_embedded_speaker_header(plain: &str, speaker_names: &[String]) -> bool {
    for (idx, ch) in plain.char_indices() {
        if ch != ':' && ch != '：' {
            continue;
        }
        let Some(before) = plain.get(..idx) else {
            continue;
        };
        let trimmed = before.trim_end_matches(is_script_whitespace);
        for name in speaker_names {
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
) -> Option<(String, Vec<(usize, usize)>)> {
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
    mode: ScriptMode,
    name_to_id: &BTreeMap<String, String>,
    cast: &BTreeMap<String, InspectCastMember>,
    speaker_names: &[String],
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
        if ch == '\\' {
            if let Some(rest) = cursor.strip_prefix("\\:") {
                text.push(':');
                plain.push('\0');
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix("\\：") {
                text.push('：');
                plain.push('\0');
                cursor = rest;
                continue;
            }
            if let Some(rest) = cursor.strip_prefix("\\[") {
                text.push('[');
                plain.push('\0');
                cursor = rest;
                continue;
            }
        }
        if ch == '｜' {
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
        }
        if ch == '《' {
            if let Some(after_open) = cursor.strip_prefix('《') {
                if let Some((reading, rest)) = after_open.split_once('》') {
                    if is_valid_ruby_reading(reading) {
                        let normalized = normalize_inline(&text);
                        let offset = normalized.chars().count();
                        let start = ruby_start
                            .take()
                            .or_else(|| find_kanji_run_start(&normalized, min_implicit_start))
                            .ok_or_else(|| line_err(line_no, "ルビ親文字がありません"))?;
                        if offset <= start {
                            return Err(line_err(line_no, "ルビ親文字がありません"));
                        }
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
                }
            }
        }
        if ch == '[' {
            if let Some(after_open) = cursor.strip_prefix('[') {
                if let Some((inner, after_bracket)) = after_open.split_once(']') {
                    let offset = normalize_inline(&text).chars().count();
                    if let Some(cue_digits) = inner.strip_prefix('＊') {
                        let formatted =
                            format_cue_digits((!cue_digits.is_empty()).then_some(cue_digits))
                                .ok_or_else(|| {
                                    line_err(line_no, format!("未登録タグ [{inner}]"))
                                })?;
                        let key = format!("cue_{formatted}");
                        if cues
                            .insert(
                                key,
                                InspectCue {
                                    codepoint_offset: offset,
                                },
                            )
                            .is_some()
                        {
                            return Err(line_err(line_no, "開始アンカー重複"));
                        }
                        min_implicit_start = offset;
                        plain.push('\0');
                        cursor = after_bracket;
                        continue;
                    }
                    if let Some((parsed_se, rest)) =
                        parse_se_tag_prefix(cursor, name_to_id, cast, line_no, validate_se_owner)?
                    {
                        if parsed_se.is_gap {
                            return Err(line_err(line_no, "間は独立行で指定してください"));
                        }
                        raw_events.push((offset, parsed_se));
                        min_implicit_start = offset;
                        plain.push('\0');
                        cursor = rest;
                        continue;
                    }
                    return Err(line_err(line_no, format!("未登録タグ [{inner}]")));
                }
            }
        }
        text.push(ch);
        plain.push(ch);
        cursor = cursor.get(ch.len_utf8()..).unwrap_or("");
    }

    if mode == ScriptMode::U2m && has_embedded_speaker_header(&plain, speaker_names) {
        return Err(line_err(line_no, "台詞内の話者見出し"));
    }
    let normalized = normalize_inline(&text);
    let trimmed_text = trim_line(&normalized);
    if trimmed_text.is_empty() {
        return Err(line_err(line_no, "台詞本文が空です"));
    }
    let leading = normalized
        .chars()
        .take_while(|&c| is_script_whitespace(c))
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
            "start".to_owned()
        } else if clamped == length {
            "end".to_owned()
        } else {
            let key = format!("se_cue_{}", idx + 1);
            cues.insert(
                key.clone(),
                InspectCue {
                    codepoint_offset: clamped,
                },
            );
            format!("cue:{key}")
        };
        se_events.push(InspectSeEvent {
            id: String::new(),
            anchor_id: parsed.anchor_id,
            label: parsed.label,
            action: parsed.action,
            stream: parsed.stream,
            at,
            owner: parsed.owner,
            pan: None,
            mode: "inline".to_owned(),
        });
    }
    Ok(ParsedSpeech {
        text: trimmed_text.to_owned(),
        ruby_spans,
        cues,
        se_events,
    })
}

pub(crate) fn track_se_anchors(
    events: &[InspectSeEvent],
    seen_anchors: &mut BTreeSet<String>,
    line_no: usize,
) -> io::Result<()> {
    for ev in events {
        if let Some(anchor) = &ev.anchor_id {
            if !seen_anchors.insert(anchor.clone()) {
                return Err(line_err(
                    line_no,
                    format!("SE アンカー ID が重複しています: {anchor}"),
                ));
            }
        }
    }
    Ok(())
}

fn track_se_streams(
    events: &[InspectSeEvent],
    active_streams: &mut BTreeMap<String, String>,
    line_no: usize,
) -> io::Result<()> {
    for ev in events {
        match ev.action.as_str() {
            "stream_start" => {
                let stream = ev
                    .stream
                    .as_ref()
                    .ok_or_else(|| line_err(line_no, "継続 SE に stream がありません"))?;
                if active_streams
                    .insert(stream.clone(), ev.label.clone())
                    .is_some()
                {
                    return Err(line_err(
                        line_no,
                        format!("継続 SE ストリームが既に開始されています: {stream}"),
                    ));
                }
            }
            "stream_stop" => {
                let stream = ev
                    .stream
                    .as_ref()
                    .ok_or_else(|| line_err(line_no, "継続 SE 停止に stream がありません"))?;
                if active_streams.remove(stream).is_none() {
                    return Err(line_err(
                        line_no,
                        format!("未開始の継続 SE ストリーム停止: {stream}"),
                    ));
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn track_se_streams_and_anchors(
    events: &[InspectSeEvent],
    active_streams: &mut BTreeMap<String, String>,
    seen_anchors: &mut BTreeSet<String>,
    line_no: usize,
) -> io::Result<()> {
    track_se_anchors(events, seen_anchors, line_no)?;
    track_se_streams(events, active_streams, line_no)
}

fn utterance_to_block(utt: &InspectUtterance, kind: Option<&str>) -> io::Result<Value> {
    let mut value = serde_json::to_value(utt).map_err(invalid)?;
    if let Some(kind_name) = kind {
        let obj = value
            .as_object_mut()
            .ok_or_else(|| invalid("utterance must serialize to object"))?;
        obj.insert("kind".to_owned(), Value::String(kind_name.to_owned()));
    }
    Ok(value)
}

fn build_unison_block(
    rows: Vec<(BTreeMap<String, InspectUtterance>, Vec<InspectSeEvent>)>,
    duration_hint_sec: Option<u64>,
) -> io::Result<Value> {
    let mut lines = Vec::with_capacity(rows.len());
    for (voices, se_events) in rows {
        let mut voices_map = Map::new();
        for (speaker, utt) in voices {
            voices_map.insert(speaker, utterance_to_block(&utt, None)?);
        }
        let mut line_obj = Map::new();
        line_obj.insert("voices".to_owned(), Value::Object(voices_map));
        if !se_events.is_empty() {
            line_obj.insert(
                "se_events".to_owned(),
                serde_json::to_value(se_events).map_err(invalid)?,
            );
        }
        lines.push(Value::Object(line_obj));
    }
    let mut block = Map::new();
    block.insert("kind".to_owned(), json!("unison"));
    block.insert("sync".to_owned(), json!("per_line_speech_onset"));
    block.insert("lines".to_owned(), Value::Array(lines));
    if let Some(sec) = duration_hint_sec {
        block.insert("duration_hint_sec".to_owned(), json!(sec));
    }
    Ok(Value::Object(block))
}

fn parallel_block_speakers(block: &Value) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if let Some(s) = block["lead"]["speaker"].as_str() {
        out.insert(s.to_owned());
    }
    if let Some(arr) = block["concurrent"].as_array() {
        for child in arr {
            if let Some(s) = child["speaker"].as_str() {
                out.insert(s.to_owned());
            }
        }
    }
    out
}

struct IdAllocator {
    next_block: u64,
    next_se: u64,
    next_display_no: usize,
}

impl IdAllocator {
    fn new() -> Self {
        Self {
            next_block: 1,
            next_se: 1,
            next_display_no: 1,
        }
    }

    fn alloc_block(&mut self) -> String {
        let id = format!("b{:04}", self.next_block);
        self.next_block += 1;
        id
    }

    fn alloc_se(&mut self) -> String {
        let id = format!("se{:04}", self.next_se);
        self.next_se += 1;
        id
    }

    fn alloc_display(&mut self) -> usize {
        let no = self.next_display_no;
        self.next_display_no += 1;
        no
    }

    fn assign_se_list(&mut self, value: &mut Value) {
        if let Some(arr) = value.as_array_mut() {
            for ev in arr {
                if let Some(obj) = ev.as_object_mut() {
                    obj.insert("id".to_owned(), Value::String(self.alloc_se()));
                }
            }
        }
    }

    fn assign_utterance(&mut self, node: &mut Value) {
        if let Some(obj) = node.as_object_mut() {
            obj.insert("id".to_owned(), Value::String(self.alloc_block()));
            obj.insert("display_no".to_owned(), json!(self.alloc_display()));
            if let Some(events) = obj.get_mut("se_events") {
                self.assign_se_list(events);
            }
        }
    }

    fn assign_timeline(&mut self, timeline: &mut [Value]) {
        for block in timeline {
            let kind = block["kind"].as_str().unwrap_or("").to_owned();
            match kind.as_str() {
                "utterance" | "bed_start" => {
                    self.assign_utterance(block);
                }
                "bed_stop" => {
                    if let Some(obj) = block.as_object_mut() {
                        obj.insert("id".to_owned(), Value::String(self.alloc_block()));
                    }
                }
                "se_event" => {
                    let block_id = self.alloc_block();
                    let se_id = self.alloc_se();
                    if let Some(obj) = block.as_object_mut() {
                        obj.insert("id".to_owned(), Value::String(block_id));
                        if let Some(se_obj) = obj.get_mut("se").and_then(Value::as_object_mut) {
                            se_obj.insert("id".to_owned(), Value::String(se_id));
                        }
                    }
                }
                "parallel_group" => {
                    let group_id = self.alloc_block();
                    if let Some(obj) = block.as_object_mut() {
                        obj.insert("id".to_owned(), Value::String(group_id));
                        if let Some(lead) = obj.get_mut("lead") {
                            self.assign_utterance(lead);
                        }
                        if let Some(concurrent) =
                            obj.get_mut("concurrent").and_then(Value::as_array_mut)
                        {
                            for child in concurrent {
                                self.assign_utterance(child);
                            }
                        }
                    }
                }
                "unison" => {
                    let group_id = self.alloc_block();
                    if let Some(obj) = block.as_object_mut() {
                        obj.insert("id".to_owned(), Value::String(group_id));
                        if let Some(lines) = obj.get_mut("lines").and_then(Value::as_array_mut) {
                            for line in lines {
                                let line_id = self.alloc_block();
                                if let Some(line_obj) = line.as_object_mut() {
                                    line_obj.insert("id".to_owned(), Value::String(line_id));
                                    if let Some(voices) =
                                        line_obj.get_mut("voices").and_then(Value::as_object_mut)
                                    {
                                        for voice in voices.values_mut() {
                                            self.assign_utterance(voice);
                                        }
                                    }
                                    if let Some(events) = line_obj.get_mut("se_events") {
                                        self.assign_se_list(events);
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }
}

struct SimultaneousGroup {
    duration_hint_sec: Option<u64>,
    series: Vec<(String, Vec<(usize, InspectUtterance)>)>,
}

pub(crate) struct CastMaps {
    pub(crate) cast: BTreeMap<String, InspectCastMember>,
    pub(crate) name_to_id: BTreeMap<String, String>,
    pub(crate) order: Vec<String>,
}

pub(crate) fn build_cast_maps(
    cast_input: Option<&BTreeMap<String, CastMember>>,
) -> io::Result<CastMaps> {
    let mut cast: BTreeMap<String, InspectCastMember> = BTreeMap::new();
    let mut name_to_id: BTreeMap<String, String> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();

    match cast_input {
        Some(map) if !map.is_empty() => {
            for (id, member) in map {
                if id.trim().is_empty() || member.name.trim().is_empty() {
                    return Err(invalid("cast speaker ID and name must be non-empty"));
                }
                if name_to_id.insert(member.name.clone(), id.clone()).is_some() {
                    return Err(invalid(format!(
                        "duplicate cast speaker name: {}",
                        member.name
                    )));
                }
                cast.insert(
                    id.clone(),
                    InspectCastMember {
                        display_name: member.name.clone(),
                        acting: member.acting.clone(),
                    },
                );
                order.push(id.clone());
            }
        }
        _ => {
            cast.insert(
                "solo".to_owned(),
                InspectCastMember {
                    display_name: "solo".to_owned(),
                    acting: None,
                },
            );
            name_to_id.insert("solo".to_owned(), "solo".to_owned());
            order.push("solo".to_owned());
        }
    }
    Ok(CastMaps {
        cast,
        name_to_id,
        order,
    })
}

pub fn parse_script_txt(
    text: &str,
    cast_input: Option<&BTreeMap<String, CastMember>>,
) -> io::Result<ScriptInspectDocument> {
    let mode = match cast_input {
        Some(map) if map.len() >= 2 => ScriptMode::U2m,
        _ => ScriptMode::U2,
    };

    let CastMaps {
        mut cast,
        name_to_id,
        order: cast_order,
    } = build_cast_maps(cast_input)?;

    let speaker_names: Vec<String> = cast.values().map(|m| m.display_name.clone()).collect();
    let sole_speaker = cast_order
        .first()
        .cloned()
        .unwrap_or_else(|| "solo".to_owned());

    let mut raw_lines: Vec<InspectRawLine> = Vec::new();
    let mut timeline: Vec<Value> = Vec::new();
    let mut positions: BTreeMap<String, InspectBinaural> = BTreeMap::new();
    let mut active_beds: BTreeSet<String> = BTreeSet::new();
    let mut active_streams: BTreeMap<String, String> = BTreeMap::new();
    let mut seen_anchors: BTreeSet<String> = BTreeSet::new();
    let mut sim_group: Option<SimultaneousGroup> = None;

    let mut track: Option<String> = None;
    let mut title: Option<String> = None;
    let mut direction: Option<String> = None;
    let mut active: Vec<String> = if mode == ScriptMode::U2 {
        vec![sole_speaker.clone()]
    } else {
        Vec::new()
    };
    let mut pending = false;
    let mut role: Option<&'static str> = None;
    let mut bed_starting = false;
    let mut duration_hint_sec: Option<u64> = None;
    let mut cue_number: Option<String> = None;
    let mut transition: &'static str = "normal";
    let mut last_line_no = 1usize;

    for (index, original) in split_lines(text).into_iter().enumerate() {
        let line_no = index + 1;
        last_line_no = line_no;
        let clean_raw = if index == 0 {
            original.strip_prefix('\u{feff}').unwrap_or(original)
        } else {
            original
        };
        let mut line = trim_line(clean_raw);

        if line.is_empty() {
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "blank".to_owned(),
                raw: clean_raw.to_owned(),
            });
            if mode == ScriptMode::U2m && active.len() > 1 {
                active.clear();
            }
            continue;
        }
        if is_rule_line(line) {
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "rule".to_owned(),
                raw: clean_raw.to_owned(),
            });
            continue;
        }
        if let Some((found_track, found_title)) = parse_track_heading(line) {
            if track.is_some() || !timeline.is_empty() {
                return Err(line_err(line_no, "トラック見出し重複"));
            }
            track = Some(found_track);
            title = Some(found_title);
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "track_heading".to_owned(),
                raw: clean_raw.to_owned(),
            });
            continue;
        }
        if mode == ScriptMode::U2m {
            if let Some(hint) = parse_simultaneous_start(line, line_no)? {
                if sim_group.is_some() {
                    return Err(line_err(line_no, "同時のネスト"));
                }
                if pending {
                    return Err(line_err(line_no, "並走・ユニゾンの発話がありません"));
                }
                sim_group = Some(SimultaneousGroup {
                    duration_hint_sec: hint,
                    series: Vec::new(),
                });
                active.clear();
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "parallel_start".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
            if line == "[同時終わり]" {
                let group = sim_group
                    .take()
                    .ok_or_else(|| line_err(line_no, "対応する [同時] がありません"))?;
                let first_len = group.series.first().map_or(0, |(_, rows)| rows.len());
                if group.series.len() < 2
                    || first_len == 0
                    || !group.series.iter().all(|(_, rows)| rows.len() == first_len)
                {
                    return Err(line_err(line_no, "同時発話の行数不一致"));
                }
                let mut zipped_with_lines: Vec<BTreeMap<String, (usize, InspectUtterance)>> =
                    (0..first_len).map(|_| BTreeMap::new()).collect();
                for (speaker_id, utterances) in group.series {
                    for (entry, row_map) in utterances.into_iter().zip(&mut zipped_with_lines) {
                        row_map.insert(speaker_id.clone(), entry);
                    }
                }
                for row_map in &zipped_with_lines {
                    for (utt_line_no, utt) in row_map.values() {
                        track_se_streams(&utt.se_events, &mut active_streams, *utt_line_no)?;
                    }
                }
                let zipped: Vec<(BTreeMap<String, InspectUtterance>, Vec<InspectSeEvent>)> =
                    zipped_with_lines
                        .into_iter()
                        .map(|row_map| {
                            let voices = row_map
                                .into_iter()
                                .map(|(speaker, (_, utt))| (speaker, utt))
                                .collect();
                            (voices, Vec::new())
                        })
                        .collect();
                timeline.push(build_unison_block(zipped, group.duration_hint_sec)?);
                active.clear();
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "parallel_end".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
        }
        if let Some((acting_speaker, body)) = parse_acting_line(line) {
            let trimmed_body = normalize_inline(trim_line(body));
            if trimmed_body.is_empty() {
                return Err(line_err(line_no, "演技指示が空です"));
            }
            let actor = match acting_speaker {
                Some(name) => resolve_actor_id(name, &name_to_id, &cast),
                None if cast.len() == 1 => Some(sole_speaker.clone()),
                None => None,
            }
            .ok_or_else(|| {
                line_err(
                    line_no,
                    format!(
                        "演技対象が未登録または未指定です {}",
                        acting_speaker.unwrap_or("None")
                    ),
                )
            })?;
            if let Some(member) = cast.get_mut(&actor) {
                member.acting = Some(trimmed_body);
            }
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "acting".to_owned(),
                raw: clean_raw.to_owned(),
            });
            continue;
        }
        if let Some((parsed_se, rest)) =
            parse_se_tag_prefix(line, &name_to_id, &cast, line_no, true)?
        {
            if trim_line(rest).is_empty() {
                if sim_group.is_some() {
                    return Err(line_err(line_no, "同時内の独立 SE"));
                }
                let se_mode = if parsed_se.is_gap {
                    "standalone_gap"
                } else {
                    "concurrent_next"
                };
                let se_event = InspectSeEvent {
                    id: String::new(),
                    anchor_id: parsed_se.anchor_id,
                    label: parsed_se.label,
                    action: parsed_se.action,
                    stream: parsed_se.stream,
                    at: "start".to_owned(),
                    owner: parsed_se.owner,
                    pan: None,
                    mode: se_mode.to_owned(),
                };
                track_se_streams_and_anchors(
                    std::slice::from_ref(&se_event),
                    &mut active_streams,
                    &mut seen_anchors,
                    line_no,
                )?;
                timeline.push(json!({
                    "kind": "se_event",
                    "mode": se_mode,
                    "se": se_event,
                }));
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "se_event".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
        }
        if let Some(dir_body) = parse_stage_direction_tag(line) {
            let trimmed_dir = normalize_inline(trim_line(dir_body));
            if trimmed_dir.is_empty() {
                return Err(line_err(line_no, "ト書きが空です"));
            }
            direction = Some(trimmed_dir);
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "stage_direction".to_owned(),
                raw: clean_raw.to_owned(),
            });
            continue;
        }
        if mode == ScriptMode::U2 {
            if is_section_tag(line) {
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "section".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
            if let Some(dir_body) = line
                .strip_prefix("///")
                .or_else(|| line.strip_prefix("／／／"))
            {
                let trimmed_dir = normalize_inline(trim_line(dir_body));
                if !trimmed_dir.is_empty() {
                    direction = Some(trimmed_dir);
                }
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "stage_direction".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
            if let Some(inner) = strip_standalone_parenthesized(line) {
                let trimmed_dir = normalize_inline(trim_line(inner));
                if !trimmed_dir.is_empty() {
                    direction = Some(trimmed_dir);
                }
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "stage_direction".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
        }

        let mut header_kind: Option<&'static str> = None;
        if mode == ScriptMode::U2m {
            if let Some((header_raw, body_raw)) = line.split_once('：') {
                if let Some(header) =
                    parse_speaker_header(header_raw, &name_to_id, &cast_order, line_no)?
                {
                    if pending {
                        return Err(line_err(line_no, "並走・ユニゾンの発話がありません"));
                    }
                    let is_bed = matches!(
                        header.prefix,
                        HeaderPrefix::BedStart | HeaderPrefix::BedStop | HeaderPrefix::BedSwitch
                    );
                    if is_bed {
                        if sim_group.is_some() {
                            return Err(line_err(line_no, "同時内で裏レーン指定はできません"));
                        }
                        if header.speakers.len() != 1 {
                            return Err(line_err(line_no, "裏レーンの対象は1話者です"));
                        }
                    }
                    active = header.speakers;
                    cue_number = header.cue_number;
                    transition = header.transition;
                    duration_hint_sec = header.duration_hint_sec;
                    role = match header.prefix {
                        HeaderPrefix::Overlay => Some("overlay"),
                        HeaderPrefix::Peer => Some("peer"),
                        _ => None,
                    };
                    bed_starting = matches!(
                        header.prefix,
                        HeaderPrefix::BedStart | HeaderPrefix::BedSwitch
                    );

                    if matches!(
                        header.prefix,
                        HeaderPrefix::BedStop | HeaderPrefix::BedSwitch
                    ) {
                        let actor = active
                            .first()
                            .ok_or_else(|| line_err(line_no, "裏レーンの対象話者がありません"))?;
                        if !active_beds.remove(actor) {
                            return Err(line_err(line_no, "対応する裏レーン開始がありません"));
                        }
                        timeline.push(json!({
                            "kind": "bed_stop",
                            "speaker": actor,
                        }));
                    }
                    if header.prefix == HeaderPrefix::BedStop {
                        if !trim_line(body_raw).is_empty() {
                            return Err(line_err(line_no, "裏レーン停止行に本文は書けません"));
                        }
                        active.clear();
                        bed_starting = false;
                        duration_hint_sec = None;
                        transition = "normal";
                        direction = None;
                        raw_lines.push(InspectRawLine {
                            line_no,
                            kind: "bed_stop".to_owned(),
                            raw: clean_raw.to_owned(),
                        });
                        continue;
                    }
                    header_kind = Some(match header.prefix {
                        HeaderPrefix::BedStart => "bed_start",
                        HeaderPrefix::BedSwitch => "bed_switch",
                        _ => "speaker_header",
                    });
                    pending = role.is_some() || bed_starting || active.len() > 1;
                    if let Some(group) = &mut sim_group {
                        if role.is_some()
                            || active.len() != 1
                            || group
                                .series
                                .iter()
                                .any(|(s, _)| active.first().is_some_and(|a| a == s))
                        {
                            return Err(line_err(line_no, "同時話者が不正です"));
                        }
                        if let Some(actor) = active.first() {
                            group.series.push((actor.clone(), Vec::new()));
                        }
                    }
                    line = trim_line(body_raw);
                    if line.is_empty() {
                        raw_lines.push(InspectRawLine {
                            line_no,
                            kind: header_kind.unwrap_or("speaker_header").to_owned(),
                            raw: clean_raw.to_owned(),
                        });
                        continue;
                    }
                }
            }
        }

        if active.is_empty() {
            return Err(line_err(line_no, "話者見出しが必要です"));
        }

        if let Some((binaural, rest)) = parse_japanese_binaural_prefix(line) {
            if active.len() != 1 {
                return Err(line_err(line_no, "定位の対象は1話者です"));
            }
            if let Some(actor) = active.first() {
                positions.insert(actor.clone(), binaural);
            }
            line = trim_line(rest);
            if line.is_empty() {
                raw_lines.push(InspectRawLine {
                    line_no,
                    kind: "binaural".to_owned(),
                    raw: clean_raw.to_owned(),
                });
                continue;
            }
        } else if let Some(note) = classify_non_binaural_bracketed(line) {
            match note {
                BracketedNote::InvalidBinaural(inner) => {
                    return Err(line_err(
                        line_no,
                        format!("不正なバイノーラル定位タグ: 【{inner}】"),
                    ));
                }
                BracketedNote::TrackHeader if mode == ScriptMode::U2 => {
                    raw_lines.push(InspectRawLine {
                        line_no,
                        kind: "section".to_owned(),
                        raw: clean_raw.to_owned(),
                    });
                    continue;
                }
                BracketedNote::TrackHeader => {}
                BracketedNote::Performance => {
                    raw_lines.push(InspectRawLine {
                        line_no,
                        kind: "performance".to_owned(),
                        raw: clean_raw.to_owned(),
                    });
                    continue;
                }
            }
        }

        let parsed = parse_speech(
            line,
            mode,
            &name_to_id,
            &cast,
            &speaker_names,
            line_no,
            true,
        )?;
        if sim_group.is_some() {
            track_se_anchors(&parsed.se_events, &mut seen_anchors, line_no)?;
        } else {
            track_se_streams_and_anchors(
                &parsed.se_events,
                &mut active_streams,
                &mut seen_anchors,
                line_no,
            )?;
        }

        let continuing = !pending;
        pending = false;
        let current_direction = direction.take();
        let current_transition = transition;
        transition = "normal";
        let current_duration = duration_hint_sec.take();

        let make_utt = |speaker: &str,
                        utt_role: &str,
                        anchor: Option<String>,
                        se_events: Vec<InspectSeEvent>|
         -> InspectUtterance {
            InspectUtterance {
                id: String::new(),
                display_no: 0,
                speaker: speaker.to_owned(),
                text: parsed.text.clone(),
                binaural: positions.get(speaker).cloned(),
                transition: Some(current_transition.to_owned()),
                direction: current_direction.clone(),
                duration_hint_sec: current_duration,
                ruby_spans: parsed.ruby_spans.clone(),
                cues: parsed.cues.clone(),
                role: Some(utt_role.to_owned()),
                anchor,
                se_events,
            }
        };

        if bed_starting {
            bed_starting = false;
            let actor = active
                .first()
                .ok_or_else(|| line_err(line_no, "裏レーンの対象話者がありません"))?
                .clone();
            if !active_beds.insert(actor.clone()) {
                return Err(line_err(line_no, "裏レーンが既に開始されています"));
            }
            let utt = make_utt(&actor, "bed", None, parsed.se_events);
            timeline.push(utterance_to_block(&utt, Some("bed_start"))?);
            active.clear();
            raw_lines.push(InspectRawLine {
                line_no,
                kind: header_kind.unwrap_or("bed_start").to_owned(),
                raw: clean_raw.to_owned(),
            });
        } else if active.iter().any(|actor| active_beds.contains(actor)) {
            return Err(line_err(line_no, "裏レーン継続中の自己重ね"));
        } else if let Some(group) = &mut sim_group {
            let actor = active
                .first()
                .ok_or_else(|| line_err(line_no, "同時話者が不正です"))?
                .clone();
            let (_, target_series) = group
                .series
                .last_mut()
                .ok_or_else(|| line_err(line_no, "同時話者が不正です"))?;
            let utt = make_utt(&actor, "unison", None, parsed.se_events);
            target_series.push((line_no, utt));
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "dialogue".to_owned(),
                raw: clean_raw.to_owned(),
            });
        } else if active.len() > 1 {
            let mut voices = BTreeMap::new();
            for actor in &active {
                voices.insert(actor.clone(), make_utt(actor, "unison", None, Vec::new()));
            }
            let new_block = build_unison_block(vec![(voices, parsed.se_events)], None)?;
            let appended = if continuing {
                if let Some(last) = timeline.last_mut().filter(|v| v["kind"] == "unison") {
                    if let (Some(dest), Some(src)) =
                        (last["lines"].as_array_mut(), new_block["lines"].as_array())
                    {
                        dest.extend(src.iter().cloned());
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };
            if !appended {
                timeline.push(new_block);
            }
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "dialogue".to_owned(),
                raw: clean_raw.to_owned(),
            });
        } else if let Some(role_name) = role.take() {
            let actor = active
                .first()
                .ok_or_else(|| line_err(line_no, "並走話者がありません"))?
                .clone();
            let previous = timeline
                .last_mut()
                .filter(|p| matches!(p["kind"].as_str(), Some("utterance" | "parallel_group")))
                .ok_or_else(|| line_err(line_no, "並走の先行発話が必要です"))?;
            if previous["kind"] == "utterance" {
                let mut lead = previous.take();
                if let Some(lead_obj) = lead.as_object_mut() {
                    lead_obj.remove("kind");
                    lead_obj.insert("role".to_owned(), json!("lead"));
                }
                *previous = json!({
                    "kind": "parallel_group",
                    "lead": lead,
                    "concurrent": [],
                });
            }
            if parallel_block_speakers(previous).contains(&actor) {
                return Err(line_err(line_no, "自己重ね"));
            }
            let lead_cues = previous["lead"]["cues"].as_object();
            let anchor = if let Some(num) = cue_number.take() {
                let key = format!("cue_{num}");
                if !lead_cues.is_some_and(|m| m.contains_key(&key)) {
                    return Err(line_err(line_no, format!("未定義の開始アンカー cue:{key}")));
                }
                format!("cue:{key}")
            } else {
                lead_cues
                    .and_then(|m| m.keys().find(|k| k.starts_with("cue_")))
                    .map_or_else(|| "start".to_owned(), |key| format!("cue:{key}"))
            };
            let utt = make_utt(&actor, role_name, Some(anchor), parsed.se_events);
            let utt_val = utterance_to_block(&utt, None)?;
            if let Some(arr) = previous["concurrent"].as_array_mut() {
                arr.push(utt_val);
            }
            active.clear();
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "dialogue".to_owned(),
                raw: clean_raw.to_owned(),
            });
        } else {
            let actor = active
                .first()
                .ok_or_else(|| line_err(line_no, "話者見出しが必要です"))?
                .clone();
            let utt = make_utt(&actor, "solo", None, parsed.se_events);
            timeline.push(utterance_to_block(&utt, Some("utterance"))?);
            raw_lines.push(InspectRawLine {
                line_no,
                kind: "dialogue".to_owned(),
                raw: clean_raw.to_owned(),
            });
        }
    }

    if !active_beds.is_empty() {
        return Err(line_err(last_line_no, "未停止の裏レーンがあります"));
    }
    if !active_streams.is_empty() {
        return Err(line_err(last_line_no, "未停止の継続 SE があります"));
    }
    if sim_group.is_some() {
        return Err(line_err(last_line_no, "未閉鎖の [同時] ブロックがあります"));
    }
    if pending {
        return Err(line_err(last_line_no, "並走・ユニゾンの発話がありません"));
    }

    for block in timeline.iter_mut().rev() {
        match block["kind"].as_str() {
            Some("se_event") => {
                if let Some(obj) = block.as_object_mut() {
                    obj.insert("mode".to_owned(), json!("standalone_gap"));
                    if let Some(se_obj) = obj.get_mut("se").and_then(Value::as_object_mut) {
                        se_obj.insert("mode".to_owned(), json!("standalone_gap"));
                    }
                }
            }
            Some("bed_stop") => continue,
            _ => break,
        }
    }

    let mut allocator = IdAllocator::new();
    allocator.assign_timeline(&mut timeline);

    Ok(ScriptInspectDocument {
        schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
        mode,
        track,
        title,
        cast,
        raw_lines,
        timeline,
    })
}

fn collect_max_ids(node: &Value, max_block: &mut u64, max_se: &mut u64) {
    match node {
        Value::Object(map) => {
            if let Some(id) = map.get("id").and_then(Value::as_str) {
                if let Some(num) = id.strip_prefix("se").and_then(|s| s.parse::<u64>().ok()) {
                    if num > *max_se {
                        *max_se = num;
                    }
                } else if let Some(num) = id.strip_prefix('b').and_then(|s| s.parse::<u64>().ok()) {
                    if num > *max_block {
                        *max_block = num;
                    }
                }
            }
            for child in map.values() {
                collect_max_ids(child, max_block, max_se);
            }
        }
        Value::Array(list) => {
            for child in list {
                collect_max_ids(child, max_block, max_se);
            }
        }
        _ => {}
    }
}

pub fn compile_txt_to_script_value(doc: &ScriptInspectDocument) -> io::Result<Value> {
    if doc.schema != SCRIPT_INSPECT_SCHEMA_VERSION {
        return Err(invalid(format!(
            "unsupported inspect schema: {}",
            doc.schema
        )));
    }
    let mut max_block = 0u64;
    let mut max_se = 0u64;
    for block in &doc.timeline {
        collect_max_ids(block, &mut max_block, &mut max_se);
    }
    let mut root = Map::new();
    root.insert("schema".to_owned(), json!(SCRIPT_SCHEMA_VERSION));
    root.insert("variant".to_owned(), json!("recording"));
    if let Some(track) = &doc.track {
        root.insert("track".to_owned(), json!(track));
    }
    if let Some(title) = &doc.title {
        root.insert("title".to_owned(), json!(title));
    }
    let next_block = max_block
        .checked_add(1)
        .ok_or_else(|| invalid("block ID counter exhausted"))?;
    let next_se = max_se
        .checked_add(1)
        .ok_or_else(|| invalid("SE ID counter exhausted"))?;
    root.insert(
        "next_ids".to_owned(),
        json!({
            "block": next_block,
            "se": next_se,
        }),
    );
    root.insert(
        "cast".to_owned(),
        serde_json::to_value(&doc.cast).map_err(invalid)?,
    );
    root.insert("timeline".to_owned(), Value::Array(doc.timeline.clone()));
    Ok(Value::Object(root))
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
            Some("utterance") => {
                out.push(json!({
                    "kind": "utterance",
                    "voice": canonical_dialogue_utterance(block, None),
                }));
            }
            Some("bed_start") => {
                out.push(json!({
                    "kind": "bed_start",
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

struct UtteranceRef {
    binding_key: String,
    id: String,
}

struct SeRef {
    id: String,
    anchor_id: Option<String>,
    base_sig: String,
}

fn short_hash(text: &str) -> String {
    let digest = format!("{:x}", Sha256::digest(text.as_bytes()));
    digest.chars().take(16).collect()
}

fn line_binding_key(display_no: usize, speaker: &str, text: &str) -> String {
    format!("line:{display_no}:{speaker}:{}", short_hash(text))
}

fn resolved_se_at(event: &Value, cues: Option<&Map<String, Value>>) -> String {
    let at = event["at"].as_str().unwrap_or("start");
    if let Some(cue_key) = at.strip_prefix("cue:") {
        if let Some(offset) = cues
            .and_then(|m| m.get(cue_key))
            .and_then(|c| c["codepoint_offset"].as_u64())
        {
            return format!("offset:{offset}");
        }
    }
    at.to_owned()
}

fn se_base_signature(slot: &str, event: &Value, cues: Option<&Map<String, Value>>) -> String {
    let label = event["label"].as_str().unwrap_or("");
    let action = event["action"].as_str().unwrap_or("once");
    let stream = event["stream"].as_str().unwrap_or("");
    let owner = event["owner"].as_str().unwrap_or("");
    let at = resolved_se_at(event, cues);
    format!("ctx:{slot}|{label}|{action}|{stream}|{at}|{owner}")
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

fn collect_claimed_display_nos(timeline: &[Value]) -> io::Result<BTreeSet<usize>> {
    let mut claimed = BTreeSet::new();
    let mut record = |node: &Value| -> io::Result<()> {
        if let Some(num) = parse_explicit_display_no(node)? {
            if !claimed.insert(num) {
                return Err(invalid(format!("duplicate display_no: {num}")));
            }
        }
        Ok(())
    };
    for block in timeline {
        match block["kind"].as_str() {
            Some("utterance" | "bed_start") => record(block)?,
            Some("parallel_group") => {
                record(&block["lead"])?;
                if let Some(arr) = block["concurrent"].as_array() {
                    for child in arr {
                        record(child)?;
                    }
                }
            }
            Some("unison") => {
                if let Some(lines) = block["lines"].as_array() {
                    for line in lines {
                        if let Some(voices) = line["voices"].as_object() {
                            for voice in voices.values() {
                                record(voice)?;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(claimed)
}

fn alloc_unused_display_no(
    claimed: &mut BTreeSet<usize>,
    next_no: &mut usize,
) -> io::Result<usize> {
    while claimed.contains(next_no) {
        *next_no = next_no
            .checked_add(1)
            .ok_or_else(|| invalid("display_no counter exhausted"))?;
    }
    let assigned = *next_no;
    claimed.insert(assigned);
    *next_no = next_no
        .checked_add(1)
        .ok_or_else(|| invalid("display_no counter exhausted"))?;
    Ok(assigned)
}

pub(crate) fn assign_missing_display_nos(timeline: &mut [Value]) -> io::Result<()> {
    let mut claimed = collect_claimed_display_nos(timeline)?;
    let mut next_no = 1usize;
    let mut ensure = |node: &mut Value| -> io::Result<()> {
        if parse_explicit_display_no(node)?.is_none() {
            let assigned = alloc_unused_display_no(&mut claimed, &mut next_no)?;
            if let Some(obj) = node.as_object_mut() {
                obj.insert("display_no".to_owned(), json!(assigned));
            }
        }
        Ok(())
    };
    for block in timeline {
        let kind = block["kind"].as_str().unwrap_or("").to_owned();
        match kind.as_str() {
            "utterance" | "bed_start" => ensure(block)?,
            "parallel_group" => {
                if let Some(obj) = block.as_object_mut() {
                    if let Some(lead) = obj.get_mut("lead") {
                        ensure(lead)?;
                    }
                    if let Some(concurrent) =
                        obj.get_mut("concurrent").and_then(Value::as_array_mut)
                    {
                        for child in concurrent {
                            ensure(child)?;
                        }
                    }
                }
            }
            "unison" => {
                if let Some(lines) = block.get_mut("lines").and_then(Value::as_array_mut) {
                    for line in lines {
                        if let Some(voices) = line.get_mut("voices").and_then(Value::as_object_mut)
                        {
                            for voice in voices.values_mut() {
                                ensure(voice)?;
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_utterance_and_se_refs(
    doc: &ScriptInspectDocument,
) -> io::Result<(Vec<UtteranceRef>, Vec<SeRef>)> {
    let mut claimed = collect_claimed_display_nos(&doc.timeline)?;
    let mut utterances = Vec::new();
    let mut se_refs = Vec::new();
    let mut pending_standalone: Vec<(usize, &Value)> = Vec::new();
    let mut last_display_no = 0usize;
    let mut fallback_display_no = 1usize;

    let flush_standalone =
        |pending: &mut Vec<(usize, &Value)>, next_display: Option<usize>, out: &mut Vec<SeRef>| {
            let next_label = next_display.map_or_else(|| "end".to_owned(), |n| n.to_string());
            for (prev_display, se_val) in pending.drain(..) {
                let slot = format!("between:{prev_display}:{next_label}");
                out.push(SeRef {
                    id: se_val["id"].as_str().unwrap_or("").to_owned(),
                    anchor_id: se_val["anchor_id"].as_str().map(str::to_owned),
                    base_sig: se_base_signature(&slot, se_val, None),
                });
            }
        };

    let visit_utt = |node: &Value,
                     pending: &mut Vec<(usize, &Value)>,
                     last_no: &mut usize,
                     claimed_nos: &mut BTreeSet<usize>,
                     next_fallback: &mut usize,
                     utts: &mut Vec<UtteranceRef>,
                     ses: &mut Vec<SeRef>|
     -> io::Result<usize> {
        let display_no = match parse_explicit_display_no(node)? {
            Some(num) => num,
            None => alloc_unused_display_no(claimed_nos, next_fallback)?,
        };
        if !pending.is_empty() {
            flush_standalone(pending, Some(display_no), ses);
        }
        let speaker = node["speaker"].as_str().unwrap_or("");
        let text = node["text"].as_str().unwrap_or("");
        let id = node["id"].as_str().unwrap_or("").to_owned();
        utts.push(UtteranceRef {
            binding_key: line_binding_key(display_no, speaker, text),
            id,
        });
        let cues = node["cues"].as_object();
        if let Some(arr) = node["se_events"].as_array() {
            let slot = format!("in:{display_no}");
            for ev in arr {
                ses.push(SeRef {
                    id: ev["id"].as_str().unwrap_or("").to_owned(),
                    anchor_id: ev["anchor_id"].as_str().map(str::to_owned),
                    base_sig: se_base_signature(&slot, ev, cues),
                });
            }
        }
        *last_no = display_no;
        Ok(display_no)
    };

    for block in &doc.timeline {
        match block["kind"].as_str() {
            Some("se_event") => {
                pending_standalone.push((last_display_no, &block["se"]));
            }
            Some("utterance" | "bed_start") => {
                visit_utt(
                    block,
                    &mut pending_standalone,
                    &mut last_display_no,
                    &mut claimed,
                    &mut fallback_display_no,
                    &mut utterances,
                    &mut se_refs,
                )?;
            }
            Some("parallel_group") => {
                visit_utt(
                    &block["lead"],
                    &mut pending_standalone,
                    &mut last_display_no,
                    &mut claimed,
                    &mut fallback_display_no,
                    &mut utterances,
                    &mut se_refs,
                )?;
                if let Some(arr) = block["concurrent"].as_array() {
                    for child in arr {
                        visit_utt(
                            child,
                            &mut pending_standalone,
                            &mut last_display_no,
                            &mut claimed,
                            &mut fallback_display_no,
                            &mut utterances,
                            &mut se_refs,
                        )?;
                    }
                }
            }
            Some("unison") => {
                if let Some(lines) = block["lines"].as_array() {
                    for line in lines {
                        let mut first_display = None;
                        let mut first_cues = None;
                        let voices = line["voices"].as_object();
                        if let Some(voices) = voices {
                            for voice in voices.values() {
                                let d = visit_utt(
                                    voice,
                                    &mut pending_standalone,
                                    &mut last_display_no,
                                    &mut claimed,
                                    &mut fallback_display_no,
                                    &mut utterances,
                                    &mut se_refs,
                                )?;
                                if first_display.is_none() {
                                    first_display = Some(d);
                                    first_cues = voice["cues"].as_object();
                                }
                            }
                        }
                        if let Some(arr) = line["se_events"].as_array() {
                            let slot = format!("unison:{}", first_display.unwrap_or(0));
                            for ev in arr {
                                let cues = ev["ref_speaker"]
                                    .as_str()
                                    .and_then(|s| voices.and_then(|m| m.get(s)))
                                    .and_then(|v| v["cues"].as_object())
                                    .or(first_cues);
                                se_refs.push(SeRef {
                                    id: ev["id"].as_str().unwrap_or("").to_owned(),
                                    anchor_id: ev["anchor_id"].as_str().map(str::to_owned),
                                    base_sig: se_base_signature(&slot, ev, cues),
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }
    if !pending_standalone.is_empty() {
        flush_standalone(&mut pending_standalone, None, &mut se_refs);
    }

    Ok((utterances, se_refs))
}

fn parse_se_num(id: &str) -> Option<u64> {
    id.strip_prefix("se")?.parse::<u64>().ok()
}

fn strip_occurrence_suffix(key: &str) -> Option<(&str, usize)> {
    let (base, occ_str) = key.rsplit_once('#')?;
    let occ = occ_str.parse::<usize>().ok()?;
    Some((base, occ))
}

pub fn verify_and_rebind(
    doc: &ScriptInspectDocument,
    bindings: &ScriptBindings,
) -> io::Result<ScriptBindings> {
    let current_fingerprint = dialogue_fingerprint(doc);
    if let Some(expected) = &bindings.recording_dialogue_sha256 {
        if expected != &current_fingerprint {
            return Err(invalid(
                "post-recording dialogue modification is not permitted (dialogue fingerprint mismatch)",
            ));
        }
    }

    let (utterances, se_refs) = collect_utterance_and_se_refs(doc)?;

    let mut next_line_ids = BTreeMap::new();
    if bindings.line_ids.is_empty() {
        for utt in &utterances {
            if next_line_ids
                .insert(utt.binding_key.clone(), utt.id.clone())
                .is_some()
            {
                return Err(invalid(format!(
                    "duplicate line binding key: {}",
                    utt.binding_key
                )));
            }
        }
    } else {
        if bindings.line_ids.len() != utterances.len() {
            return Err(invalid(
                "script_rebind_required: utterance count differs from existing bindings",
            ));
        }
        for utt in &utterances {
            let bound = bindings.line_ids.get(&utt.binding_key).ok_or_else(|| {
                invalid(format!(
                    "script_rebind_required: missing line binding for {}",
                    utt.binding_key
                ))
            })?;
            if next_line_ids
                .insert(utt.binding_key.clone(), bound.clone())
                .is_some()
            {
                return Err(invalid(format!(
                    "duplicate line binding key: {}",
                    utt.binding_key
                )));
            }
        }
    }

    let is_initial = bindings.recording_dialogue_sha256.is_none()
        && bindings.line_ids.is_empty()
        && bindings.se_ids.is_empty()
        && bindings.next_se_id == 0;

    let max_existing = bindings
        .se_ids
        .values()
        .filter_map(|id| parse_se_num(id))
        .max()
        .unwrap_or(0);
    let min_next_se = max_existing
        .checked_add(1)
        .ok_or_else(|| invalid("SE ID counter exhausted"))?;
    let mut next_se_counter = bindings.next_se_id.max(min_next_se);
    let alloc_new_se = |counter: &mut u64| -> io::Result<String> {
        let current = *counter;
        let next = current
            .checked_add(1)
            .ok_or_else(|| invalid("SE ID counter exhausted"))?;
        *counter = next;
        Ok(format!("se{:04}", current))
    };

    let mut old_anchored: BTreeMap<String, String> = BTreeMap::new();
    let mut old_unanchored: BTreeMap<String, Vec<(usize, String)>> = BTreeMap::new();
    for (key, id) in &bindings.se_ids {
        if let Some(anchor) = key.strip_prefix("anchor:") {
            old_anchored.insert(anchor.to_owned(), id.clone());
        } else if let Some((base, occ)) = strip_occurrence_suffix(key) {
            old_unanchored
                .entry(base.to_owned())
                .or_default()
                .push((occ, id.clone()));
        } else {
            old_unanchored
                .entry(key.clone())
                .or_default()
                .push((1, id.clone()));
        }
    }
    for group in old_unanchored.values_mut() {
        group.sort_by_key(|(occ, _)| *occ);
    }

    let mut next_se_ids = BTreeMap::new();
    let mut new_unanchored: BTreeMap<String, Vec<&SeRef>> = BTreeMap::new();

    for se_ref in &se_refs {
        if let Some(anchor) = &se_ref.anchor_id {
            if !is_valid_anchor_id(anchor) {
                return Err(invalid(format!("invalid SE anchor_id: {anchor}")));
            }
            let key = format!("anchor:{anchor}");
            if next_se_ids.contains_key(&key) {
                return Err(invalid(format!("duplicate SE anchor_id: {anchor}")));
            }
            let stable_id = if let Some(existing) = old_anchored.get(anchor) {
                existing.clone()
            } else if is_initial && !se_ref.id.is_empty() {
                if let Some(num) = parse_se_num(&se_ref.id) {
                    if num >= next_se_counter {
                        next_se_counter = num
                            .checked_add(1)
                            .ok_or_else(|| invalid("SE ID counter exhausted"))?;
                    }
                }
                se_ref.id.clone()
            } else {
                alloc_new_se(&mut next_se_counter)?
            };
            if next_se_ids.insert(key, stable_id).is_some() {
                return Err(invalid(format!("duplicate SE anchor_id: {anchor}")));
            }
        } else {
            new_unanchored
                .entry(se_ref.base_sig.clone())
                .or_default()
                .push(se_ref);
        }
    }

    for (base_sig, new_group) in new_unanchored {
        match old_unanchored.get(&base_sig) {
            Some(old_group) if old_group.len() == new_group.len() => {
                for (idx, (_, old_id)) in old_group.iter().enumerate() {
                    next_se_ids.insert(format!("{base_sig}#{}", idx + 1), old_id.clone());
                }
            }
            Some(old_group) => {
                return Err(invalid(format!(
                    "script_rebind_required: ambiguous unanchored SE match for {base_sig} (previous {}, current {})",
                    old_group.len(),
                    new_group.len()
                )));
            }
            None => {
                for (idx, se_ref) in new_group.into_iter().enumerate() {
                    let stable_id = if is_initial && !se_ref.id.is_empty() {
                        if let Some(num) = parse_se_num(&se_ref.id) {
                            if num >= next_se_counter {
                                next_se_counter = num
                                    .checked_add(1)
                                    .ok_or_else(|| invalid("SE ID counter exhausted"))?;
                            }
                        }
                        se_ref.id.clone()
                    } else {
                        alloc_new_se(&mut next_se_counter)?
                    };
                    next_se_ids.insert(format!("{base_sig}#{}", idx + 1), stable_id);
                }
            }
        }
    }

    Ok(ScriptBindings {
        recording_dialogue_sha256: Some(current_fingerprint),
        line_ids: next_line_ids,
        se_ids: next_se_ids,
        next_se_id: next_se_counter.max(bindings.next_se_id),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn two_speaker_cast() -> BTreeMap<String, CastMember> {
        BTreeMap::from([
            (
                "a".to_owned(),
                CastMember {
                    name: "葵".to_owned(),
                    acting: None,
                },
            ),
            (
                "b".to_owned(),
                CastMember {
                    name: "凛".to_owned(),
                    acting: None,
                },
            ),
        ])
    }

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
            let parsed = parse_japanese_binaural(raw);
            assert_eq!(
                parsed,
                Some(InspectBinaural {
                    angle,
                    distance_m,
                    voice: voice.to_owned(),
                    overlap_ok,
                }),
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
                parse_japanese_binaural(invalid_tag).is_none(),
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

        let compiled_value = compile_txt_to_script_value(&doc).expect("compile to script value");
        assert_eq!(compiled_value["schema"], SCRIPT_SCHEMA_VERSION);
        assert_eq!(compiled_value["variant"], "recording");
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
    fn rejects_post_recording_dialogue_change_but_allows_se_and_pause_edits() {
        let cast = two_speaker_cast();
        let original = "\
トラック1：確認
[SE: 扉]{id=door-1}
葵：【正面・中】おはよう。
凛：【右・近】おはよう！
";
        let doc1 = parse_script_txt(original, Some(&cast)).expect("parse original");
        let bindings1 = verify_and_rebind(&doc1, &ScriptBindings::default()).expect("initial bind");
        assert_eq!(
            bindings1.recording_dialogue_sha256.as_deref(),
            Some(dialogue_fingerprint(&doc1).as_str())
        );

        let edited_se_and_pause = "\
トラック1：確認
[SE(間): チャイム]{id=chime-1}
[SE: 扉]{id=door-1}
葵：【正面・中】おは[SE: 鳥の声]{id=bird-1}よう。
凛[接続=即]：【右・近】おはよう！
";
        let doc2 = parse_script_txt(edited_se_and_pause, Some(&cast)).expect("parse edited");
        assert_eq!(dialogue_fingerprint(&doc1), dialogue_fingerprint(&doc2));
        let bindings2 = verify_and_rebind(&doc2, &bindings1).expect("rebind after SE/pause edit");
        assert_eq!(bindings2.line_ids, bindings1.line_ids);
        assert_eq!(
            bindings2.se_ids.get("anchor:door-1"),
            bindings1.se_ids.get("anchor:door-1")
        );
        assert!(bindings2.se_ids.contains_key("anchor:chime-1"));
        assert!(bindings2.se_ids.contains_key("anchor:bird-1"));
        assert_ne!(
            bindings2.se_ids.get("anchor:chime-1"),
            bindings2.se_ids.get("anchor:door-1")
        );

        let altered_dialogue = "\
トラック1：確認
[SE: 扉]{id=door-1}
葵：【正面・中】こんばんは。
凛：【右・近】おはよう！
";
        let doc_bad = parse_script_txt(altered_dialogue, Some(&cast)).expect("parse altered");
        let err = verify_and_rebind(&doc_bad, &bindings1).expect_err("dialogue change rejected");
        assert!(err.to_string().contains("fingerprint"));
    }

    #[test]
    fn stops_with_script_rebind_required_on_ambiguous_se_recompile() {
        let cast = two_speaker_cast();
        let initial = "\
トラック1：曖昧検知
[SE: 足音]
葵：【正面・中】歩こう。
";
        let doc1 = parse_script_txt(initial, Some(&cast)).expect("parse initial");
        let bindings1 = verify_and_rebind(&doc1, &ScriptBindings::default()).expect("initial bind");

        let ambiguous = "\
トラック1：曖昧検知
[SE: 足音]
[SE: 足音]
葵：【正面・中】歩こう。
";
        let doc2 = parse_script_txt(ambiguous, Some(&cast)).expect("parse ambiguous");
        let err = verify_and_rebind(&doc2, &bindings1).expect_err("ambiguous SE rejected");
        assert!(
            err.to_string().contains("script_rebind_required"),
            "unexpected error: {err}"
        );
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
        let compiled_val = compile_txt_to_script_value(&doc).expect("compile");
        crate::script::compiled::load_value(compiled_val, "00".to_owned(), true)
            .expect("compiled loader agrees with zipped stream order");
    }

    #[test]
    fn verify_and_rebind_persists_monotonic_next_se_id_and_uses_unison_ref_speaker() {
        let cast = two_speaker_cast();
        let s1 = "\
トラック1：単調ID
[SE: 扉]{id=door-1}
[SE: 鐘]{id=bell-1}
葵：【正面・中】おはよう。
";
        let d1 = parse_script_txt(s1, Some(&cast)).expect("parse s1");
        let b1 = verify_and_rebind(&d1, &ScriptBindings::default()).expect("bind s1");
        assert_eq!(
            b1.se_ids.get("anchor:door-1").map(String::as_str),
            Some("se0001")
        );
        assert_eq!(
            b1.se_ids.get("anchor:bell-1").map(String::as_str),
            Some("se0002")
        );
        assert_eq!(b1.next_se_id, 3);

        let s2 = "\
トラック1：単調ID
[SE: 扉]{id=door-1}
葵：【正面・中】おはよう。
";
        let d2 = parse_script_txt(s2, Some(&cast)).expect("parse s2");
        let b2 = verify_and_rebind(&d2, &b1).expect("bind s2 after delete");
        assert_eq!(b2.se_ids.len(), 1);
        assert_eq!(b2.next_se_id, 3);

        let s3 = "\
トラック1：単調ID
[SE: 扉]{id=door-1}
[SE: チャイム]{id=chime-1}
葵：【正面・中】おはよう。
";
        let d3 = parse_script_txt(s3, Some(&cast)).expect("parse s3");
        let b3 = verify_and_rebind(&d3, &b2).expect("bind s3 after re-add");
        assert_eq!(
            b3.se_ids.get("anchor:chime-1").map(String::as_str),
            Some("se0003")
        );
        assert_eq!(b3.next_se_id, 4);

        let legacy = ScriptBindings {
            recording_dialogue_sha256: b2.recording_dialogue_sha256.clone(),
            line_ids: b2.line_ids.clone(),
            se_ids: BTreeMap::from([("anchor:door-1".to_owned(), "se0005".to_owned())]),
            next_se_id: 0,
        };
        let b_legacy = verify_and_rebind(&d3, &legacy).expect("legacy fallback");
        assert_eq!(
            b_legacy.se_ids.get("anchor:chime-1").map(String::as_str),
            Some("se0006")
        );
        assert_eq!(b_legacy.next_se_id, 7);

        let unison_doc = ScriptInspectDocument {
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
                "kind": "unison",
                "id": "b0001",
                "sync": "per_line_speech_onset",
                "lines": [{
                    "id": "b0002",
                    "voices": {
                        "a": {"id": "b0003", "speaker": "a", "text": "あいうえお", "cues": {"c1": {"codepoint_offset": 1}}},
                        "b": {"id": "b0004", "speaker": "b", "text": "かきくけこ", "cues": {"c2": {"codepoint_offset": 3}}}
                    },
                    "se_events": [{"id": "se0001", "label": "bell", "action": "once", "at": "cue:c2", "ref_speaker": "b"}]
                }]
            })],
        };
        let (_, se_refs) = collect_utterance_and_se_refs(&unison_doc).expect("collect refs");
        assert_eq!(se_refs.len(), 1);
        assert!(
            se_refs[0].base_sig.contains("|offset:3|"),
            "expected offset:3 from ref_speaker b, got {}",
            se_refs[0].base_sig
        );
    }

    #[test]
    fn verify_and_rebind_rejects_duplicate_anchor_display_no_and_counter_exhaustion() {
        let base_cast = BTreeMap::from([(
            "a".to_owned(),
            InspectCastMember {
                display_name: "葵".to_owned(),
                acting: None,
            },
        )]);

        let dup_anchor_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast.clone(),
            raw_lines: Vec::new(),
            timeline: vec![json!({
                "kind": "utterance",
                "id": "b0001",
                "display_no": 1,
                "speaker": "a",
                "text": "はい",
                "se_events": [
                    {"id": "se0001", "anchor_id": "door", "label": "tap", "action": "once", "at": "start"},
                    {"id": "se0002", "anchor_id": "door", "label": "bell", "action": "once", "at": "end"}
                ]
            })],
        };
        let err = verify_and_rebind(&dup_anchor_doc, &ScriptBindings::default())
            .expect_err("duplicate anchor_id rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let dup_display_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast.clone(),
            raw_lines: Vec::new(),
            timeline: vec![
                json!({"kind": "utterance", "id": "b0001", "display_no": 1, "speaker": "a", "text": "はい"}),
                json!({"kind": "utterance", "id": "b0002", "display_no": 1, "speaker": "a", "text": "はい"}),
            ],
        };
        let err = verify_and_rebind(&dup_display_doc, &ScriptBindings::default())
            .expect_err("duplicate display_no rejected");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let mixed_display_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast.clone(),
            raw_lines: Vec::new(),
            timeline: vec![
                json!({"kind": "utterance", "id": "b0001", "speaker": "a", "text": "はい"}),
                json!({"kind": "utterance", "id": "b0002", "display_no": 1, "speaker": "a", "text": "はい"}),
            ],
        };
        let b1 = verify_and_rebind(&mixed_display_doc, &ScriptBindings::default())
            .expect("missing + explicit display_no does not collide");
        assert_eq!(b1.line_ids.len(), 2);
        let b2 = verify_and_rebind(&mixed_display_doc, &b1).expect("unchanged rebind succeeds");
        assert_eq!(b2.line_ids, b1.line_ids);

        let max_display_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast.clone(),
            raw_lines: Vec::new(),
            timeline: vec![json!({
                "kind": "utterance",
                "id": "b0001",
                "display_no": u64::MAX,
                "speaker": "a",
                "text": "はい"
            })],
        };
        let err = verify_and_rebind(&max_display_doc, &ScriptBindings::default())
            .expect_err("u64::MAX display_no rejected without panic");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let se_added_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast.clone(),
            raw_lines: Vec::new(),
            timeline: vec![json!({
                "kind": "utterance",
                "id": "b0001",
                "display_no": 1,
                "speaker": "a",
                "text": "はい",
                "se_events": [
                    {"id": "se0001", "anchor_id": "new-se", "label": "tap", "action": "once", "at": "start"}
                ]
            })],
        };
        let mut exhausted = verify_and_rebind(
            &ScriptInspectDocument {
                schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
                mode: ScriptMode::U2,
                track: None,
                title: None,
                cast: base_cast.clone(),
                raw_lines: Vec::new(),
                timeline: vec![json!({
                    "kind": "utterance",
                    "id": "b0001",
                    "display_no": 1,
                    "speaker": "a",
                    "text": "はい"
                })],
            },
            &ScriptBindings::default(),
        )
        .expect("initial bind");
        exhausted.next_se_id = u64::MAX;
        let err = verify_and_rebind(&se_added_doc, &exhausted)
            .expect_err("u64::MAX next_se_id rejected without overflow");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);

        let initial_max_se_doc = ScriptInspectDocument {
            schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
            mode: ScriptMode::U2,
            track: None,
            title: None,
            cast: base_cast,
            raw_lines: Vec::new(),
            timeline: vec![json!({
                "kind": "utterance",
                "id": "b0001",
                "display_no": 1,
                "speaker": "a",
                "text": "はい",
                "se_events": [
                    {"id": format!("se{}", u64::MAX), "anchor_id": "door", "label": "tap", "action": "once", "at": "start"}
                ]
            })],
        };
        let err = verify_and_rebind(&initial_max_se_doc, &ScriptBindings::default())
            .expect_err("u64::MAX initial SE ID rejected without overflow");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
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
        let b1 = verify_and_rebind(&d1, &ScriptBindings::default()).expect("bind d1");
        let err = verify_and_rebind(&d2, &b1).expect_err("parallel anchor shift rejected");
        assert!(err.to_string().contains("fingerprint"));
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
