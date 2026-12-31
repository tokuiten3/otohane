use super::*;
pub(super) const SCRIPT_SCHEMA_VERSION: &str = "otohane.script.v1";
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq)]
pub enum EventAt {
    Start,
    End,
    Cue { key: String, offset: usize },
}

impl std::fmt::Display for EventAt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Start => f.write_str("start"),
            Self::End => f.write_str("end"),
            Self::Cue { key, .. } => write!(f, "cue:{key}"),
        }
    }
}

impl EventAt {
    pub(super) fn resolve(
        at: EventAnchor,
        offset: impl FnOnce(&str) -> Option<usize>,
    ) -> io::Result<Self> {
        Ok(match at {
            EventAnchor::Start => Self::Start,
            EventAnchor::End => Self::End,
            EventAnchor::Cue(key) => Self::Cue {
                offset: offset(&key).ok_or_else(|| invalid("unknown SE cue"))?,
                key,
            },
        })
    }
}
#[derive(Debug, Clone, PartialEq)]
pub enum EventTarget {
    Utterance(String),
    Standalone {
        block_id: String,
        gap_override_s: Option<f64>,
    },
}
impl EventPlacement {
    pub fn utterance(&self) -> Option<&str> {
        match &self.target {
            EventTarget::Utterance(id) => Some(id),
            EventTarget::Standalone { .. } => None,
        }
    }
    pub fn is_standalone(&self) -> bool {
        matches!(self.target, EventTarget::Standalone { .. })
    }
    pub fn gap_override_s(&self) -> Option<f64> {
        match self.target {
            EventTarget::Standalone { gap_override_s, .. } => gap_override_s,
            EventTarget::Utterance(_) => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq)]
pub struct EventPlacement {
    pub target: EventTarget,
    pub at: EventAt,
    pub owner: Option<String>,
    pub angle: Option<f64>,
    pub pan: Option<f64>,
}

#[derive(Deserialize)]
struct Document<'a> {
    schema: &'a str,
    variant: &'a str,
    timeline: Vec<BlockHeader>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum BlockKind {
    Utterance,
    BedStart,
    BedStop,
    ParallelGroup,
    Unison,
    SeEvent,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
struct BlockHeader {
    kind: BlockKind,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CompiledScript {
    raw: Value,
    headers: Vec<BlockKind>,
    blocks: Vec<TimelineBlock>,
    pub(super) joins: BTreeMap<String, UtteranceJoin>,
    pub(crate) se_anchors: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq)]
enum TimelineBlock {
    Utterance {
        source: UtteranceSource,
        slot: usize,
    },
    SeEvent {
        index: usize,
    },
}

#[derive(Debug, Clone, PartialEq)]
enum UtteranceSource {
    TopLevel(usize),
    Grouped(Value),
}

impl CompiledScript {
    pub(super) fn raw(&self) -> &Value {
        &self.raw
    }
    pub(crate) fn input_blocks(&self) -> impl Iterator<Item = (BlockKind, &Value)> {
        let timeline = &self.raw["timeline"];
        self.headers
            .iter()
            .enumerate()
            .map(move |(index, &kind)| (kind, &timeline[index]))
    }

    fn node<'a>(&'a self, block: &'a TimelineBlock) -> &'a Value {
        match block {
            TimelineBlock::Utterance {
                source: UtteranceSource::TopLevel(index),
                ..
            }
            | TimelineBlock::SeEvent { index } => &self.raw["timeline"][*index],
            TimelineBlock::Utterance {
                source: UtteranceSource::Grouped(node),
                ..
            } => node,
        }
    }

    pub(crate) fn voices(&self) -> impl Iterator<Item = (&Value, usize)> {
        self.voices_from(0)
    }

    fn voices_from(&self, start: usize) -> impl Iterator<Item = (&Value, usize)> {
        self.blocks[start..].iter().filter_map(|block| match block {
            TimelineBlock::Utterance { slot, .. } => Some((self.node(block), *slot)),
            TimelineBlock::SeEvent { .. } => None,
        })
    }

    fn angles_in_next_slot(&self, start: usize) -> BTreeMap<&str, f64> {
        let mut voices = self.voices_from(start).peekable();
        let next_slot = voices.peek().map(|(_, slot)| *slot);
        voices
            .take_while(|(_, slot)| Some(*slot) == next_slot)
            .filter_map(|(node, _)| {
                let angle = node["binaural"]["angle"].as_f64();
                Some((node["speaker"].as_str()?, angle.filter(|n| n.is_finite())?))
            })
            .collect()
    }

    pub(super) fn select_voice(&mut self, speaker: &str) {
        let mut utterances = Vec::new();
        let mut joins = BTreeMap::new();
        let timeline = &mut self.raw["timeline"];
        for block in self.blocks.drain(..) {
            if let TimelineBlock::Utterance { source, .. } = block {
                let node = match source {
                    UtteranceSource::TopLevel(index) => timeline[index].take(),
                    UtteranceSource::Grouped(node) => node,
                };
                if node["speaker"] == speaker {
                    if let Some(join) = node["id"]
                        .as_str()
                        .and_then(|id| self.joins.remove_entry(id))
                    {
                        joins.insert(join.0, join.1);
                    }
                    utterances.push(node);
                }
            }
        }
        self.joins = joins;
        self.blocks = (0..utterances.len())
            .map(|index| TimelineBlock::Utterance {
                slot: index,
                source: UtteranceSource::TopLevel(index),
            })
            .collect();
        self.headers = utterances
            .iter()
            .map(|node| {
                if node["kind"] == "bed_start" {
                    BlockKind::BedStart
                } else {
                    BlockKind::Utterance
                }
            })
            .collect();
        self.raw["timeline"] = Value::Array(utterances);
    }
}

const ROOT_KEYS: &[&str] = &[
    "schema", "variant", "track", "title", "next_ids", "cast", "timeline",
];
const NEXT_IDS_KEYS: &[&str] = &["block", "se"];
const CAST_ENTRY_KEYS: &[&str] = &["display_name", "name", "acting"];
const UTTERANCE_KEYS: &[&str] = &[
    "id",
    "kind",
    "display_no",
    "speaker",
    "text",
    "binaural",
    "transition",
    "gap_override_s",
    "direction",
    "duration_hint_sec",
    "ruby_spans",
    "cues",
    "role",
    "anchor",
    "se_events",
];
const BED_STOP_KEYS: &[&str] = &["id", "kind", "speaker"];
const SE_BLOCK_KEYS: &[&str] = &["id", "kind", "mode", "gap_override_s", "se"];
const PARALLEL_GROUP_KEYS: &[&str] = &[
    "id",
    "kind",
    "allow_solo",
    "max_overrun_ms",
    "lead",
    "concurrent",
];
const UNISON_KEYS: &[&str] = &[
    "id",
    "kind",
    "sync",
    "allow_solo",
    "duration_hint_sec",
    "lines",
];
const UNISON_LINE_KEYS: &[&str] = &["id", "allow_solo", "voices", "se_events"];
const BINAURAL_KEYS: &[&str] = &["angle", "distance_m", "voice", "overlap_ok"];
const CUE_KEYS: &[&str] = &["codepoint_offset"];
const RUBY_SPAN_KEYS: &[&str] = &["base_start", "base_end", "reading"];
const SE_EVENT_KEYS: &[&str] = &[
    "id",
    "anchor_id",
    "label",
    "action",
    "stream",
    "stream_id",
    "at",
    "owner",
    "pan",
    "mode",
];

fn check_allowed_keys(node: &Value, allowed: &[&str], context: &str) -> io::Result<()> {
    check_allowed_keys_with(node, allowed, None, context)
}
fn check_allowed_keys_with(
    node: &Value,
    allowed: &[&str],
    extra: Option<&str>,
    context: &str,
) -> io::Result<()> {
    let map = node
        .as_object()
        .ok_or_else(|| invalid(format!("expected object for {context}")))?;
    for key in map.keys() {
        if Some(key.as_str()) != extra && !allowed.contains(&key.as_str()) {
            return Err(invalid(format!("unknown script field {key} in {context}")));
        }
    }
    Ok(())
}

fn stream_id(event: &Value) -> io::Result<&str> {
    match (event["stream_id"].as_str(), event["stream"].as_str()) {
        (Some(a), Some(b)) if a != b => Err(invalid("conflicting stream_id and stream")),
        (Some(id), _) | (_, Some(id)) if !id.is_empty() => Ok(id),
        _ => Err(invalid("stream start/stop requires an explicit stream_id")),
    }
}

fn indexed_nodes<'a>(node: &'a Value, ids: &mut BTreeMap<&'a str, &'a Value>) {
    match node {
        Value::Object(map) => {
            if let Some(id) = node["id"].as_str() {
                ids.insert(id, node);
            }
            for child in map.values() {
                indexed_nodes(child, ids);
            }
        }
        Value::Array(list) => {
            for child in list {
                indexed_nodes(child, ids);
            }
        }
        _ => (),
    }
}

fn parse_script_id_num(value: &str, prefix: &str) -> io::Result<u64> {
    value
        .strip_prefix(prefix)
        .filter(|s| s.len() >= 4 && s.bytes().all(|c| c.is_ascii_digit()))
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|n| *n > 0)
        .ok_or_else(|| invalid(format!("invalid or duplicate script ID {value}")))
}

fn next_id_counters(doc: &Value) -> io::Result<(u64, u64)> {
    check_allowed_keys(&doc["next_ids"], NEXT_IDS_KEYS, "next_ids")?;
    let counter = |key: &str| {
        doc["next_ids"][key]
            .as_u64()
            .filter(|&n| n > 0)
            .ok_or_else(|| invalid("invalid next_ids"))
    };
    Ok((counter("block")?, counter("se")?))
}

fn validate_next_ids(doc: &Value) -> io::Result<()> {
    if doc.get("next_ids").is_none() {
        return Ok(());
    }
    let (block_limit, se_limit) = next_id_counters(doc)?;
    let mut nodes = BTreeMap::new();
    indexed_nodes(&doc["timeline"], &mut nodes);
    for id in nodes.into_keys() {
        let (limit, key, prefix) = if id.starts_with("se") {
            (se_limit, "se", "se")
        } else if id.starts_with('b') {
            (block_limit, "block", "b")
        } else {
            return Err(invalid(format!("invalid script ID {id}")));
        };
        let n = parse_script_id_num(id, prefix)?;
        if n >= limit {
            return Err(invalid(format!("script ID {id} exceeds next_ids.{key}")));
        }
    }
    Ok(())
}

fn utterance(
    node: &Value,
    speaker: Option<&str>,
    extra: Option<&str>,
    context: &str,
) -> io::Result<Value> {
    if node.get("allow_solo").is_some() {
        return Err(invalid("unexpected allow_solo"));
    }
    check_allowed_keys_with(node, UTTERANCE_KEYS, extra, context)?;
    if node
        .get("kind")
        .is_some_and(|value| value.as_str() != Some("utterance"))
    {
        return Err(invalid("invalid utterance kind"));
    }
    let mut block = node.clone();
    let map = block
        .as_object_mut()
        .ok_or_else(|| invalid("invalid utterance"))?;
    map.insert("kind".into(), "utterance".into());
    if let Some(speaker) = speaker {
        if map
            .get("speaker")
            .is_some_and(|value| value.as_str() != Some(speaker))
        {
            return Err(invalid("unison speaker differs from its voices key"));
        }
        map.insert("speaker".into(), speaker.into());
    }
    Ok(block)
}

fn timeline<'a>(
    blocks: impl Iterator<Item = (BlockKind, &'a Value)>,
    seen: &mut BTreeSet<(&'static str, u64)>,
) -> io::Result<Vec<TimelineBlock>> {
    let mut result = Vec::new();
    let mut slot = 0;
    let mut beds = BTreeSet::new();
    for (index, (kind, block)) in blocks.enumerate() {
        let validate_solo = |v: &Value| {
            if v.get("allow_solo").is_some_and(|n| !n.is_boolean()) {
                Err(invalid("invalid allow_solo"))
            } else {
                Ok(())
            }
        };
        let first = result.len();
        if !matches!(kind, BlockKind::ParallelGroup | BlockKind::Unison)
            && block.get("allow_solo").is_some()
        {
            return Err(invalid("unexpected allow_solo"));
        }
        match kind {
            BlockKind::ParallelGroup => {
                check_allowed_keys(block, PARALLEL_GROUP_KEYS, "parallel_group")?;
                validate_solo(block)?;
                id(block, "b", seen)?;
                non_negative(block, "max_overrun_ms")?;
                let lead = &block["lead"];
                let lead_utt = utterance(lead, None, None, "parallel_group.lead")?;
                let mut group_speakers = BTreeSet::new();
                let lead_speaker = field(lead, "speaker")?;
                group_speakers.insert(lead_speaker);
                result.push(TimelineBlock::Utterance {
                    source: UtteranceSource::Grouped(lead_utt),
                    slot,
                });
                for child in block["concurrent"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("empty parallel group"))?
                {
                    let child_utt =
                        utterance(child, None, Some("offset_ms"), "parallel_group.concurrent")?;
                    let child_speaker = field(child, "speaker")?;
                    if !group_speakers.insert(child_speaker) {
                        return Err(invalid(format!(
                            "same-speaker clip collision in parallel_group: {child_speaker}"
                        )));
                    }
                    if child
                        .get("offset_ms")
                        .is_some_and(|v| !v.as_f64().is_some_and(f64::is_finite))
                    {
                        return Err(invalid("invalid offset_ms"));
                    }
                    let anchor = field(child, "anchor")?;
                    if !matches!(field(child, "role")?, "peer" | "overlay")
                        || !(anchor == "start"
                            || anchor.strip_prefix("cue:").is_some_and(|k| {
                                !k.starts_with("se_cue_") && lead["cues"].get(k).is_some()
                            }))
                    {
                        return Err(invalid("invalid parallel role or anchor"));
                    }
                    result.push(TimelineBlock::Utterance {
                        source: UtteranceSource::Grouped(child_utt),
                        slot,
                    });
                }
                slot += 1;
            }
            BlockKind::Unison => {
                check_allowed_keys(block, UNISON_KEYS, "unison")?;
                validate_solo(block)?;
                id(block, "b", seen)?;
                if field(block, "sync")? != "per_line_speech_onset" {
                    return Err(invalid("invalid unison sync"));
                }
                check_duration_hint(block)?;
                for line in block["lines"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("invalid unison lines"))?
                {
                    check_allowed_keys(line, UNISON_LINE_KEYS, "unison.line")?;
                    validate_solo(line)?;
                    id(line, "b", seen)?;
                    let voices = line["voices"]
                        .as_object()
                        .filter(|v| v.len() >= 2)
                        .ok_or_else(|| invalid("invalid unison voices"))?;
                    for (speaker, voice) in voices {
                        let mut child = utterance(voice, Some(speaker), None, "unison.voice")?;
                        if let Some(events) = line.get("se_events") {
                            for event in events
                                .as_array()
                                .ok_or_else(|| invalid("invalid unison events"))?
                            {
                                check_allowed_keys_with(
                                    event,
                                    SE_EVENT_KEYS,
                                    Some("ref_speaker"),
                                    "unison.se_event",
                                )?;
                                let reference = optional(
                                    event,
                                    "ref_speaker",
                                    voices
                                        .keys()
                                        .next()
                                        .ok_or_else(|| invalid("invalid unison voices"))?,
                                )?;
                                if !voices.contains_key(reference) {
                                    return Err(invalid("unknown unison ref_speaker"));
                                }
                                if reference == speaker {
                                    if child.get("se_events").is_none() {
                                        child["se_events"] = Value::Array(vec![]);
                                    }
                                    let mut cloned_event = event.clone();
                                    if let Some(ev_map) = cloned_event.as_object_mut() {
                                        ev_map.remove("ref_speaker");
                                    }
                                    child["se_events"]
                                        .as_array_mut()
                                        .ok_or_else(|| invalid("invalid unison SE"))?
                                        .push(cloned_event);
                                }
                            }
                        }
                        result.push(TimelineBlock::Utterance {
                            source: UtteranceSource::Grouped(child),
                            slot,
                        });
                    }
                    slot += 1;
                }
            }
            BlockKind::BedStop => {
                id(block, "b", seen)?;
                if !beds.remove(field(block, "speaker")?)
                    || block.get("text").is_some()
                    || block.get("duration_hint_sec").is_some()
                {
                    return Err(invalid("invalid bed_stop"));
                }
                check_allowed_keys(block, BED_STOP_KEYS, "bed_stop")?;
            }
            BlockKind::BedStart | BlockKind::Utterance => {
                check_allowed_keys(block, UTTERANCE_KEYS, "utterance")?;
                result.push(TimelineBlock::Utterance {
                    source: UtteranceSource::TopLevel(index),
                    slot,
                });
                if kind == BlockKind::Utterance {
                    slot += 1;
                }
            }
            BlockKind::SeEvent => {
                check_allowed_keys(block, SE_BLOCK_KEYS, "se_event")?;
                result.push(TimelineBlock::SeEvent { index });
                if block["mode"] == "standalone_gap" {
                    slot += 1;
                }
            }
        }
        for entry in &result[first..] {
            if let TimelineBlock::Utterance { source, .. } = entry {
                let voice = match source {
                    UtteranceSource::Grouped(node) => node,
                    UtteranceSource::TopLevel(_) => block,
                };
                let speaker = field(voice, "speaker")?;
                if beds.contains(speaker) {
                    return Err(invalid(format!(
                        "same-speaker clip collision: {speaker} during bed"
                    )));
                }
                check_duration_hint(voice)?;
            }
        }
        if kind == BlockKind::BedStart {
            beds.insert(field(block, "speaker")?);
        }
    }
    if !beds.is_empty() {
        return Err(invalid("unclosed bed_start"));
    }
    Ok(result)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UtteranceJoin {
    pub gap_seconds: f64,
    pub overlap: bool,
}

fn check_duration_hint(node: &Value) -> io::Result<()> {
    if node
        .get("duration_hint_sec")
        .is_some_and(|v| v.as_u64().unwrap_or(0) == 0)
    {
        return Err(invalid("invalid duration_hint_sec"));
    }
    Ok(())
}

fn non_negative(node: &Value, key: &str) -> io::Result<Option<f64>> {
    node.get(key)
        .map(|v| {
            v.as_f64()
                .filter(|n| n.is_finite() && *n >= 0.0)
                .ok_or_else(|| invalid(format!("invalid {key}")))
        })
        .transpose()
}

fn utterance_join(block: &Value) -> io::Result<Option<UtteranceJoin>> {
    let transition = optional(block, "transition", "normal")?;
    let default = match transition {
        "normal" => None,
        "tight" | "overlap" => Some(0.0),
        _ => return Err(invalid("invalid script transition")),
    };
    Ok(non_negative(block, "gap_override_s")?
        .or(default)
        .map(|gap_seconds| UtteranceJoin {
            gap_seconds,
            overlap: transition == "overlap" && gap_seconds == 0.0,
        }))
}

fn parse_binaural(binaural: &Value) -> io::Result<(f64, LineKind)> {
    check_allowed_keys(binaural, BINAURAL_KEYS, "binaural")?;
    let angle = binaural["angle"]
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| invalid("invalid binaural angle"))?;
    let distance = binaural["distance_m"]
        .as_f64()
        .filter(|n| n.is_finite() && *n > 0.0)
        .ok_or_else(|| invalid("invalid binaural distance"))?;
    let voice = field(binaural, "voice")?;
    if !matches!(
        voice,
        "normal" | "whisper" | "voiced_whisper" | "unvoiced_whisper"
    ) {
        return Err(invalid("invalid binaural voice"));
    }
    if binaural.get("overlap_ok").is_some_and(|v| !v.is_boolean()) {
        return Err(invalid("invalid binaural overlap_ok"));
    }

    Ok((
        angle,
        LineKind::Binaural {
            angle: angle.to_string(),
            distance: distance.to_string(),
            voice: voice.into(),
        },
    ))
}

pub(super) fn field<'a>(node: &'a Value, key: &str) -> io::Result<&'a str> {
    node[key]
        .as_str()
        .ok_or_else(|| invalid(format!("missing script field {key}")))
}

fn optional<'a>(node: &'a Value, key: &str, default: &'a str) -> io::Result<&'a str> {
    if node.get(key).is_none() {
        Ok(default)
    } else {
        field(node, key)
    }
}

fn id(
    node: &Value,
    prefix: &'static str,
    seen: &mut BTreeSet<(&'static str, u64)>,
) -> io::Result<String> {
    let value = field(node, "id")?;
    let num = parse_script_id_num(value, prefix)?;
    if !seen.insert((prefix, num)) {
        return Err(invalid(format!("invalid or duplicate script ID {value}")));
    }
    Ok(value.into())
}

fn ruby_spans(spans: &Value, text: &str) -> io::Result<Vec<inspect::InspectRubySpan>> {
    let length = text.chars().count();
    let position = |span: &Value, key: &str, error: &'static str| {
        span[key]
            .as_u64()
            .and_then(|value| usize::try_from(value).ok())
            .ok_or_else(|| invalid(error))
    };
    let mut cursor = 0;
    spans
        .as_array()
        .ok_or_else(|| invalid("invalid ruby_spans"))?
        .iter()
        .map(|span| {
            check_allowed_keys(span, RUBY_SPAN_KEYS, "ruby_span")?;
            let base_start = position(span, "base_start", "invalid ruby start")?;
            let base_end = position(span, "base_end", "invalid ruby end")?;
            let reading = field(span, "reading")?;
            if base_start < cursor
                || base_end <= base_start
                || base_end > length
                || reading.is_empty()
            {
                return Err(invalid("invalid ruby span"));
            }
            cursor = base_end;
            Ok(inspect::InspectRubySpan {
                base_start,
                base_end,
                reading: reading.to_owned(),
            })
        })
        .collect()
}

pub(super) fn load(text: &str, sha256: String, interpret: bool) -> io::Result<Script> {
    let text = crate::yaml::strip_bom(text);
    let raw: Value = serde_yaml::from_str(text).map_err(invalid)?;
    load_value(raw, sha256, interpret)
}

pub(super) fn load_value(raw: Value, sha256: String, interpret: bool) -> io::Result<Script> {
    let doc = Document::deserialize(&raw).map_err(invalid)?;
    if doc.schema != SCRIPT_SCHEMA_VERSION {
        return Err(invalid("unsupported compiled script schema"));
    }
    if doc.variant != "recording" || raw.get("base_compiled_sha256").is_some() {
        return Err(invalid("invalid compiled script variant"));
    }
    check_allowed_keys(&raw, ROOT_KEYS, "root")?;
    let cast_obj = raw["cast"]
        .as_object()
        .ok_or_else(|| invalid("invalid script cast"))?;
    for (cast_id, member) in cast_obj {
        check_allowed_keys(member, CAST_ENTRY_KEYS, &format!("cast.{cast_id}"))?;
        for opt_key in CAST_ENTRY_KEYS {
            if member
                .get(*opt_key)
                .is_some_and(|v| !v.is_null() && !v.is_string())
            {
                return Err(invalid(format!("invalid cast.{cast_id}.{opt_key}")));
            }
        }
    }
    for opt_root in ["track", "title"] {
        if raw
            .get(opt_root)
            .is_some_and(|v| !v.is_null() && !v.is_string())
        {
            return Err(invalid(format!("invalid script field {opt_root}")));
        }
    }
    validate_next_ids(&raw)?;
    let mut seen = BTreeSet::new();
    let headers = doc.timeline.into_iter().map(|header| header.kind).collect();
    let mut compiled = CompiledScript {
        raw,
        headers,
        blocks: Vec::new(),
        se_anchors: BTreeMap::new(),
        joins: BTreeMap::new(),
    };
    compiled.blocks = timeline(compiled.input_blocks(), &mut seen)?;
    let mut script = Script {
        compiled: None,
        readings: Default::default(),
        sha256,
        lines: vec![],
        events: BTreeMap::new(),
    };
    let mut streams = BTreeMap::new();
    let mut angles = BTreeMap::new();
    let mut se_anchors = BTreeMap::new();
    let mut joins = BTreeMap::new();
    let mut seen_display_nos = BTreeSet::new();
    for (index, entry) in compiled.blocks.iter().enumerate() {
        let block = compiled.node(entry);
        let block_id = id(block, "b", &mut seen)?;
        let (events, target, lookahead_angles) = match entry {
            TimelineBlock::Utterance { .. } => {
                if let Some(display_no) = inspect::parse_explicit_display_no(block)? {
                    if !seen_display_nos.insert(display_no) {
                        return Err(invalid(format!("duplicate display_no: {display_no}")));
                    }
                }
                let speaker = field(block, "speaker")?;
                if compiled.raw()["cast"].get(speaker).is_none() {
                    return Err(invalid("unknown script speaker"));
                }
                let text = field(block, "text")?;
                if text.trim().is_empty() || !text.nfc().eq(text.chars()) {
                    return Err(invalid("utterance requires NFC text"));
                }
                if let Some(join) = utterance_join(block)? {
                    joins.insert(block_id.clone(), join);
                }
                if let Some(spans) = block.get("ruby_spans") {
                    if let Some(reading) = txt::build_reading_map(text, &ruby_spans(spans, text)?) {
                        script.readings.insert(block_id.clone(), reading);
                    }
                }
                if let Some(cues) = block.get("cues") {
                    for cue in cues
                        .as_object()
                        .ok_or_else(|| invalid("invalid cues"))?
                        .values()
                    {
                        check_allowed_keys(cue, CUE_KEYS, "cue")?;
                        if !cue["codepoint_offset"]
                            .as_u64()
                            .and_then(|n| usize::try_from(n).ok())
                            .is_some_and(|n| n <= text.chars().count())
                        {
                            return Err(invalid("cue outside utterance"));
                        }
                    }
                }
                if let Some(binaural) = block.get("binaural").filter(|v| !v.is_null()) {
                    let (angle, kind) = parse_binaural(binaural)?;
                    script.lines.push(Line {
                        id: format!("{block_id}:binaural"),
                        line_number: script.lines.len() + 1,
                        kind,
                    });

                    angles.insert(speaker, angle);
                }
                script.lines.push(Line {
                    id: block_id.clone(),
                    line_number: script.lines.len() + 1,
                    kind: LineKind::Dialogue(text.into()),
                });
                let events = match block.get("se_events") {
                    None => &[][..],
                    Some(events) => events
                        .as_array()
                        .ok_or_else(|| invalid("invalid se_events"))?
                        .as_slice(),
                };
                (events, EventTarget::Utterance(block_id), BTreeMap::new())
            }
            TimelineBlock::SeEvent { .. } => {
                let standalone = match optional(block, "mode", "concurrent_next")? {
                    "standalone_gap" => true,
                    "concurrent_next" => false,
                    _ => return Err(invalid("invalid SE mode")),
                };
                let gap_override_s = non_negative(block, "gap_override_s")?;
                if gap_override_s.is_some() && !standalone {
                    return Err(invalid("gap_override_s requires standalone_gap mode"));
                }
                let next = compiled
                    .voices_from(index + 1)
                    .next()
                    .map(|(node, _)| field(node, "id"))
                    .transpose()?
                    .map(str::to_owned);
                let target =
                    if standalone {
                        EventTarget::Standalone {
                            block_id,
                            gap_override_s,
                        }
                    } else {
                        EventTarget::Utterance(next.ok_or_else(|| {
                            invalid("concurrent_next requires a following utterance")
                        })?)
                    };
                (
                    std::slice::from_ref(&block["se"]),
                    target,
                    if standalone {
                        BTreeMap::new()
                    } else {
                        compiled.angles_in_next_slot(index + 1)
                    },
                )
            }
        };
        for event in events {
            check_allowed_keys(event, SE_EVENT_KEYS, "se_event")?;
            let key = id(event, "se", &mut seen)?;
            if let Some(anchor_val) = event.get("anchor_id").filter(|v| !v.is_null()) {
                let anchor = anchor_val
                    .as_str()
                    .filter(|s| txt::is_valid_anchor_id(s))
                    .ok_or_else(|| invalid("invalid SE anchor_id"))?;
                if se_anchors.insert(anchor.to_owned(), key.clone()).is_some() {
                    return Err(invalid(format!("duplicate SE anchor_id {anchor}")));
                }
            }
            let at = EventAnchor::parse(optional(event, "at", "start")?)
                .ok_or_else(|| invalid("unknown SE cue"))?;
            let at = EventAt::resolve(at, |key| match entry {
                TimelineBlock::Utterance { .. } => {
                    usize::try_from(block["cues"][key]["codepoint_offset"].as_u64()?).ok()
                }
                TimelineBlock::SeEvent { .. } => None,
            })?;
            let (mode, label, linked_start) = match optional(event, "action", "once")? {
                "once" => (CueMode::OneShot, field(event, "label")?.to_owned(), None),
                "stream_start" => {
                    let label = field(event, "label")?.to_owned();
                    if streams
                        .insert(stream_id(event)?, (key.clone(), label.clone()))
                        .is_some()
                    {
                        return Err(invalid("stream already active"));
                    }
                    (CueMode::Start, label, None)
                }
                "stream_stop" => {
                    let (start, label) = streams
                        .remove(stream_id(event)?)
                        .ok_or_else(|| invalid("inactive stream"))?;
                    (CueMode::Stop, label, Some(start))
                }
                _ => return Err(invalid("invalid SE action")),
            };
            if label.trim().is_empty() {
                return Err(invalid("empty SE label"));
            }
            let owner: Option<String> =
                serde_json::from_value(event["owner"].clone()).map_err(invalid)?;
            if owner
                .as_ref()
                .is_some_and(|k| compiled.raw()["cast"].get(k).is_none())
            {
                return Err(invalid("unknown SE owner"));
            }
            let pan: Option<f64> = serde_json::from_value(event["pan"].clone()).map_err(invalid)?;
            if pan.is_some_and(|p| !(-1.0..=1.0).contains(&p)) {
                return Err(invalid("invalid SE pan"));
            }
            if interpret {
                let resolved_angle = owner
                    .as_deref()
                    .and_then(|s| lookahead_angles.get(s).or_else(|| angles.get(s)).copied());
                script.events.insert(
                    key.clone(),
                    EventPlacement {
                        target: target.clone(),
                        angle: resolved_angle,
                        owner,
                        pan,
                        at,
                    },
                );
                script.lines.push(Line {
                    id: key,
                    line_number: script.lines.len() + 1,
                    kind: LineKind::Se {
                        mode,
                        label,
                        linked_start,
                    },
                });
            }
        }
    }
    if !streams.is_empty() {
        return Err(invalid("unclosed stream"));
    }
    compiled.se_anchors = se_anchors;
    compiled.joins = joins;
    script.compiled = Some(compiled);
    Ok(script)
}
