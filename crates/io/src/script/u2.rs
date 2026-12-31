use super::{
    txt::{self, TxtLine},
    CueMode, EventAnchor, EventPlacement, Line, LineKind, ReadingMap, Script,
};
use crate::invalid;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    io,
};
use unicode_normalization::UnicodeNormalization;

fn norm(s: &str) -> String {
    s.nfc()
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_standalone_se(s: &str) -> bool {
    let s = txt::trim_line(s);
    matches!(
        txt::parse_se_tag_prefix(s, &txt::Cast::default(), 1, false),
        Ok(Some((_, rest))) if txt::trim_line(rest).is_empty()
    )
}

#[derive(Default)]
struct Lowering {
    lines: Vec<(usize, LineKind)>,
    readings: Vec<(usize, ReadingMap)>,
    events: Vec<EventDraft>,
    stops: Vec<(usize, usize)>,
    active: BTreeMap<String, (usize, String)>,
    seen_anchors: BTreeSet<String>,
    angles: BTreeMap<String, f64>,
    has_track: bool,
    has_content: bool,
}
struct EventDraft {
    se: usize,
    dialogue: usize,
    at: EventAnchor,
    offset: Option<usize>,
    owner: Option<String>,
    angle: Option<f64>,
    pan: Option<f64>,
}

pub(super) fn load(
    text: &str,
    sha256: String,
    cast: txt::Cast,
    interpret_cues: bool,
) -> io::Result<Script> {
    let mut script = Lowering::default();
    for (number, raw) in txt::numbered_lines(text) {
        script.line(number, txt::trim_line(raw), &cast, interpret_cues)?;
    }
    script.finish(sha256)
}

impl Lowering {
    fn line(
        &mut self,
        number: usize,
        line: &str,
        cast: &txt::Cast,
        interpret: bool,
    ) -> io::Result<()> {
        let kind = match txt::classify_line(line, cast, number, interpret)? {
            TxtLine::Blank | TxtLine::Rule => return Ok(()),
            TxtLine::TrackHeading(..) => {
                if self.has_track || self.has_content {
                    return Err(invalid(format!("{number}行: トラック見出し重複")));
                }
                self.has_track = true;
                LineKind::Other(line.to_owned())
            }
            TxtLine::Acting(speaker, body) => {
                let normalized = norm(body);
                if normalized.is_empty() {
                    return Err(invalid("empty performance"));
                }
                if let Some(name) = speaker {
                    if cast.resolve(name).is_none() {
                        return Err(invalid(format!(
                            "{number}行: 演技対象が未登録または未指定です {name}"
                        )));
                    }
                }
                LineKind::Performance(normalized)
            }
            TxtLine::StandaloneSe(se) if interpret => {
                txt::track_se_anchors(&se.anchor_id, &mut self.seen_anchors, number)?;
                self.has_content = true;
                self.push_se(number, se.label, se.action)?;
                return Ok(());
            }
            TxtLine::StandaloneSe(_) | TxtLine::Section => LineKind::Other(line.to_owned()),
            TxtLine::StageDirection(body) => {
                let normalized = norm(body);
                if normalized.is_empty() {
                    return Err(invalid(format!("{number}行: ト書きが空です")));
                }
                LineKind::StageDirection(normalized)
            }
            TxtLine::SlashDirection(body) => LineKind::StageDirection(norm(body)),
            TxtLine::Parenthesized(body) if is_standalone_se(body) => {
                LineKind::Other(line.to_owned())
            }
            TxtLine::Parenthesized(body) => LineKind::StageDirection(body.to_owned()),
            TxtLine::Speech => return self.speech(number, line, cast, interpret),
        };
        self.lines.push((number, kind));
        Ok(())
    }

    fn speech(
        &mut self,
        number: usize,
        mut line: &str,
        cast: &txt::Cast,
        interpret: bool,
    ) -> io::Result<()> {
        if let Some((binaural, rest)) = txt::parse_japanese_binaural_prefix(line) {
            self.angles
                .insert(cast.first_id().to_owned(), f64::from(binaural.angle));
            self.lines.push((
                number,
                LineKind::Binaural {
                    angle: binaural.angle.to_string(),
                    distance: binaural.distance_m.to_string(),
                    voice: binaural.voice.to_owned(),
                },
            ));
            line = txt::trim_line(rest);
            if line.is_empty() {
                return Ok(());
            }
        } else if let Some(note) = txt::classify_non_binaural_bracketed(line) {
            let kind = match note {
                txt::BracketedNote::TrackHeader => LineKind::Other(line.to_owned()),
                txt::BracketedNote::InvalidBinaural(inner) => {
                    return Err(invalid(format!(
                        "{number}行: 不正なバイノーラル定位タグ: 【{inner}】"
                    )))
                }
                txt::BracketedNote::Performance => LineKind::Performance(line.to_owned()),
            };
            self.lines.push((number, kind));
            return Ok(());
        }
        let parsed = txt::parse_speech(line, cast, number, interpret)?;
        self.has_content = true;
        let dialogue = self.lines.len();
        if let Some(reading) = txt::build_reading_map(&parsed.text, &parsed.ruby_spans) {
            self.readings.push((dialogue, reading));
        }
        self.lines.push((number, LineKind::Dialogue(parsed.text)));
        if !interpret {
            return Ok(());
        }
        txt::track_se_anchors(
            parsed
                .se_events
                .iter()
                .filter_map(|event| event.anchor_id.as_ref()),
            &mut self.seen_anchors,
            number,
        )?;
        for event in parsed.se_events {
            let offset = match &event.at {
                EventAnchor::Cue(cue) => parsed.cues.get(cue).map(|cue| cue.codepoint_offset),
                EventAnchor::Start | EventAnchor::End => None,
            };
            let angle = event
                .owner
                .as_deref()
                .and_then(|s| self.angles.get(s).copied());
            let se = self.push_se(number, event.label, event.action)?;
            self.events.push(EventDraft {
                se,
                dialogue,
                offset,
                at: event.at,
                owner: event.owner,
                angle,
                pan: event.pan,
            });
        }
        Ok(())
    }

    fn push_se(
        &mut self,
        number: usize,
        label: String,
        action: txt::SeAction,
    ) -> io::Result<usize> {
        let index = self.lines.len();
        let (mode, label) = match action {
            txt::SeAction::Once => (CueMode::OneShot, norm(&label)),
            txt::SeAction::StreamStart { stream } => {
                let key = norm(&stream);
                let label = norm(&label);
                if let Some((start, _)) = self.active.insert(key.clone(), (index, label.clone())) {
                    let first = self.lines[start].0;
                    return Err(invalid(format!(
                        "line {number}, {key:?}: continuous SE already started at line {first}"
                    )));
                }
                (CueMode::Start, label)
            }
            txt::SeAction::StreamStop { stream } => {
                let key = norm(&stream);
                let (start, label) = self.active.remove(&key).ok_or_else(|| {
                    invalid(format!(
                        "line {number}, {key:?}: continuous SE stop has no matching start"
                    ))
                })?;
                self.stops.push((index, start));
                (CueMode::Stop, label)
            }
        };
        self.lines.push((
            number,
            LineKind::Se {
                mode,
                label,
                linked_start: None,
            },
        ));
        Ok(index)
    }

    fn finish(mut self, sha256: String) -> io::Result<Script> {
        if let Some((label, (index, _))) = self
            .active
            .iter()
            .min_by_key(|(_, (i, _))| self.lines[*i].0)
        {
            let first = self.lines[*index].0;
            return Err(invalid(format!(
                "line {first}, {label:?}: continuous SE has no matching stop"
            )));
        }
        let ids = stable_line_ids(&self.lines);
        for (stop, start) in self.stops {
            if let LineKind::Se { linked_start, .. } = &mut self.lines[stop].1 {
                *linked_start = Some(ids[start].clone());
            }
        }
        let readings = self
            .readings
            .into_iter()
            .map(|(i, reading)| (ids[i].clone(), reading))
            .collect();
        let events = self
            .events
            .into_iter()
            .map(|event| {
                let placement = EventPlacement {
                    standalone: false,
                    gap_override_s: None,
                    utterance: Some(ids[event.dialogue].clone()),
                    offset: event.offset,
                    at: event.at,
                    owner: event.owner,
                    angle: event.angle,
                    pan: event.pan,
                };
                (ids[event.se].clone(), placement)
            })
            .collect();
        let lines = self
            .lines
            .into_iter()
            .zip(ids)
            .map(|((line_number, kind), id)| Line {
                line_number,
                kind,
                id,
            })
            .collect();
        Ok(Script {
            sha256,
            lines,
            readings,
            events,
            compiled: None,
        })
    }
}

fn stable_line_ids(lines: &[(usize, LineKind)]) -> Vec<String> {
    let keys: Vec<String> = lines
        .iter()
        .map(|(_, kind)| {
            let text = match kind {
                LineKind::Dialogue(s) => format!("dialogue:{s}"),
                LineKind::StageDirection(s) => format!("stage:{s}"),
                LineKind::Performance(s) => format!("performance:{s}"),
                LineKind::Binaural {
                    angle,
                    distance,
                    voice,
                } => format!("binaural:{angle:?}:{distance:?}:{voice:?}"),
                LineKind::Se { label, mode, .. } => {
                    let mode = match mode {
                        CueMode::OneShot => "OneShot",
                        CueMode::Start => "Start",
                        CueMode::Stop => "Stop",
                    };
                    format!("se:{label:?}:{mode}")
                }
                LineKind::Other(s) => format!("other:{s}"),
            };
            format!("{:x}", Sha256::digest(text.as_bytes()))
        })
        .collect();
    let mut occurrences = HashMap::new();
    let mut ids = Vec::with_capacity(lines.len());
    for i in 0..lines.len() {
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
        ids.push(id);
    }

    ids
}
