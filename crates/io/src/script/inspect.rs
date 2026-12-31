use super::EventAnchor;
use super::{compiled::SCRIPT_SCHEMA_VERSION, CompiledScript};
use crate::invalid;
use otohane_foundation::config::CastMember;
use serde::Serialize;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
pub const SCRIPT_INSPECT_SCHEMA_VERSION: &str = "otohane.script-inspect.v1";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ScriptMode {
    U2,
    U2m,
}

impl ScriptMode {
    pub(super) fn for_speaker_count(count: usize) -> Self {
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

    pub(super) fn into_compiled(self) -> Value {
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

pub(super) fn from_compiled(
    script: &CompiledScript,
    text: &str,
    cast: Option<&BTreeMap<String, CastMember>>,
) -> io::Result<ScriptInspectDocument> {
    let doc_val = script.raw();
    let mut inspect_cast = BTreeMap::new();
    if let Some(obj) = doc_val["cast"].as_object() {
        for (id, member) in obj {
            let display_name = member["display_name"]
                .as_str()
                .or_else(|| member["name"].as_str())
                .or_else(|| cast.and_then(|c| c.get(id)).map(|m| m.name.as_str()))
                .unwrap_or(id.as_str())
                .to_owned();
            let acting = member["acting"]
                .as_str()
                .map(str::to_owned)
                .or_else(|| cast.and_then(|c| c.get(id)).and_then(|m| m.acting.clone()));
            inspect_cast.insert(
                id.clone(),
                InspectCastMember {
                    display_name,
                    acting,
                },
            );
        }
    }
    let mode = ScriptMode::for_speaker_count(inspect_cast.len());
    let raw_lines = text
        .lines()
        .enumerate()
        .map(|(idx, line)| InspectRawLine {
            line_no: idx + 1,
            kind: "compiled",
            raw: line.to_owned(),
        })
        .collect();
    let mut timeline = doc_val["timeline"].as_array().cloned().unwrap_or_default();
    assign_missing_display_nos(&mut timeline)?;
    Ok(ScriptInspectDocument {
        schema: SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
        mode,
        track: doc_val["track"].as_str().map(str::to_owned),
        title: doc_val["title"].as_str().map(str::to_owned),
        cast: inspect_cast,
        raw_lines,
        timeline,
    })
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

pub(super) fn parse_explicit_display_no(node: &Value) -> io::Result<Option<usize>> {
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

pub(super) fn assign_missing_display_nos(timeline: &mut [Value]) -> io::Result<()> {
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
    use crate::script::txt::parse_script_txt;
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
}
