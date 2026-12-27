use super::*;
use serde::Deserialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, PartialEq)]
pub struct EventPlacement {
    pub offset: Option<usize>,
    pub standalone: bool,
    pub gap_override_s: Option<f64>,
    pub utterance: Option<String>,
    pub at: String,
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
    headers: Vec<BlockHeader>,
    blocks: Vec<TimelineBlock>,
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

impl std::ops::Deref for CompiledScript {
    type Target = Value;

    fn deref(&self) -> &Value {
        &self.raw
    }
}

impl CompiledScript {
    pub(crate) fn input_blocks(&self) -> impl Iterator<Item = (BlockKind, &Value)> {
        let timeline = &self.raw["timeline"];
        self.headers
            .iter()
            .enumerate()
            .map(move |(index, header)| (header.kind, &timeline[index]))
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
        self.blocks.iter().filter_map(|block| match block {
            TimelineBlock::Utterance { slot, .. } => Some((self.node(block), *slot)),
            TimelineBlock::SeEvent { .. } => None,
        })
    }

    pub(super) fn select_voice(&mut self, speaker: &str) {
        let mut utterances = Vec::new();
        let timeline = &mut self.raw["timeline"];
        for block in self.blocks.drain(..) {
            if let TimelineBlock::Utterance { source, .. } = block {
                let node = match source {
                    UtteranceSource::TopLevel(index) => timeline[index].take(),
                    UtteranceSource::Grouped(node) => node,
                };
                if node["speaker"] == speaker {
                    utterances.push(node);
                }
            }
        }
        self.blocks = (0..utterances.len())
            .map(|index| TimelineBlock::Utterance {
                slot: index,
                source: UtteranceSource::TopLevel(index),
            })
            .collect();
        self.headers = utterances
            .iter()
            .map(|node| BlockHeader {
                kind: if node["kind"] == "bed_start" {
                    BlockKind::BedStart
                } else {
                    BlockKind::Utterance
                },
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
const UTTERANCE_TOP_KEYS: &[&str] = &[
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
const UTTERANCE_GROUPED_KEYS: &[&str] = &[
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
const CONCURRENT_UTTERANCE_KEYS: &[&str] = &[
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
    "offset_ms",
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
const UNISON_SE_EVENT_KEYS: &[&str] = &[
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
    "ref_speaker",
];

fn check_allowed_keys(node: &Value, allowed: &[&str], context: &str) -> io::Result<()> {
    let map = node
        .as_object()
        .ok_or_else(|| invalid(format!("expected object for {context}")))?;
    for key in map.keys() {
        if !allowed.contains(&key.as_str()) {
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
    let rest = value
        .strip_prefix(prefix)
        .ok_or_else(|| invalid(format!("invalid or duplicate script ID {value}")))?;
    if rest.len() < 4 || !rest.bytes().all(|c| c.is_ascii_digit()) {
        return Err(invalid(format!("invalid or duplicate script ID {value}")));
    }
    let num = rest
        .parse::<u64>()
        .map_err(|_| invalid(format!("invalid or duplicate script ID {value}")))?;
    if num == 0 {
        return Err(invalid(format!("invalid or duplicate script ID {value}")));
    }
    Ok(num)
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
    allowed_keys: &[&str],
    context: &str,
) -> io::Result<Value> {
    if node.get("allow_solo").is_some() {
        return Err(invalid("unexpected allow_solo"));
    }
    check_allowed_keys(node, allowed_keys, context)?;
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
                if block
                    .get("max_overrun_ms")
                    .is_some_and(|v| !v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.))
                {
                    return Err(invalid("invalid max_overrun_ms"));
                }
                let lead = &block["lead"];
                let lead_utt =
                    utterance(lead, None, UTTERANCE_GROUPED_KEYS, "parallel_group.lead")?;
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
                    let child_utt = utterance(
                        child,
                        None,
                        CONCURRENT_UTTERANCE_KEYS,
                        "parallel_group.concurrent",
                    )?;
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
                if block
                    .get("duration_hint_sec")
                    .is_some_and(|v| v.as_u64().unwrap_or(0) == 0)
                {
                    return Err(invalid("invalid duration_hint_sec"));
                }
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
                        let mut child = utterance(
                            voice,
                            Some(speaker),
                            UTTERANCE_GROUPED_KEYS,
                            "unison.voice",
                        )?;
                        if let Some(events) = line.get("se_events") {
                            for event in events
                                .as_array()
                                .ok_or_else(|| invalid("invalid unison events"))?
                            {
                                check_allowed_keys(event, UNISON_SE_EVENT_KEYS, "unison.se_event")?;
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
                check_allowed_keys(block, UTTERANCE_TOP_KEYS, "utterance")?;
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
                if voice
                    .get("duration_hint_sec")
                    .is_some_and(|v| v.as_u64().unwrap_or(0) == 0)
                {
                    return Err(invalid("invalid duration_hint_sec"));
                }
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

#[derive(Debug, Clone, Copy)]
pub struct UtteranceJoin {
    pub gap_seconds: f64,
    pub overlap: bool,
}

pub(super) fn utterances(doc: Option<&Value>) -> impl Iterator<Item = (&str, &Value)> {
    let mut nodes = BTreeMap::new();
    if let Some(doc) = doc {
        indexed_nodes(&doc["timeline"], &mut nodes);
    }
    nodes
        .into_iter()
        .filter(|(_, node)| node["text"].is_string())
}

pub(super) fn pause_targets(doc: Option<&Value>) -> io::Result<BTreeMap<String, UtteranceJoin>> {
    let mut result = BTreeMap::new();
    for (id, block) in utterances(doc) {
        let default = match optional(block, "transition", "normal")? {
            "normal" => None,
            "tight" | "overlap" => Some(0.0),
            _ => return Err(invalid("invalid script transition")),
        };
        let seconds = block
            .get("gap_override_s")
            .map(|v| {
                v.as_f64()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .ok_or_else(|| invalid("invalid gap_override_s"))
            })
            .transpose()?
            .or(default);
        if let Some(seconds) = seconds {
            result.insert(
                id.into(),
                UtteranceJoin {
                    gap_seconds: seconds,
                    overlap: block["transition"] == "overlap" && seconds == 0.0,
                },
            );
        }
    }
    Ok(result)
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

pub(super) fn load(
    _path: &Path,
    text: &str,
    sha256: String,
    interpret: bool,
) -> io::Result<Script> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: Value = serde_yaml::from_str(text).map_err(invalid)?;
    load_parsed(raw, sha256, interpret)
}

pub(super) fn load_value(raw: Value, sha256: String, interpret: bool) -> io::Result<Script> {
    load_parsed(raw, sha256, interpret)
}

fn load_parsed(raw: Value, sha256: String, interpret: bool) -> io::Result<Script> {
    let doc = Document::deserialize(&raw).map_err(invalid)?;
    if doc.schema != txt::SCRIPT_SCHEMA_VERSION {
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
    let headers = doc.timeline;
    let mut compiled = CompiledScript {
        raw,
        headers,
        blocks: Vec::new(),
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
    let mut seen_anchors = BTreeSet::new();
    let mut seen_display_nos = BTreeSet::new();
    for (index, entry) in compiled.blocks.iter().enumerate() {
        let block = compiled.node(entry);
        let block_id = id(block, "b", &mut seen)?;
        let (events, utterance, standalone, gap_override_s, lookahead_angles) = match entry {
            TimelineBlock::Utterance { .. } => {
                if let Some(display_no) = txt::parse_explicit_display_no(block)? {
                    if !seen_display_nos.insert(display_no) {
                        return Err(invalid(format!("duplicate display_no: {display_no}")));
                    }
                }
                let speaker = field(block, "speaker")?;
                if compiled["cast"].get(speaker).is_none() {
                    return Err(invalid("unknown script speaker"));
                }
                let text = field(block, "text")?;
                if text.trim().is_empty() || !text.nfc().eq(text.chars()) {
                    return Err(invalid("utterance requires NFC text"));
                }
                if !matches!(
                    optional(block, "transition", "normal")?,
                    "normal" | "tight" | "overlap"
                ) {
                    return Err(invalid("invalid script transition"));
                }
                if block
                    .get("gap_override_s")
                    .is_some_and(|v| !v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.0))
                {
                    return Err(invalid("invalid gap_override_s"));
                }
                if let Some(spans) = block.get("ruby_spans") {
                    let chars: Vec<_> = text.chars().collect();
                    let mut mapped = String::new();
                    let mut coordinates = Vec::new();
                    let mut cursor = 0;
                    for span in spans
                        .as_array()
                        .ok_or_else(|| invalid("invalid ruby_spans"))?
                    {
                        check_allowed_keys(span, RUBY_SPAN_KEYS, "ruby_span")?;
                        let start = span["base_start"]
                            .as_u64()
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| invalid("invalid ruby start"))?;
                        let end = span["base_end"]
                            .as_u64()
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| invalid("invalid ruby end"))?;
                        let reading = field(span, "reading")?;
                        if start < cursor || end <= start || end > chars.len() || reading.is_empty()
                        {
                            return Err(invalid("invalid ruby span"));
                        }
                        for (i, &c) in chars.iter().enumerate().take(start).skip(cursor) {
                            mapped.push(c);
                            coordinates.push((i, i + 1));
                        }
                        for c in reading.chars() {
                            mapped.push(c);
                            coordinates.push((start, end));
                        }
                        cursor = end;
                    }
                    if cursor > 0 {
                        for (i, &c) in chars.iter().enumerate().skip(cursor) {
                            mapped.push(c);
                            coordinates.push((i, i + 1));
                        }
                        script
                            .readings
                            .insert(block_id.clone(), (mapped, coordinates));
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
                    script.lines.push(Line {
                        id: format!("{block_id}:binaural"),
                        line_number: script.lines.len() + 1,
                        kind: LineKind::Binaural {
                            angle: angle.to_string(),
                            distance: distance.to_string(),
                            voice: voice.into(),
                        },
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
                (events, Some(block_id), false, None, BTreeMap::new())
            }
            TimelineBlock::SeEvent { .. } => {
                let standalone = match optional(block, "mode", "concurrent_next")? {
                    "standalone_gap" => true,
                    "concurrent_next" => false,
                    _ => return Err(invalid("invalid SE mode")),
                };
                let gap_override_s = block
                    .get("gap_override_s")
                    .map(|v| {
                        v.as_f64()
                            .filter(|n| n.is_finite() && *n >= 0.0)
                            .ok_or_else(|| invalid("invalid gap_override_s"))
                    })
                    .transpose()?;
                if gap_override_s.is_some() && !standalone {
                    return Err(invalid("gap_override_s requires standalone_gap mode"));
                }
                let next_entry = compiled.blocks[index + 1..]
                    .iter()
                    .find(|b| matches!(b, TimelineBlock::Utterance { .. }));
                let next_block = next_entry.map(|b| compiled.node(b));
                let mut lookahead = BTreeMap::new();
                if !standalone {
                    if let Some(TimelineBlock::Utterance {
                        slot: next_slot, ..
                    }) = next_entry
                    {
                        let next_slot = *next_slot;
                        for b in &compiled.blocks[index + 1..] {
                            match b {
                                TimelineBlock::Utterance { slot, .. } if *slot == next_slot => {
                                    let node = compiled.node(b);
                                    if let (Some(s), Some(a)) = (
                                        node["speaker"].as_str(),
                                        node["binaural"]["angle"]
                                            .as_f64()
                                            .filter(|n| n.is_finite()),
                                    ) {
                                        lookahead.insert(s, a);
                                    }
                                }
                                TimelineBlock::Utterance { .. } => break,
                                TimelineBlock::SeEvent { .. } => {}
                            }
                        }
                    }
                }
                let next = next_block
                    .map(|b| field(b, "id"))
                    .transpose()?
                    .map(str::to_owned);
                if !standalone && next.is_none() {
                    return Err(invalid("concurrent_next requires a following utterance"));
                }
                (
                    std::slice::from_ref(&block["se"]),
                    next.filter(|_| !standalone),
                    standalone,
                    gap_override_s,
                    lookahead,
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
                if !seen_anchors.insert(anchor.to_owned()) {
                    return Err(invalid(format!("duplicate SE anchor_id {anchor}")));
                }
            }
            let at = optional(event, "at", "start")?;
            let valid_at = match entry {
                TimelineBlock::SeEvent { .. } => matches!(at, "start" | "end"),
                TimelineBlock::Utterance { .. } => {
                    matches!(at, "start" | "end")
                        || at
                            .strip_prefix("cue:")
                            .is_some_and(|k| block["cues"].get(k).is_some())
                }
            };
            if !valid_at {
                return Err(invalid("unknown SE cue"));
            }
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
                .is_some_and(|k| compiled["cast"].get(k).is_none())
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
                let offset = at
                    .strip_prefix("cue:")
                    .and_then(|id| block["cues"][id]["codepoint_offset"].as_u64())
                    .map(usize::try_from)
                    .transpose()
                    .map_err(|_| invalid("cue offset exceeds platform limit"))?;
                script.events.insert(
                    key.clone(),
                    EventPlacement {
                        offset,
                        angle: resolved_angle,
                        owner,
                        pan,
                        at: at.into(),
                        utterance: utterance.clone(),
                        standalone,
                        gap_override_s,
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
    script.compiled = Some(compiled);
    Ok(script)
}
