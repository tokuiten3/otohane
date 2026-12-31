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
    collections::{BTreeMap, BTreeSet, HashMap},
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

fn is_standalone_se(s: &str) -> bool {
    let s = txt::trim_line(s);
    let empty_map = BTreeMap::new();
    let empty_cast = BTreeMap::new();
    matches!(
        txt::parse_se_tag_prefix(s, &empty_map, &empty_cast, 1, false),
        Ok(Some((_, rest))) if txt::trim_line(rest).is_empty()
    )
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

    pub fn dialogue(&self) -> impl Iterator<Item = (&Line, &str)> {
        self.lines.iter().filter_map(|line| match &line.kind {
            LineKind::Dialogue(text) => Some((line, text.as_str())),
            _ => None,
        })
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
        let compiled_cues =
            compiled::utterances(self.compiled.as_deref()).flat_map(|(id, block)| {
                block["cues"].as_object().into_iter().flatten().filter_map(
                    move |(cue, position)| {
                        Some((
                            id,
                            cue.as_str(),
                            usize::try_from(position["codepoint_offset"].as_u64()?).ok()?,
                        ))
                    },
                )
            });
        let event_cues = self
            .compiled
            .is_none()
            .then(|| {
                self.events.values().filter_map(|event| {
                    let utterance = event.utterance.as_deref()?;
                    let cue = event.at.strip_prefix("cue:")?;
                    let offset = event.offset?;
                    Some((utterance, cue, offset))
                })
            })
            .into_iter()
            .flatten();
        compiled_cues.chain(event_cues)
    }

    pub fn is_compiled(path: &Path) -> bool {
        path.extension()
            .and_then(|s| s.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("yaml") || ext.eq_ignore_ascii_case("yml"))
    }

    pub fn archive(path: &Path, bytes: &[u8], stage: &Path) -> io::Result<&'static str> {
        if !Self::is_compiled(path) {
            std::fs::write(stage.join("script.txt"), bytes)?;
            return Ok("script.txt");
        }
        let name = "script/active/script.yaml";
        std::fs::create_dir_all(stage.join("script/active"))?;
        std::fs::write(stage.join(name), bytes)?;
        Ok(name)
    }

    pub fn load(path: &Path) -> io::Result<Self> {
        Self::read_with_cast(path, None, true)
    }

    pub fn load_with_cast(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
    ) -> io::Result<Self> {
        if Self::is_compiled(path) {
            return Self::read_with_cast(path, cast, true);
        }
        if cast.is_some_and(|map| map.len() >= 2) {
            let mut text = String::new();
            open_source(path)?.read_to_string(&mut text)?;
            let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            let inspect = txt::parse_script_txt(&text, cast)?;
            let value = txt::compile_txt_to_script_value(&inspect)?;
            return compiled::load_value(value, sha256, true);
        }
        Self::read_with_cast(path, cast, true)
    }

    pub fn inspect(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
    ) -> io::Result<txt::ScriptInspectDocument> {
        let mut text = String::new();
        open_source(path)?.read_to_string(&mut text)?;
        if Self::is_compiled(path) {
            let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
            let script = compiled::load(&text, sha256, true)?;
            let doc_val = script
                .compiled
                .as_ref()
                .ok_or_else(|| invalid("missing compiled script"))?;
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
            let mut timeline = doc_val["timeline"].as_array().cloned().unwrap_or_default();
            txt::assign_missing_display_nos(&mut timeline)?;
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
        Self::read_with_cast(path, None, false)
    }

    fn read_with_cast(
        path: &Path,
        cast: Option<&BTreeMap<String, CastMember>>,
        interpret_cues: bool,
    ) -> io::Result<Self> {
        let mut text = String::new();
        open_source(path)?.read_to_string(&mut text)?;
        let sha256 = format!("{:x}", Sha256::digest(text.as_bytes()));
        if Self::is_compiled(path) {
            return compiled::load(&text, sha256, interpret_cues);
        }
        let txt::CastMaps {
            cast: inspect_cast,
            name_to_id,
            order: cast_order,
        } = txt::build_cast_maps(cast)?;
        let sole_speaker = cast_order
            .first()
            .cloned()
            .unwrap_or_else(|| "solo".to_owned());
        let speaker_names: Vec<String> = inspect_cast
            .values()
            .map(|m| m.display_name.clone())
            .collect();
        let mut active: HashMap<String, (usize, String, String)> = HashMap::new();
        let mut seen_anchors: BTreeSet<String> = BTreeSet::new();
        let mut angles: BTreeMap<String, f64> = BTreeMap::new();
        let mut lines = Vec::new();
        type ReadingEntry = (String, (String, Vec<(usize, usize)>));
        let mut pending_readings: Vec<ReadingEntry> = Vec::new();
        let mut pending_events: Vec<(String, EventPlacement)> = Vec::new();
        let mut has_content = false;
        let mut has_track = false;

        let push_se_line = |lines: &mut Vec<Line>,
                            active: &mut HashMap<String, (usize, String, String)>,
                            line_number: usize,
                            pending_id: String,
                            action: &str,
                            label: String,
                            stream: Option<String>|
         -> io::Result<()> {
            let label = norm(&label);
            let stream = stream.map(|s| norm(&s));
            let (mode, resolved_label, linked_start) = match action {
                "stream_start" => {
                    let stream_key = stream.unwrap_or_else(|| label.clone());
                    if let Some((first, _, _)) = active.insert(
                        stream_key.clone(),
                        (line_number, pending_id.clone(), label.clone()),
                    ) {
                        return Err(invalid(format!(
                            "line {line_number}, {stream_key:?}: continuous SE already started at line {first}"
                        )));
                    }
                    (CueMode::Start, label, None)
                }
                "stream_stop" => {
                    let stream_key = stream.unwrap_or_else(|| label.clone());
                    let (_, start_id, start_label) =
                        active.remove(&stream_key).ok_or_else(|| {
                            invalid(format!(
                                "line {line_number}, {stream_key:?}: continuous SE stop has no matching start"
                            ))
                        })?;
                    (CueMode::Stop, start_label, Some(start_id))
                }
                _ => (CueMode::OneShot, label, None),
            };
            lines.push(Line {
                id: pending_id,
                line_number,
                kind: LineKind::Se {
                    label: resolved_label,
                    mode,
                    linked_start,
                },
            });
            Ok(())
        };

        for (index, raw) in txt::split_lines(&text).into_iter().enumerate() {
            let clean_raw = if index == 0 {
                raw.strip_prefix('\u{feff}').unwrap_or(raw)
            } else {
                raw
            };
            let trimmed = txt::trim_line(clean_raw);
            if trimmed.is_empty() || txt::is_rule_line(trimmed) {
                continue;
            }
            let line_number = index + 1;
            let id = format!("pending:{line_number}");

            if txt::parse_track_heading(trimmed).is_some() {
                if has_track || has_content {
                    return Err(invalid(format!("{line_number}行: トラック見出し重複")));
                }
                has_track = true;
                lines.push(Line {
                    id,
                    line_number,
                    kind: LineKind::Other(trimmed.to_owned()),
                });
                continue;
            }
            if let Some((acting_speaker, body)) = txt::parse_acting_line(trimmed) {
                let normalized = norm(body);
                if normalized.is_empty() {
                    return Err(invalid("empty performance"));
                }
                if let Some(speaker_name) = acting_speaker {
                    if !name_to_id.contains_key(speaker_name)
                        && !inspect_cast.contains_key(speaker_name)
                    {
                        return Err(invalid(format!(
                            "{line_number}行: 演技対象が未登録または未指定です {speaker_name}"
                        )));
                    }
                }
                lines.push(Line {
                    id,
                    line_number,
                    kind: LineKind::Performance(normalized),
                });
                continue;
            }
            if let Some((parsed_se, rest)) = txt::parse_se_tag_prefix(
                trimmed,
                &name_to_id,
                &inspect_cast,
                line_number,
                interpret_cues,
            )? {
                if txt::trim_line(rest).is_empty() {
                    if !interpret_cues {
                        lines.push(Line {
                            id,
                            line_number,
                            kind: LineKind::Other(trimmed.to_owned()),
                        });
                        continue;
                    }
                    if let Some(anchor) = &parsed_se.anchor_id {
                        if !seen_anchors.insert(anchor.clone()) {
                            return Err(invalid(format!(
                                "{line_number}行: SE アンカー ID が重複しています: {anchor}"
                            )));
                        }
                    }
                    has_content = true;
                    push_se_line(
                        &mut lines,
                        &mut active,
                        line_number,
                        id,
                        &parsed_se.action,
                        parsed_se.label,
                        parsed_se.stream,
                    )?;
                    continue;
                }
            }
            if let Some(value) = txt::parse_stage_direction_tag(trimmed) {
                let normalized = norm(value);
                if normalized.is_empty() {
                    return Err(invalid(format!("{line_number}行: ト書きが空です")));
                }
                lines.push(Line {
                    id,
                    line_number,
                    kind: LineKind::StageDirection(normalized),
                });
                continue;
            }
            if txt::is_section_tag(trimmed) {
                lines.push(Line {
                    id,
                    line_number,
                    kind: LineKind::Other(trimmed.to_owned()),
                });
                continue;
            }
            if let Some(value) = trimmed
                .strip_prefix("///")
                .or_else(|| trimmed.strip_prefix("／／／"))
            {
                lines.push(Line {
                    id,
                    line_number,
                    kind: LineKind::StageDirection(norm(value)),
                });
                continue;
            }
            if let Some(body) = txt::strip_standalone_parenthesized(trimmed) {
                let kind = if is_standalone_se(body) {
                    LineKind::Other(trimmed.to_owned())
                } else {
                    LineKind::StageDirection(body.to_owned())
                };
                lines.push(Line {
                    id,
                    line_number,
                    kind,
                });
                continue;
            }

            let mut dialogue_slice = trimmed;
            if let Some((binaural, rest)) = txt::parse_japanese_binaural_prefix(trimmed) {
                angles.insert(sole_speaker.clone(), f64::from(binaural.angle));
                lines.push(Line {
                    id: format!("pending:{line_number}:binaural"),
                    line_number,
                    kind: LineKind::Binaural {
                        angle: binaural.angle.to_string(),
                        distance: binaural.distance_m.to_string(),
                        voice: binaural.voice,
                    },
                });
                let rest_trimmed = txt::trim_line(rest);
                if rest_trimmed.is_empty() {
                    continue;
                }
                dialogue_slice = rest_trimmed;
            } else if let Some(note) = txt::classify_non_binaural_bracketed(trimmed) {
                match note {
                    txt::BracketedNote::TrackHeader => {
                        lines.push(Line {
                            id,
                            line_number,
                            kind: LineKind::Other(trimmed.to_owned()),
                        });
                        continue;
                    }
                    txt::BracketedNote::InvalidBinaural(inner) => {
                        return Err(invalid(format!(
                            "{line_number}行: 不正なバイノーラル定位タグ: 【{inner}】"
                        )));
                    }
                    txt::BracketedNote::Performance => {
                        lines.push(Line {
                            id,
                            line_number,
                            kind: LineKind::Performance(trimmed.to_owned()),
                        });
                        continue;
                    }
                }
            }

            let parsed = txt::parse_speech(
                dialogue_slice,
                txt::ScriptMode::U2,
                &name_to_id,
                &inspect_cast,
                &speaker_names,
                line_number,
                interpret_cues,
            )?;
            has_content = true;
            if let Some(reading) = txt::build_reading_map(&parsed.text, &parsed.ruby_spans) {
                pending_readings.push((id.clone(), reading));
            }
            let dialogue_pending_id = id.clone();
            lines.push(Line {
                id,
                line_number,
                kind: LineKind::Dialogue(parsed.text),
            });
            if interpret_cues {
                txt::track_se_anchors(&parsed.se_events, &mut seen_anchors, line_number)?;
                for (se_idx, se_ev) in parsed.se_events.into_iter().enumerate() {
                    let se_pending_id = format!("pending:{line_number}:se:{se_idx}");
                    let offset = se_ev
                        .at
                        .strip_prefix("cue:")
                        .and_then(|cue_key| parsed.cues.get(cue_key))
                        .map(|cue| cue.codepoint_offset);
                    let resolved_angle =
                        se_ev.owner.as_deref().and_then(|s| angles.get(s).copied());
                    push_se_line(
                        &mut lines,
                        &mut active,
                        line_number,
                        se_pending_id.clone(),
                        &se_ev.action,
                        se_ev.label,
                        se_ev.stream,
                    )?;
                    pending_events.push((
                        se_pending_id,
                        EventPlacement {
                            offset,
                            standalone: false,
                            gap_override_s: None,
                            utterance: Some(dialogue_pending_id.clone()),
                            at: se_ev.at,
                            owner: se_ev.owner,
                            angle: resolved_angle,
                            pan: se_ev.pan,
                        },
                    ));
                }
            }
        }
        if let Some((label, (first, _, _))) = active.iter().min_by_key(|(_, (n, _, _))| *n) {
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
        let mut readings = BTreeMap::new();
        for (pending_id, reading) in pending_readings {
            if let Some(final_id) = replacements.get(&pending_id) {
                readings.insert(final_id.clone(), reading);
            }
        }
        let mut events = BTreeMap::new();
        for (pending_se_id, mut placement) in pending_events {
            if let Some(final_se_id) = replacements.get(&pending_se_id) {
                if let Some(pending_utt_id) = placement.utterance.as_deref() {
                    if let Some(final_utt_id) = replacements.get(pending_utt_id) {
                        placement.utterance = Some(final_utt_id.clone());
                    }
                }
                events.insert(final_se_id.clone(), placement);
            }
        }
        Ok(Self {
            sha256,
            lines,
            compiled: None,
            readings,
            events,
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
    fn compiled_loader_accepts_only_otohane_script_v1() {
        let dir = tempfile::tempdir().expect("tempdir");
        let valid = dir.path().join("valid.yaml");
        fs::write(
            &valid,
            format!(
                "schema: {}\nvariant: recording\ncast: {{a: {{}}}}\ntimeline:\n  - {{id: b0001, kind: utterance, speaker: a, text: おはよう}}\n",
                txt::SCRIPT_SCHEMA_VERSION
            ),
        )
        .expect("write yaml");
        let script = Script::load(&valid).expect("load compiled");
        assert!(script.compiled.is_some());
        assert_eq!(script.lines.len(), 1);
        let inspected = Script::inspect_json(&valid, None).expect("inspect compiled");
        assert_eq!(inspected["schema"], txt::SCRIPT_INSPECT_SCHEMA_VERSION);

        let legacy = dir.path().join("legacy.yaml");
        fs::write(
            &legacy,
            "schema: voice.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: おはよう}\n",
        )
        .expect("write legacy yaml");
        assert!(Script::load(&legacy).is_err());
    }

    #[test]
    fn u2_txt_load_and_inspect_agree_on_se_ruby_binaural_and_headers() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("u2_unified.txt");
        fs::write(
            &path,
            "\n━━━\nトラック1：統一確認\n【トラック1：冒頭】\n【自由な演技メモ】\n[SE#rain: 雨音、以降]{id=r1}\n【右・密着】夜《よる》だね[SE@solo: 足音]{id=s1}。\n[SE: 扉] こんにちは\n[SE: a]{id=a1}と[SE: b]{id=b1}\n（笑）本当だよ（照）\n[SE#rain: 停止]{id=r2}\n",
        )
        .expect("write u2 unified");

        let loaded = Script::load(&path).expect("Script::load u2");
        let inspected = Script::inspect(&path, None).expect("Script::inspect u2");

        let loaded_dialogues: Vec<&str> = loaded.dialogue().map(|(_, text)| text).collect();
        let inspect_dialogues: Vec<&str> = inspected
            .timeline
            .iter()
            .filter(|b| b["kind"] == "utterance")
            .filter_map(|b| b["text"].as_str())
            .collect();
        assert_eq!(
            loaded_dialogues,
            vec!["夜だね。", "こんにちは", "と", "（笑）本当だよ（照）"]
        );
        assert_eq!(loaded_dialogues, inspect_dialogues);

        assert_eq!(loaded.readings.len(), 1);
        let (_, (reading, _)) = loaded.readings.iter().next().expect("reading");
        assert_eq!(reading, "よるだね。");

        let loaded_se_count = loaded
            .lines
            .iter()
            .filter(|l| matches!(l.kind, LineKind::Se { .. }))
            .count();
        assert_eq!(loaded_se_count, 6);
        assert!(loaded.lines.iter().any(|l| matches!(
            &l.kind,
            LineKind::Binaural { angle, distance, voice }
            if angle == "90" && distance == "0.1" && voice == "normal"
        )));
        assert!(loaded
            .lines
            .iter()
            .any(|l| matches!(&l.kind, LineKind::Performance(s) if s == "【自由な演技メモ】")));
        assert!(inspected
            .raw_lines
            .iter()
            .any(|r| r.raw == "【自由な演技メモ】" && r.kind == "performance"));
        assert!(inspected
            .raw_lines
            .iter()
            .any(|r| r.raw == "【トラック1：冒頭】" && r.kind == "section"));

        let bad_binaural = dir.path().join("bad_binaural.txt");
        fs::write(
            &bad_binaural,
            "トラック1：誤定位\n【右・遠い】こんにちは。\n",
        )
        .expect("write bad binaural");
        assert!(Script::load(&bad_binaural).is_err());
        assert!(Script::inspect(&bad_binaural, None).is_err());
    }

    #[test]
    fn compiled_yaml_hardening_rejects_invalid_ids_unknown_fields_and_collisions() {
        let dir = tempfile::tempdir().expect("tempdir");

        for (name, yaml) in [
            (
                "zero_block_id.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0000, kind: utterance, speaker: a, text: あ}\n",
            ),
            (
                "zero_se_id.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, se_events: [{id: se0000, label: tap}]}\n",
            ),
            (
                "overflow_id.yaml",
                "schema: otohane.script.v1\nvariant: recording\nnext_ids: {block: 10, se: 1}\ncast: {a: {}}\ntimeline:\n  - {id: b99999999999999999999999999999, kind: utterance, speaker: a, text: あ}\n",
            ),
            (
                "padded_collision.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ}\n  - {id: b00001, kind: utterance, speaker: a, text: い}\n",
            ),
            (
                "unknown_root_field.yaml",
                "schema: otohane.script.v1\nvariant: recording\nextra: 1\ncast: {a: {}}\ntimeline: []\n",
            ),
            (
                "unknown_cast_field.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {bogus: true}}\ntimeline: []\n",
            ),
            (
                "unknown_utterance_field.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, bogus: 1}\n",
            ),
            (
                "unknown_binaural_field.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, binaural: {angle: 0, distance_m: 1, voice: normal, extra: 1}}\n",
            ),
            (
                "unknown_se_field.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, se_events: [{id: se0001, label: tap, bogus: 1}]}\n",
            ),
            (
                "parallel_same_speaker.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - {id: b0001, kind: parallel_group, lead: {id: b0002, speaker: a, text: あ}, concurrent: [{id: b0003, speaker: a, role: peer, anchor: start, text: い}]}\n",
            ),
            (
                "invalid_transition.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, transition: fast}\n",
            ),
            (
                "invalid_gap_override.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, gap_override_s: -0.2}\n",
            ),
            (
                "invalid_binaural_distance.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, binaural: {angle: 0, distance_m: 0, voice: normal}}\n",
            ),
            (
                "invalid_binaural_voice.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, binaural: {angle: 0, distance_m: 1, voice: shout}}\n",
            ),
            (
                "empty_unison_lines.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - {id: b0001, kind: unison, sync: per_line_speech_onset, lines: []}\n",
            ),
            (
                "zero_unison_duration.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - {id: b0001, kind: unison, sync: per_line_speech_onset, duration_hint_sec: 0, lines: [{id: b0002, voices: {a: {id: b0003, text: あ}, b: {id: b0004, text: い}}}]}\n",
            ),
            (
                "se_event_cue_at.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: se_event, mode: standalone_gap, se: {id: se0001, label: tap, at: 'cue:q'}}\n",
            ),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, yaml).expect("write invalid yaml");
            assert!(
                Script::load(&path).is_err(),
                "expected failure for {name}"
            );
        }

        let lookahead_path = dir.path().join("LOOKAHEAD.YAML");
        fs::write(
            &lookahead_path,
            r#"schema: otohane.script.v1
variant: recording
cast: {a: {name: 葵}}
timeline:
  - {id: b0001, kind: utterance, speaker: a, text: こんにちは, binaural: {angle: 0, distance_m: 0.8, voice: normal}}
  - {id: b0002, kind: se_event, mode: concurrent_next, se: {id: se0001, label: tap, owner: a}}
  - {id: b0003, kind: se_event, mode: standalone_gap, se: {id: se0002, label: gap, owner: a}}
  - {id: b0004, kind: utterance, speaker: a, text: こんにちは, binaural: {angle: 90, distance_m: 0.1, voice: voiced_whisper}}
"#,
        )
        .expect("write lookahead yaml");
        assert!(Script::is_compiled(&lookahead_path));
        let loaded = Script::load(&lookahead_path).expect("load uppercase YAML");
        assert_eq!(loaded.events["se0001"].angle, Some(90.0));
        assert_eq!(loaded.events["se0002"].angle, Some(0.0));

        let inspected = Script::inspect(&lookahead_path, None).expect("inspect uppercase YAML");
        assert_eq!(inspected.cast["a"].display_name, "葵");
        assert_eq!(inspected.timeline[0]["display_no"], 1);
        assert_eq!(inspected.timeline[3]["display_no"], 2);
        let bindings = txt::verify_and_rebind(&inspected, &Default::default())
            .expect("repeated lines with fallback display_no do not collide");
        assert_eq!(bindings.line_ids.len(), 2);
    }

    #[test]
    fn u2_txt_load_preserves_inline_se_placement_and_inline_cues() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("u2_inline_se.txt");
        fs::write(
            &path,
            "[SE: 扉]\n【右・密着】前[SE@solo: 鐘]後\n[SE: 開]こんにちは[SE: 閉]\n",
        )
        .expect("write u2 inline se");

        let script = Script::load(&path).expect("load U2 with inline SE");
        let standalone_se = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Se { label, .. } if label == "扉"))
            .expect("standalone SE line");
        assert!(
            !script.events.contains_key(&standalone_se.id),
            "standalone U2 SE keeps legacy alias behavior"
        );
        let standalone_alias = script
            .se_cues()
            .find(|(l, _, _)| l.id == standalone_se.id)
            .map(|(_, _, alias)| alias)
            .expect("standalone SE cue");
        assert_eq!(standalone_alias, "se:1:扉");

        let mid_utt = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Dialogue(s) if s == "前後"))
            .expect("middle dialogue line");
        let mid_se = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Se { label, .. } if label == "鐘"))
            .expect("inline SE line");
        let placement = script
            .events
            .get(&mid_se.id)
            .expect("inline SE must have EventPlacement");
        assert_eq!(placement.utterance.as_deref(), Some(mid_utt.id.as_str()));
        assert_eq!(placement.at, "cue:se_cue_1");
        assert_eq!(placement.offset, Some(1));
        assert_eq!(placement.owner.as_deref(), Some("solo"));
        assert_eq!(placement.angle, Some(90.0));
        assert!(!placement.standalone);

        let cues: Vec<_> = script.inline_cues().collect();
        assert_eq!(cues, vec![(mid_utt.id.as_str(), "se_cue_1", 1)]);

        let edge_utt = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Dialogue(s) if s == "こんにちは"))
            .expect("edge dialogue line");
        let start_se = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Se { label, .. } if label == "開"))
            .expect("start inline SE");
        let end_se = script
            .lines
            .iter()
            .find(|l| matches!(&l.kind, LineKind::Se { label, .. } if label == "閉"))
            .expect("end inline SE");
        assert_eq!(
            script.events[&start_se.id].utterance.as_deref(),
            Some(edge_utt.id.as_str())
        );
        assert_eq!(script.events[&start_se.id].at, "start");
        assert_eq!(script.events[&start_se.id].offset, None);
        assert_eq!(
            script.events[&end_se.id].utterance.as_deref(),
            Some(edge_utt.id.as_str())
        );
        assert_eq!(script.events[&end_se.id].at, "end");
        assert_eq!(script.events[&end_se.id].offset, None);
    }

    #[test]
    fn u2_txt_rejects_duplicate_se_anchors_in_both_load_and_inspect() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, content) in [
            ("inline_dup.txt", "前[SE: 鐘]{id=x}後[SE: 扉]{id=x}\n"),
            ("mixed_dup.txt", "[SE: 鐘]{id=x}\n前[SE: 扉]{id=x}後\n"),
            ("standalone_dup.txt", "[SE: 鐘]{id=x}\n[SE: 扉]{id=x}\n"),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, content).expect("write duplicate anchor script");
            assert!(
                Script::load(&path).is_err(),
                "Script::load must reject {name}"
            );
            assert!(
                Script::inspect(&path, None).is_err(),
                "Script::inspect must reject {name}"
            );
        }
    }

    #[test]
    fn compiled_yaml_rejects_duplicate_anchors_display_nos_se_cue_parallel_and_u64_max() {
        let dir = tempfile::tempdir().expect("tempdir");
        for (name, yaml) in [
            (
                "dup_anchor_inline.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, se_events: [{id: se0001, anchor_id: door, label: tap}, {id: se0002, anchor_id: door, label: bell}]}\n",
            ),
            (
                "dup_anchor_cross_block.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: se_event, mode: standalone_gap, se: {id: se0001, anchor_id: door, label: tap}}\n  - {id: b0002, kind: utterance, speaker: a, text: あ, se_events: [{id: se0002, anchor_id: door, label: bell}]}\n",
            ),
            (
                "invalid_anchor_id.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: あ, se_events: [{id: se0001, anchor_id: 'bad space', label: tap}]}\n",
            ),
            (
                "dup_display_no.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, display_no: 1, speaker: a, text: はい}\n  - {id: b0002, kind: utterance, display_no: 1, speaker: a, text: はい}\n",
            ),
            (
                "u64_max_display_no.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, display_no: 18446744073709551615, speaker: a, text: はい}\n",
            ),
            (
                "parallel_se_cue_anchor.yaml",
                "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline:\n  - id: b0001\n    kind: parallel_group\n    lead: {id: b0002, speaker: a, text: あいう, cues: {se_cue_1: {codepoint_offset: 1}}}\n    concurrent: [{id: b0003, speaker: b, role: peer, anchor: 'cue:se_cue_1', text: えお}]\n",
            ),
        ] {
            let path = dir.path().join(name);
            fs::write(&path, yaml).expect("write invalid yaml");
            let err = Script::load(&path).expect_err(&format!("expected failure for {name}"));
            assert_eq!(err.kind(), io::ErrorKind::InvalidData, "{name}: {err}");
            assert!(
                Script::inspect(&path, None).is_err(),
                "Script::inspect must also reject {name}"
            );
        }

        let collision_path = dir.path().join("missing_plus_explicit_display_no.yaml");
        fs::write(
            &collision_path,
            "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}}\ntimeline:\n  - {id: b0001, kind: utterance, speaker: a, text: はい}\n  - {id: b0002, kind: utterance, display_no: 1, speaker: a, text: はい}\n",
        )
        .expect("write missing+explicit yaml");
        let inspected = Script::inspect(&collision_path, None).expect("inspect missing+explicit");
        assert_eq!(inspected.timeline[0]["display_no"], 2);
        assert_eq!(inspected.timeline[1]["display_no"], 1);
        let b1 = txt::verify_and_rebind(&inspected, &Default::default()).expect("initial bind");
        assert_eq!(b1.line_ids.len(), 2);
        let b2 = txt::verify_and_rebind(&inspected, &b1).expect("unchanged rebind");
        assert_eq!(b2.line_ids, b1.line_ids);
    }
}
