mod compiled;
pub mod txt;
use crate::filesystem::open_source;
use crate::invalid;
pub(crate) use compiled::BlockKind;
pub use compiled::{CompiledScript, EventPlacement, UtteranceJoin};
use otohane_foundation::config::CastMember;
use otohane_plan::decisions::Id;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap},
    io::{self, Read},
    path::Path,
};
use unicode_normalization::UnicodeNormalization;
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CueMode {
    OneShot,
    Start,
    Stop,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineKind {
    Dialogue(String),
    StageDirection(String),
    Performance(String),
    Binaural {
        angle: String,
        distance: String,
        voice: String,
    },
    Section {
        track: String,
        fields: std::collections::BTreeMap<String, String>,
    },
    Se {
        label: String,
        mode: CueMode,
        linked_start: Option<String>,
    },
    Other(String),
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub id: String,
    pub line_number: usize,
    pub kind: LineKind,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub compiled: Option<CompiledScript>,
    pub readings: std::collections::BTreeMap<String, (String, Vec<(usize, usize)>)>,
    pub events: std::collections::BTreeMap<String, EventPlacement>,
    pub sha256: String,
    pub lines: Vec<Line>,
}
fn norm(s: &str) -> String {
    s.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}
fn cue(s: &str) -> Option<&str> {
    let s = s.trim();
    let s = if s.starts_with('[') && s.ends_with('}') {
        s.rsplit_once("]{id=").map_or(s, |(head, _)| head)
    } else {
        s
    };
    let body = s
        .strip_prefix('[')
        .map(|inner| inner.strip_suffix(']').unwrap_or(inner))
        .unwrap_or(s);
    let (key, value) = body.split_once([':', '：'])?;
    let key = key.trim();
    let key = key.strip_suffix("(間)").unwrap_or(key);
    (key.eq_ignore_ascii_case("SE") || key == "ＳＥ").then_some(value)
}
fn labelled<'a>(s: &'a str, label: &str) -> Option<&'a str> {
    let inner = s.strip_prefix('[')?.strip_suffix(']')?;
    let (key, body) = inner.split_once([':', '：'])?;
    (key.trim() == label).then_some(body)
}
fn is_rule_line(text: &str) -> bool {
    let mut chars = text.chars();
    let is_rule = |c| matches!(c, '━' | '─' | '═' | '=' | '-' | '＝' | '―' | '～');
    chars.next().is_some_and(is_rule) && chars.next().is_some_and(is_rule) && chars.all(is_rule)
}
fn is_track_title(text: &str) -> bool {
    text.strip_prefix("トラック")
        .and_then(|text| text.split_once([':', '：']))
        .is_some_and(|(number, title)| {
            !number.is_empty()
                && number
                    .chars()
                    .all(|c| c.is_ascii_digit() || ('０'..='９').contains(&c))
                && !title.trim().is_empty()
        })
}
impl Script {
    pub fn line_ids(&self) -> (Vec<Id>, Vec<Id>) {
        let mut dialogue = Vec::new();
        let mut performance = Vec::new();
        for line in &self.lines {
            let list = match line.kind {
                LineKind::Dialogue(_) => &mut dialogue,
                LineKind::Performance(_) => &mut performance,
                _ => continue,
            };
            list.push(Id::parse(line.id.clone()).expect("validated script ID"));
        }
        (dialogue, performance)
    }

    pub fn voice_slots(
        &self,
    ) -> io::Result<
        std::collections::BTreeMap<
            String,
            std::collections::BTreeMap<otohane_plan::decisions::Id, usize>,
        >,
    > {
        use std::collections::BTreeMap;
        let doc = self
            .compiled
            .as_ref()
            .ok_or_else(|| invalid("missing compiled timeline"))?;
        let mut slots = BTreeMap::<String, BTreeMap<_, _>>::new();
        for (node, slot) in doc.voices() {
            let speaker = compiled::field(node, "speaker")?;
            let id = Id::parse(compiled::field(node, "id")?.into())
                .map_err(|_| invalid("invalid utterance id"))?;
            slots.entry(speaker.into()).or_default().insert(id, slot);
        }
        Ok(slots)
    }

    pub fn retain_voice(&mut self, speaker: &str) -> io::Result<()> {
        let doc = self
            .compiled
            .as_mut()
            .ok_or_else(|| invalid("missing compiled script"))?;
        doc.select_voice(speaker);
        let ids = doc
            .voices()
            .filter_map(|(node, _)| node["id"].as_str())
            .collect::<std::collections::BTreeSet<_>>();
        self.readings.retain(|id, _| ids.contains(id.as_str()));
        self.events.retain(|_, event| {
            event
                .utterance
                .as_deref()
                .is_some_and(|id| ids.contains(id))
        });
        self.lines.retain(|line| {
            ids.contains(line.id.split(':').next().unwrap_or_default())
                || self.events.contains_key(&line.id)
        });
        Ok(())
    }

    pub fn speakers(&self) -> io::Result<std::collections::BTreeSet<String>> {
        self.compiled
            .as_ref()
            .ok_or_else(|| invalid("voice bindings require compiled script"))?
            .voices()
            .map(|(node, _)| compiled::field(node, "speaker").map(str::to_owned))
            .collect()
    }

    pub fn se_cues(&self) -> impl Iterator<Item = (&Line, &CueMode, String)> {
        self.lines
            .iter()
            .filter_map(|line| match &line.kind {
                LineKind::Se { label, mode, .. } => Some((line, label, mode)),
                _ => None,
            })
            .enumerate()
            .map(|(index, (line, label, mode))| {
                if self.events.contains_key(&line.id) {
                    return (line, mode, line.id.clone());
                }
                let label = label
                    .replace('%', "%25")
                    .replace(char::is_whitespace, "%20");
                (line, mode, format!("se:{}:{label}", index + 1))
            })
    }

    pub fn pause_targets(&self) -> io::Result<std::collections::BTreeMap<String, UtteranceJoin>> {
        compiled::pause_targets(self.compiled.as_deref())
    }

    pub fn inline_cues(&self) -> impl Iterator<Item = (&str, &str, usize)> {
        compiled::utterances(self.compiled.as_deref()).flat_map(|(id, block)| {
            block["cues"]
                .as_object()
                .into_iter()
                .flatten()
                .filter_map(move |(cue, position)| {
                    Some((
                        id,
                        cue.as_str(),
                        position["codepoint_offset"].as_u64()? as usize,
                    ))
                })
        })
    }

    pub fn is_compiled(path: &Path) -> bool {
        matches!(
            path.extension().and_then(|s| s.to_str()),
            Some("yaml" | "yml")
        )
    }

    pub fn archive(path: &Path, bytes: &[u8], stage: &Path) -> io::Result<&'static str> {
        if !Self::is_compiled(path) {
            std::fs::write(stage.join("script.txt"), bytes)?;
            return Ok("script.txt");
        }
        let doc: serde_json::Value = serde_yaml::from_slice(bytes).map_err(invalid)?;
        let name = "script/active/script.yaml";
        if doc["variant"] == "editing" {
            let mut base = Vec::new();
            open_source(&compiled::base_path(path)?)?.read_to_end(&mut base)?;
            if doc["base_compiled_sha256"] != format!("{:x}", Sha256::digest(&base)) {
                return Err(invalid("compiled recording changed before publication"));
            }
            std::fs::create_dir_all(stage.join("script/compiled"))?;
            std::fs::write(stage.join("script/compiled/script.yaml"), base)?;
        }
        std::fs::create_dir_all(stage.join("script/active"))?;
        std::fs::write(stage.join(name), bytes)?;
        Ok(name)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        Self::read(path, true)
    }

    pub fn load_with_cast(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
    ) -> io::Result<Self> {
        if Self::is_compiled(path) {
            return Self::read(path, true);
        }
        if cast.is_some_and(|map| map.len() >= 2) {
            let mut text = String::new();
            open_source(path)?.read_to_string(&mut text)?;
            let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            let inspect = txt::parse_script_txt(&text, cast)?;
            let value = txt::compile_txt_to_script_value(&inspect)?;
            return compiled::load_value(value, sha256, true);
        }
        Self::read(path, true)
    }

    pub fn inspect(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
    ) -> io::Result<txt::ScriptInspectDocument> {
        let mut text = String::new();
        open_source(path)?.read_to_string(&mut text)?;
        if Self::is_compiled(path) {
            let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            let script = compiled::load(path, &text, sha256, true)?;
            let doc_val = script
                .compiled
                .as_ref()
                .ok_or_else(|| invalid("missing compiled script"))?;
            let mut inspect_cast = BTreeMap::new();
            if let Some(obj) = doc_val["cast"].as_object() {
                for (id, member) in obj {
                    let display_name = member["display_name"]
                        .as_str()
                        .or_else(|| cast.and_then(|c| c.get(id)).map(|m| m.name.as_str()))
                        .unwrap_or(id.as_str())
                        .to_owned();
                    let acting = member["acting"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| cast.and_then(|c| c.get(id)).and_then(|m| m.acting.clone()));
                    inspect_cast.insert(
                        id.clone(),
                        txt::InspectCastMember {
                            display_name,
                            acting,
                        },
                    );
                }
            }
            let mode = if inspect_cast.len() >= 2 {
                txt::ScriptMode::U2m
            } else {
                txt::ScriptMode::U2
            };
            let raw_lines = text
                .lines()
                .enumerate()
                .map(|(idx, line)| txt::InspectRawLine {
                    line_no: idx + 1,
                    kind: "compiled".to_owned(),
                    raw: line.to_owned(),
                })
                .collect();
            let timeline = doc_val["timeline"].as_array().cloned().unwrap_or_default();
            return Ok(txt::ScriptInspectDocument {
                schema: txt::SCRIPT_INSPECT_SCHEMA_VERSION.to_owned(),
                mode,
                track: doc_val["track"].as_str().map(str::to_owned),
                title: doc_val["title"].as_str().map(str::to_owned),
                cast: inspect_cast,
                raw_lines,
                timeline,
            });
        }
        txt::parse_script_txt(&text, cast)
    }

    pub fn inspect_json(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
    ) -> io::Result<serde_json::Value> {
        Self::inspect(path, cast)?.to_json()
    }

    pub fn load_without_se(path: &Path) -> io::Result<Self> {
        Self::read(path, false)
    }

    fn read(path: &Path, interpret_cues: bool) -> io::Result<Self> {
        let mut text = String::new();
        open_source(path)?.read_to_string(&mut text)?;
        let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
        if Self::is_compiled(path) {
            return compiled::load(path, &text, sha256, interpret_cues);
        }
        let mut active: HashMap<String, usize> = HashMap::new();
        let mut lines = Vec::new();
        for (index, raw) in text.lines().enumerate() {
            let text = raw.trim_start_matches('\u{feff}').trim().to_owned();
            if text.is_empty() || is_rule_line(&text) {
                continue;
            }
            let line_number = index + 1;
            let id = format!("pending:{line_number}");
            let kind = if let Some(value) = cue(&text) {
                if !interpret_cues {
                    lines.push(Line {
                        id,
                        line_number: index + 1,
                        kind: LineKind::Other(text),
                    });
                    continue;
                }
                let display = norm(value);
                let (name, mode) = if let Some(s) = display.strip_suffix("以降") {
                    (s, CueMode::Start)
                } else if let Some(s) = display.strip_suffix("停止") {
                    (s, CueMode::Stop)
                } else {
                    (display.as_str(), CueMode::OneShot)
                };
                let label = if mode == CueMode::OneShot {
                    norm(name)
                } else {
                    norm(name.trim_end_matches(['、', ',', '，', ' ']))
                };
                if label.is_empty() {
                    return Err(invalid(format!(
                        "line {line_number}: empty SE label in {text:?}"
                    )));
                }
                let linked_start = match mode {
                    CueMode::Start => {
                        if let Some(first) = active.insert(label.clone(), line_number) {
                            return Err(invalid(format!(
                                "line {line_number}, {label:?}: continuous SE already started at line {first}"
                            )));
                        }
                        None
                    }
                    CueMode::Stop => {
                        let start = active.remove(&label).ok_or_else(|| invalid(format!(
                            "line {line_number}, {label:?}: continuous SE stop has no matching start"
                        )))?;
                        Some(format!("pending:{start}"))
                    }
                    CueMode::OneShot => None,
                };
                LineKind::Se {
                    label,
                    mode,
                    linked_start,
                }
            } else if let Some(value) = labelled(&text, "ト書き") {
                LineKind::StageDirection(norm(value))
            } else if let Some(value) = labelled(&text, "演技") {
                if value.trim().is_empty() {
                    return Err(invalid("empty performance"));
                }
                LineKind::Performance(norm(value))
            } else if text
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .and_then(|s| s.split_once(char::is_whitespace))
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("BINAURAL"))
            {
                let body = text
                    .strip_prefix('[')
                    .and_then(|s| s.strip_suffix(']'))
                    .and_then(|s| s.split_once(char::is_whitespace))
                    .expect("checked BINAURAL tag")
                    .1;
                let mut fields = std::collections::BTreeMap::new();
                for token in body.split_whitespace() {
                    let (key, value) = token
                        .split_once('=')
                        .ok_or_else(|| invalid("invalid BINAURAL tag"))?;
                    if !["angle", "distance", "voice"].contains(&key)
                        || value.is_empty()
                        || fields.insert(key, value).is_some()
                    {
                        return Err(invalid("invalid BINAURAL tag"));
                    }
                }
                let get = |key| {
                    fields
                        .get(key)
                        .copied()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("incomplete BINAURAL tag"))
                };
                LineKind::Binaural {
                    angle: get("angle")?,
                    distance: get("distance")?,
                    voice: get("voice")?,
                }
            } else if let Some(body) = text
                .strip_prefix("[トラック")
                .and_then(|inner| inner.strip_suffix(']'))
            {
                let (track, rest) = body
                    .split_once('/')
                    .ok_or_else(|| invalid("invalid track section"))?;
                let track = norm(track);
                if track.is_empty() {
                    return Err(invalid("empty track section"));
                }
                let mut fields = std::collections::BTreeMap::new();
                for part in rest.split('/') {
                    let (key, value) = part
                        .split_once([':', '：'])
                        .ok_or_else(|| invalid("invalid track section field"))?;
                    let key = norm(key);
                    let value = norm(value);
                    if key.is_empty() || value.is_empty() || fields.insert(key, value).is_some() {
                        return Err(invalid("invalid track section field"));
                    }
                }
                if !fields.contains_key("区間") {
                    return Err(invalid("track section missing 区間"));
                }
                LineKind::Section { track, fields }
            } else if let Some(value) = text
                .strip_prefix("///")
                .or_else(|| text.strip_prefix("／／／"))
            {
                LineKind::StageDirection(norm(value))
            } else if (text.starts_with('（') && text.ends_with('）'))
                || (text.starts_with('(') && text.ends_with(')'))
            {
                let body: String = text
                    .chars()
                    .skip(1)
                    .take(text.chars().count() - 2)
                    .collect();
                if cue(&body).is_some() {
                    LineKind::Other(text)
                } else {
                    LineKind::StageDirection(body)
                }
            } else if (index == 0 && is_track_title(&text))
                || (text.starts_with("【トラック") && text.ends_with('】'))
            {
                LineKind::Other(text)
            } else if let Some(binaural) = txt::parse_japanese_binaural(&text) {
                LineKind::Binaural {
                    angle: binaural.angle.to_string(),
                    distance: binaural.distance_m.to_string(),
                    voice: binaural.voice,
                }
            } else if text.starts_with('【') && text.ends_with('】') {
                LineKind::Performance(text)
            } else if text.starts_with('[') || text.ends_with(']') {
                LineKind::Other(text)
            } else {
                LineKind::Dialogue(text)
            };
            lines.push(Line {
                id,
                line_number: index + 1,
                kind,
            });
        }
        if let Some((label, first)) = active.iter().min_by_key(|(_, n)| *n) {
            return Err(invalid(format!(
                "line {first}, {label:?}: continuous SE has no matching stop"
            )));
        }
        let keys: Vec<String> = lines
            .iter()
            .map(|line| {
                let text = match &line.kind {
                    LineKind::Dialogue(s) => format!("dialogue:{s}"),
                    LineKind::StageDirection(s) => format!("stage:{s}"),
                    LineKind::Performance(s) => format!("performance:{s}"),
                    LineKind::Binaural {
                        angle,
                        distance,
                        voice,
                    } => format!("binaural:{angle:?}:{distance:?}:{voice:?}"),
                    LineKind::Section { track, fields } => format!("section:{track:?}:{fields:?}"),
                    LineKind::Se { label, mode, .. } => format!("se:{label:?}:{mode:?}"),
                    LineKind::Other(s) => format!("other:{s}"),
                };
                format!("{:x}", Sha256::digest(text.as_bytes()))
            })
            .collect();
        let mut occurrences = HashMap::new();
        let mut replacements = HashMap::new();
        for (i, line) in lines.iter_mut().enumerate() {
            let previous = if i == 0 { "start" } else { &keys[i - 1] };
            let next = if i + 1 == keys.len() {
                "end"
            } else {
                &keys[i + 1]
            };
            let key = (&keys[i], previous, next);
            let occurrence = occurrences.entry(key).or_insert(0u64);
            let mut h = Sha256::new();
            h.update(b"otohane-script-line-v1\0");
            for part in [keys[i].as_str(), previous, next] {
                h.update((part.len() as u64).to_be_bytes());
                h.update(part.as_bytes());
            }
            h.update(occurrence.to_be_bytes());
            *occurrence += 1;
            let digest = format!("{:x}", h.finalize());
            let id = format!("line:{digest:.24}");
            replacements.insert(line.id.clone(), id.clone());
            line.id = id;
        }
        for line in &mut lines {
            if let LineKind::Se {
                linked_start: Some(id),
                ..
            } = &mut line.kind
            {
                *id = replacements
                    .get(id)
                    .expect("linked start is in the script")
                    .clone();
            }
        }
        Ok(Self {
            sha256,
            lines,
            compiled: None,
            readings: Default::default(),
            events: Default::default(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn two_cast() -> BTreeMap<String, CastMember> {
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
    fn single_speaker_txt_classifies_japanese_binaural_as_binaural() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("u2.txt");
        fs::write(
            &path,
            "トラック1：案内\n【右・密着・有声音囁き】\nこんにちは。\n【自由な演技メモ】\n",
        )
        .expect("write script");
        let script = Script::load(&path).expect("load U2");
        assert_eq!(
            script.lines[1].kind,
            LineKind::Binaural {
                angle: "90".to_owned(),
                distance: "0.1".to_owned(),
                voice: "voiced_whisper".to_owned(),
            }
        );
        assert_eq!(
            script.lines[2].kind,
            LineKind::Dialogue("こんにちは。".to_owned())
        );
        assert_eq!(
            script.lines[3].kind,
            LineKind::Performance("【自由な演技メモ】".to_owned())
        );
    }

    #[test]
    fn load_with_cast_compiles_multi_speaker_txt_directly() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("u2m.txt");
        fs::write(
            &path,
            "\
トラック1：駅前の挨拶
[SE#rain: 雨音、以降]{id=rain-start}
葵：【右・近】夜《よる》の風[＊]が気持ちいいね。
＋(裏)凛：【左・遠・無声音囁き】うん。
葵[接続=即]：そろそろ[SE@葵: 足音]{id=step-1}帰ろう。
[SE#rain: 停止]{id=rain-stop}
",
        )
        .expect("write U2M");
        let cast = two_cast();
        let mut script = Script::load_with_cast(&path, Some(&cast)).expect("load_with_cast");
        assert!(script.compiled.is_some());
        let speakers = script.speakers().expect("speakers");
        assert_eq!(
            speakers,
            ["a".to_owned(), "b".to_owned()].into_iter().collect()
        );
        assert_eq!(script.readings.len(), 1);
        let (_, (reading, _)) = script.readings.iter().next().expect("reading entry");
        assert_eq!(reading, "よるの風が気持ちいいね。");
        assert_eq!(script.events.len(), 3);
        let pause_targets = script.pause_targets().expect("pause_targets");
        assert_eq!(pause_targets.len(), 1);
        let inspected = Script::inspect_json(&path, Some(&cast)).expect("inspect_json");
        assert_eq!(inspected["schema"], txt::SCRIPT_INSPECT_SCHEMA_VERSION);
        assert_eq!(inspected["mode"], "u2m");
        assert_eq!(inspected["track"], "Tr1");
        assert_eq!(inspected["title"], "駅前の挨拶");
        assert!(inspected["raw_lines"].is_array());
        script.retain_voice("a").expect("retain_voice");
        assert_eq!(
            script.speakers().expect("speakers after retain"),
            ["a".to_owned()].into_iter().collect()
        );
    }

    #[test]
    fn compiled_loader_accepts_both_otohane_and_legacy_schema_versions() {
        let dir = tempfile::tempdir().expect("tempdir");
        for schema in [txt::SCRIPT_SCHEMA_VERSION, "voice.script.v1"] {
            let path = dir.path().join(format!("{schema}.yaml"));
            fs::write(
                &path,
                format!(
                    "schema: {schema}\nvariant: recording\ncast: {{a: {{}}}}\ntimeline:\n  - {{id: b0001, kind: utterance, speaker: a, text: おはよう}}\n"
                ),
            )
            .expect("write yaml");
            let script = Script::load(&path).expect("load compiled");
            assert!(script.compiled.is_some());
            assert_eq!(script.lines.len(), 1);
            let inspected = Script::inspect_json(&path, None).expect("inspect compiled");
            assert_eq!(inspected["schema"], txt::SCRIPT_INSPECT_SCHEMA_VERSION);
        }
    }
}
