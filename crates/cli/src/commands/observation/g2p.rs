use super::invalid;
use crate::{
    commands::util::InvalidResultExt,
    pass::{
        dialogue::{RecordedDialogue, RecordedWord},
        digest,
    },
    workflow::observation_unavailable,
};
use otohane_io::{script::LineKind, work::PreparedTrack};
use otohane_perception::{
    asr_alignment::{AsrUnit, Morpheme},
    replay::ReplayStore,
};
use otohane_plan::{
    observation::{AsrPositionEvidence, Observation, ObservationState, ObservationValue},
    snapshot::ContentHash,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct G2p {
    dictionary_sha256: String,
    line_romanizations: BTreeMap<String, String>,
    segment_words: BTreeMap<usize, Vec<RecordedWord>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    line_words: BTreeMap<String, Vec<RecordedWord>>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    line_phones: BTreeMap<String, Vec<String>>,
}

#[derive(Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct G2pBinding {
    cache_key: String,
    edit_sha256: String,
    script_sha256: String,
    asr_sha256: String,
    dialogue_sha256: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct G2pReplay {
    schema: String,
    binding: G2pBinding,
    readings_sha256: String,
    readings: G2p,
}

const G2P_REPLAY_SCHEMA: &str = "otohane.bound-dialogue-g2p-replay.v1";
const G2P_CACHE: &str = "otohane.dialogue-g2p-cache.v6";

fn json_digest(value: &impl Serialize) -> io::Result<ContentHash> {
    digest(&serde_json::to_vec(value).or_invalid()?)
}

impl G2pBinding {
    pub(super) fn new(
        track: &PreparedTrack,
        voice: &Observation,
        asr_key: ContentHash,
        dictionary: ContentHash,
        edit: ContentHash,
    ) -> io::Result<Self> {
        let ObservationState::Observed(ObservationValue::Asr(asr)) = voice.state() else {
            return Err(invalid("G2P には照合済みの ASR が必要です"));
        };
        let range = |value: otohane_plan::interval::SourceRange| {
            (value.start().value(), value.end().value())
        };
        let spans: Vec<_> = asr.coverage.spans().iter().copied().map(range).collect();
        let segments: Vec<_> = asr
            .segments
            .iter()
            .map(|segment| {
                (
                    range(segment.range),
                    segment.text.as_str(),
                    segment.position == AsrPositionEvidence::ProviderVerified,
                )
            })
            .collect();
        let windows: Vec<_> = asr
            .unaligned
            .iter()
            .map(|window| (range(window.window), window.text.as_str()))
            .collect();
        let asr_sha256 = json_digest(&(spans, segments, windows))?.to_hex();
        let script_sha256 = track.snapshot.script().to_hex();
        let edit_sha256 = edit.to_hex();
        let dialogue_sha256 = json_digest(&G2pInput::script_lines(track))?.to_hex();
        let cache_key = json_digest(&(
            G2P_CACHE,
            &edit_sha256,
            &script_sha256,
            asr_key.to_hex(),
            &asr_sha256,
            dictionary.to_hex(),
            &dialogue_sha256,
        ))?
        .to_hex();
        Ok(Self {
            cache_key,
            edit_sha256,
            script_sha256,
            asr_sha256,
            dialogue_sha256,
        })
    }

    pub(super) fn load(self, store: &ReplayStore) -> io::Result<Option<G2p>> {
        let Some((bytes, _)) = store
            .restore(&self.cache_key)
            .map_err(|error| observation_unavailable("g2p_replay_invalid", error))?
        else {
            return Ok(None);
        };
        let replay: G2pReplay = serde_json::from_slice(&bytes)
            .map_err(|error| observation_unavailable("g2p_replay_invalid", error))?;
        if replay.schema != G2P_REPLAY_SCHEMA
            || replay.binding != self
            || replay.readings_sha256 != json_digest(&replay.readings)?.to_hex()
        {
            return Err(observation_unavailable(
                "g2p_replay_invalid",
                "G2P replay の原音・台本・ASR・台詞・読みの束縛が一致しません",
            ));
        }
        Ok(Some(replay.readings))
    }

    pub(super) fn publish(self, store: &ReplayStore, readings: &G2p) -> io::Result<()> {
        let bytes = serde_json::to_vec(&json!({
            "schema":G2P_REPLAY_SCHEMA,
            "binding":self, "readings_sha256":json_digest(readings)?.to_hex(),
            "readings":readings,
        }))
        .or_invalid()?;
        store
            .publish(&self.cache_key, &bytes, json!({"format":"dialogue-g2p"}))
            .map_err(|error| observation_unavailable("g2p_replay_invalid", error))
    }
}

pub(super) fn dialogue(
    voice: Observation,
    emissions: Observation,
    mut g2p: G2p,
    dictionary: ContentHash,
) -> io::Result<(Observation, RecordedDialogue)> {
    validate_dictionary(&g2p, dictionary)?;
    let line_words = std::mem::take(&mut g2p.line_words);
    let question_recording_sha256 = json_digest(&g2p)?;
    Ok((
        voice,
        RecordedDialogue {
            emissions,
            recording_sha256: question_recording_sha256,
            g2p_dictionary_sha256: dictionary,
            line_romanizations: g2p.line_romanizations,
            line_phones: g2p.line_phones,
            segment_words: g2p.segment_words,
            line_words,
        },
    ))
}

pub(super) fn validate_dictionary(g2p: &G2p, expected: ContentHash) -> io::Result<()> {
    if ContentHash::parse_hex(&g2p.dictionary_sha256).ok() != Some(expected) {
        return Err(observation_unavailable(
            "g2p_dictionary_identity_mismatch",
            "G2P の辞書 SHA が実行設定と一致しません",
        ));
    }
    Ok(())
}

pub(super) struct RawG2p {
    pub(super) readings: BTreeMap<String, Vec<Morpheme>>,
    pub(super) identity: Value,
}

fn recorded_words(morphemes: &[Morpheme]) -> Vec<RecordedWord> {
    morphemes
        .iter()
        .filter(|word| !word.romanization.is_empty())
        .map(|word| RecordedWord {
            start: word.start,
            end: word.end,
            pronunciation: word.pronunciation.clone(),
            romanization: word.romanization.clone(),
            phones: word.phones.clone(),
        })
        .collect()
}

pub(super) struct G2pInput<'a> {
    script: &'a otohane_io::script::Script,
    texts: Vec<&'a str>,
    lines: BTreeMap<&'a str, &'a str>,
}

impl<'a> G2pInput<'a> {
    fn script_lines(track: &'a PreparedTrack) -> BTreeMap<&'a str, &'a str> {
        track
            .script
            .lines
            .iter()
            .filter_map(|line| match &line.kind {
                LineKind::Dialogue(text) => Some((
                    line.id.as_str(),
                    track
                        .script
                        .readings
                        .get(&line.id)
                        .map_or(text.as_str(), |r| r.0.as_str()),
                )),
                _ => None,
            })
            .collect()
    }

    pub(super) fn new(track: &'a PreparedTrack, units: &'a [AsrUnit]) -> Self {
        Self::from_texts(track, units.iter().map(|unit| unit.text()))
    }

    pub(super) fn from_observation(
        track: &'a PreparedTrack,
        voice: &'a Observation,
    ) -> io::Result<Self> {
        let ObservationState::Observed(ObservationValue::Asr(asr)) = voice.state() else {
            return Err(invalid("G2P には検証済みの ASR が必要です"));
        };
        Ok(Self::from_texts(
            track,
            asr.segments.iter().map(|segment| segment.text.as_str()),
        ))
    }

    fn from_texts(track: &'a PreparedTrack, units: impl Iterator<Item = &'a str>) -> Self {
        let lines = Self::script_lines(track);
        let mut seen = BTreeSet::new();
        let texts = units
            .chain(lines.values().copied())
            .filter(|text| !text.is_empty() && seen.insert(*text))
            .collect();
        Self {
            script: &track.script,
            texts,
            lines,
        }
    }

    pub(super) fn readings(
        &self,
        identity: &Value,
        mut request: impl FnMut(&str) -> io::Result<Vec<Morpheme>>,
    ) -> io::Result<RawG2p> {
        let mut readings = BTreeMap::new();
        for &text in &self.texts {
            readings.insert(text.to_owned(), request(text)?);
        }
        Ok(RawG2p {
            readings,
            identity: identity.clone(),
        })
    }

    pub(super) fn bind(
        &self,
        voice: &Observation,
        raw: RawG2p,
        dictionary: ContentHash,
    ) -> io::Result<G2p> {
        let ObservationState::Observed(ObservationValue::Asr(asr)) = voice.state() else {
            return Err(invalid("G2P には検証済みの ASR が必要です"));
        };
        let line_romanizations = self
            .lines
            .iter()
            .filter_map(|(&id, &text)| {
                let reading: String = raw
                    .readings
                    .get(text)
                    .into_iter()
                    .flatten()
                    .map(|word| word.romanization.as_str())
                    .collect();
                (!reading.is_empty()).then(|| (id.to_owned(), reading))
            })
            .collect();
        let segment_words = asr
            .segments
            .iter()
            .enumerate()
            .filter(|(_, segment)| segment.position == AsrPositionEvidence::ProviderVerified)
            .map(|(index, segment)| {
                let words = recorded_words(
                    raw.readings
                        .get(&segment.text)
                        .ok_or_else(|| invalid("ASR unit の G2P がありません"))?,
                );
                Ok((index, words))
            })
            .collect::<io::Result<_>>()?;
        let mut line_words = BTreeMap::new();
        for (&id, &text) in &self.lines {
            let Some(reading) = raw.readings.get(text) else {
                continue;
            };
            let mut words = recorded_words(reading);
            if let Some((_, map)) = self.script.readings.get(id) {
                for word in &mut words {
                    let start = map.get(word.start);
                    let end = word.end.checked_sub(1).and_then(|end| map.get(end));
                    let (Some(start), Some(end)) = (start, end) else {
                        return Err(invalid(format!(
                            "ルビの座標が台本の範囲を超えています: {id}"
                        )));
                    };
                    word.start = start.0;
                    word.end = end.1;
                }
            }
            if !words.is_empty() {
                line_words.insert(id.to_owned(), words);
            }
        }
        let line_phones = line_words
            .iter()
            .map(|(id, words)| {
                (
                    id.clone(),
                    words
                        .iter()
                        .flat_map(|word| word.phones.iter().cloned())
                        .collect::<Vec<_>>(),
                )
            })
            .collect();
        Ok(G2p {
            dictionary_sha256: dictionary.to_hex(),
            line_romanizations,
            segment_words,
            line_words,
            line_phones,
        })
    }
}
