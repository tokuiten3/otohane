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
    #[serde(borrow)]
    base_compiled_sha256: Option<&'a str>,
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

fn stream_id(event: &Value) -> io::Result<&str> {
    match (event["stream_id"].as_str(), event["stream"].as_str()) {
        (Some(a), Some(b)) if a != b => Err(invalid("conflicting stream_id and stream")),
        (Some(id), _) | (_, Some(id)) if !id.is_empty() => Ok(id),
        _ => Err(invalid("stream start/stop requires an explicit stream_id")),
    }
}

fn strip_editable(node: &mut Value) {
    if let Some(map) = node.as_object_mut() {
        for key in [
            "se_events",
            "transition",
            "gap_override_s",
            "cues",
            "offset_ms",
            "max_overrun_ms",
            "allow_solo",
        ] {
            map.remove(key);
        }
        for key in ["lead", "concurrent", "lines"] {
            if let Some(child) = map.get_mut(key) {
                strip_editable(child);
            }
        }
        if let Some(voices) = map.get_mut("voices").and_then(Value::as_object_mut) {
            for voice in voices.values_mut() {
                strip_editable(voice);
            }
            let ordered = std::mem::take(voices)
                .into_iter()
                .map(|(name, voice)| Value::Array(vec![Value::String(name), voice]))
                .collect();
            map.insert("voices".into(), Value::Array(ordered));
        }
    } else if let Some(list) = node.as_array_mut() {
        for child in list {
            strip_editable(child);
        }
    }
}
fn structure(mut doc: Value) -> Value {
    let Some(top) = doc.as_object_mut() else {
        return doc;
    };
    for key in ["variant", "base_compiled_sha256", "next_ids"] {
        top.remove(key);
    }
    if let Some(blocks) = top.get_mut("timeline").and_then(Value::as_array_mut) {
        blocks.retain(|b| b["kind"] != "se_event");
        for block in blocks {
            strip_editable(block);
        }
    }
    doc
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

fn next_id_counters(doc: &Value) -> io::Result<(u64, u64)> {
    let counter = |key: &str| {
        doc["next_ids"][key]
            .as_u64()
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
        let (limit, key, rest) = if let Some(rest) = id.strip_prefix("se") {
            (se_limit, "se", Some(rest))
        } else {
            (block_limit, "block", id.strip_prefix('b'))
        };
        if rest
            .and_then(|n| n.parse::<u64>().ok())
            .is_some_and(|n| n >= limit)
        {
            return Err(invalid(format!("script ID {id} exceeds next_ids.{key}")));
        }
    }
    Ok(())
}

fn validate_edit_ids(edit: &Value, base: &Value) -> io::Result<()> {
    let mut issued = BTreeMap::new();
    let mut current = BTreeMap::new();
    indexed_nodes(&base["timeline"], &mut issued);
    indexed_nodes(&edit["timeline"], &mut current);
    let (edit_block, edit_se) = next_id_counters(edit)?;
    let (base_block, base_se) = next_id_counters(base)?;
    if edit_block < base_block || edit_se < base_se {
        return Err(invalid("next_ids decreased"));
    }
    for (id, node) in current {
        if let Some(original) = issued.get(id) {
            if let Some(cues) = original["cues"].as_object() {
                for (key, cue) in cues {
                    if node["cues"].get(key) != Some(cue) {
                        return Err(invalid(format!("recording cue changed: {id}.{key}")));
                    }
                }
            }
        } else {
            let (base_limit, rest) = if let Some(rest) = id.strip_prefix("se") {
                (base_se, Some(rest))
            } else {
                (base_block, id.strip_prefix('b'))
            };
            if rest
                .and_then(|n| n.parse::<u64>().ok())
                .is_some_and(|n| n < base_limit)
            {
                return Err(invalid(format!("retired script ID {id}")));
            }
        }
    }
    Ok(())
}

fn utterance(node: &Value, speaker: Option<&str>) -> io::Result<Value> {
    if node.get("allow_solo").is_some() {
        return Err(invalid("unexpected allow_solo"));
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
    seen: &mut BTreeSet<String>,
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
                validate_solo(block)?;
                id(block, "b", seen)?;
                if block
                    .get("max_overrun_ms")
                    .is_some_and(|v| !v.as_f64().is_some_and(|n| n.is_finite() && n >= 0.))
                {
                    return Err(invalid("invalid max_overrun_ms"));
                }
                let lead = &block["lead"];
                result.push(TimelineBlock::Utterance {
                    source: UtteranceSource::Grouped(utterance(lead, None)?),
                    slot,
                });
                for child in block["concurrent"]
                    .as_array()
                    .filter(|v| !v.is_empty())
                    .ok_or_else(|| invalid("empty parallel group"))?
                {
                    if child
                        .get("offset_ms")
                        .is_some_and(|v| !v.as_f64().is_some_and(f64::is_finite))
                    {
                        return Err(invalid("invalid offset_ms"));
                    }
                    let anchor = field(child, "anchor")?;
                    if !matches!(field(child, "role")?, "peer" | "overlay")
                        || !(anchor == "start"
                            || anchor
                                .strip_prefix("cue:")
                                .is_some_and(|k| lead["cues"].get(k).is_some()))
                    {
                        return Err(invalid("invalid parallel role or anchor"));
                    }
                    result.push(TimelineBlock::Utterance {
                        source: UtteranceSource::Grouped(utterance(child, None)?),
                        slot,
                    });
                }
                slot += 1;
            }
            BlockKind::Unison => {
                validate_solo(block)?;
                id(block, "b", seen)?;
                if field(block, "sync")? != "per_line_speech_onset" {
                    return Err(invalid("invalid unison sync"));
                }
                for line in block["lines"]
                    .as_array()
                    .ok_or_else(|| invalid("invalid unison lines"))?
                {
                    validate_solo(line)?;
                    id(line, "b", seen)?;
                    let voices = line["voices"]
                        .as_object()
                        .filter(|v| v.len() >= 2)
                        .ok_or_else(|| invalid("invalid unison voices"))?;
                    for (speaker, voice) in voices {
                        let mut child = utterance(voice, Some(speaker))?;
                        if let Some(events) = line.get("se_events") {
                            for event in events
                                .as_array()
                                .ok_or_else(|| invalid("invalid unison events"))?
                            {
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
                                    child["se_events"]
                                        .as_array_mut()
                                        .ok_or_else(|| invalid("invalid unison SE"))?
                                        .push(event.clone());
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
            }
            BlockKind::BedStart | BlockKind::Utterance => {
                result.push(TimelineBlock::Utterance {
                    source: UtteranceSource::TopLevel(index),
                    slot,
                });
                if kind == BlockKind::Utterance {
                    slot += 1;
                }
            }
            BlockKind::SeEvent => {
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

fn id(node: &Value, prefix: &str, seen: &mut BTreeSet<String>) -> io::Result<String> {
    let value = field(node, "id")?;
    if !value
        .strip_prefix(prefix)
        .is_some_and(|n| n.len() >= 4 && n.bytes().all(|c| c.is_ascii_digit()))
        || !seen.insert(value.into())
    {
        return Err(invalid(format!("invalid or duplicate script ID {value}")));
    }
    Ok(value.into())
}

pub(super) fn base_path(path: &Path) -> io::Result<std::path::PathBuf> {
    Ok(path
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid("missing compiled script directory"))?
        .join("compiled")
        .join(
            path.file_name()
                .ok_or_else(|| invalid("missing script filename"))?,
        ))
}

pub(super) fn load(path: &Path, text: &str, sha256: String, interpret: bool) -> io::Result<Script> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let raw: Value = serde_yaml::from_str(text).map_err(invalid)?;
    load_parsed(Some(path), raw, sha256, interpret)
}

pub(super) fn load_value(raw: Value, sha256: String, interpret: bool) -> io::Result<Script> {
    load_parsed(None, raw, sha256, interpret)
}

fn load_parsed(
    path: Option<&Path>,
    raw: Value,
    sha256: String,
    interpret: bool,
) -> io::Result<Script> {
    let doc = Document::deserialize(&raw).map_err(invalid)?;
    if !raw["cast"].is_object() {
        return Err(invalid("invalid script cast"));
    }
    if !matches!(doc.schema, txt::SCRIPT_SCHEMA_VERSION | "voice.script.v1") {
        return Err(invalid("unsupported compiled script schema"));
    }
    match doc.variant {
        "recording" if doc.base_compiled_sha256.is_none() => (),
        "editing" => {
            let path = path.ok_or_else(|| invalid("editing script requires a source path"))?;
            let base = base_path(path)?;
            let mut bytes = Vec::new();
            open_source(&base)?.read_to_end(&mut bytes)?;
            let digest = format!("{:x}", Sha256::digest(&bytes));
            let base_text = std::str::from_utf8(&bytes).map_err(invalid)?;
            let recording: Value =
                serde_yaml::from_str(base_text.strip_prefix('\u{feff}').unwrap_or(base_text))
                    .map_err(invalid)?;
            validate_edit_ids(&raw, &recording)?;
            if doc.base_compiled_sha256 != Some(digest.as_str())
                || recording["variant"] != "recording"
                || structure(raw.clone()) != structure(recording)
            {
                return Err(invalid(
                    "editing script differs from its bound recording structure",
                ));
            }
        }
        _ => return Err(invalid("invalid compiled script variant or base")),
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
    for (index, entry) in compiled.blocks.iter().enumerate() {
        let block = compiled.node(entry);
        let block_id = id(block, "b", &mut seen)?;
        let (events, utterance, standalone, gap_override_s) = match entry {
            TimelineBlock::Utterance { .. } => {
                let speaker = field(block, "speaker")?;
                if compiled["cast"].get(speaker).is_none() {
                    return Err(invalid("unknown script speaker"));
                }
                let text = field(block, "text")?;
                if text.trim().is_empty() || !text.nfc().eq(text.chars()) {
                    return Err(invalid("utterance requires NFC text"));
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
                        if !cue["codepoint_offset"]
                            .as_u64()
                            .is_some_and(|n| n <= text.chars().count() as u64)
                        {
                            return Err(invalid("cue outside utterance"));
                        }
                    }
                }
                if let Some(binaural) = block.get("binaural").filter(|v| !v.is_null()) {
                    let angle = binaural["angle"]
                        .as_f64()
                        .ok_or_else(|| invalid("invalid binaural angle"))?;
                    let distance = binaural["distance_m"]
                        .as_f64()
                        .ok_or_else(|| invalid("invalid binaural distance"))?;
                    script.lines.push(Line {
                        id: format!("{block_id}:binaural"),
                        line_number: script.lines.len() + 1,
                        kind: LineKind::Binaural {
                            angle: angle.to_string(),
                            distance: distance.to_string(),
                            voice: field(binaural, "voice")?.into(),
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
                (events, Some(block_id), false, None)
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
                let next_block = compiled.blocks[index + 1..]
                    .iter()
                    .find(|b| matches!(b, TimelineBlock::Utterance { .. }))
                    .map(|b| compiled.node(b));
                if !standalone {
                    if let Some(b) = next_block {
                        if let Some(a) = b["binaural"]["angle"].as_f64() {
                            angles.insert(field(b, "speaker")?, a);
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
                )
            }
        };
        for event in events {
            let key = id(event, "se", &mut seen)?;
            let at = optional(event, "at", "start")?;
            if !matches!(at, "start" | "end")
                && !at
                    .strip_prefix("cue:")
                    .is_some_and(|k| block["cues"].get(k).is_some())
            {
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
                script.events.insert(
                    key.clone(),
                    EventPlacement {
                        offset: at
                            .strip_prefix("cue:")
                            .and_then(|id| block["cues"][id]["codepoint_offset"].as_u64())
                            .map(|n| n as usize),
                        angle: owner.as_deref().and_then(|s| angles.get(s)).copied(),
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
