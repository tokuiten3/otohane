use super::ReferenceKind;
use crate::invalid;
use otohane_foundation::config::{params::OVERLAY_GAIN_DB, CastMember};
use serde::Deserialize;
use std::{
    collections::{BTreeMap, HashSet},
    io,
};

#[derive(Debug, Clone, Default, PartialEq)]
pub enum TextOverride {
    #[default]
    Inherit,
    Clear,
    Set(String),
}

impl TextOverride {
    pub fn apply(self, fallback: Option<String>) -> Option<String> {
        match self {
            Self::Inherit => fallback,
            Self::Clear => None,
            Self::Set(value) => Some(value),
        }
    }
}

impl<'de> Deserialize<'de> for TextOverride {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(d)?.map_or(Self::Clear, Self::Set))
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioSpec {
    pub recording_session: Option<String>,
    pub reference_lufs: Option<f64>,
    pub edit: Option<String>,
    pub delivery: Option<String>,
    pub processed: Option<String>,
    pub marker: Option<String>,
}

impl AudioSpec {
    pub fn overlay(mut self, overrides: Option<&AudioOverrides>) -> Self {
        if let Some(o) = overrides {
            self.recording_session = o.recording_session.clone().or(self.recording_session);
            self.reference_lufs = o.reference_lufs.or(self.reference_lufs);
            self.edit = o.edit.clone().apply(self.edit);
            self.delivery = o.delivery.clone().apply(self.delivery);
            self.processed = o.processed.clone().apply(self.processed);
            self.marker = o.marker.clone().apply(self.marker);
        }
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AudioOverrides {
    pub recording_session: Option<String>,
    pub reference_lufs: Option<f64>,
    pub edit: TextOverride,
    pub delivery: TextOverride,
    pub processed: TextOverride,
    pub marker: TextOverride,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrackOverrides {
    pub id: String,
    #[serde(default)]
    pub script: TextOverride,
    #[serde(default)]
    pub audio: Option<AudioOverrides>,
    #[serde(default)]
    pub voices: Option<BTreeMap<String, AudioOverrides>>,
    #[serde(default)]
    pub voices_template: Option<AudioOverrides>,
    #[serde(default)]
    pub overlay_gain_db: Option<f64>,
}

impl From<String> for TrackOverrides {
    fn from(id: String) -> Self {
        Self {
            id,
            ..Self::default()
        }
    }
}

pub enum TrackAudio {
    Single(AudioSpec),
    Voices(BTreeMap<String, AudioSpec>),
}

impl TrackAudio {
    pub(super) fn project<T>(self, f: impl Fn(AudioSpec) -> T) -> (Option<T>, BTreeMap<String, T>) {
        match self {
            Self::Single(audio) => (Some(f(audio)), BTreeMap::new()),
            Self::Voices(voices) => (
                None,
                voices
                    .into_iter()
                    .map(|(speaker, audio)| (speaker, f(audio)))
                    .collect(),
            ),
        }
    }
}

impl TrackOverrides {
    pub fn validate(
        &self,
        cast: &BTreeMap<String, CastMember>,
        identifier: fn(&str) -> io::Result<()>,
    ) -> io::Result<()> {
        let id = &self.id;
        if let Some(audio) = &self.audio {
            validate_finite_ref(&format!("track {id}.audio"), audio.reference_lufs)?;
        }
        if let Some(template) = &self.voices_template {
            validate_finite_ref(
                &format!("track {id}.voices_template"),
                template.reference_lufs,
            )?;
        }
        if let Some(voices) = &self.voices {
            if voices.is_empty() {
                return Err(invalid("empty voices"));
            }
            for (speaker, audio) in voices {
                identifier(speaker)?;
                if !cast.is_empty() && !cast.contains_key(speaker) {
                    return Err(invalid(format!(
                        "track {id}: unknown voice speaker {speaker:?} not in cast"
                    )));
                }
                validate_finite_ref(
                    &format!("track {id}.voices.{speaker}"),
                    audio.reference_lufs,
                )?;
            }
        } else if self.voices_template.is_some() && cast.is_empty() {
            return Err(invalid("voices_template requires cast or voices"));
        }
        if self
            .overlay_gain_db
            .is_some_and(|db| !OVERLAY_GAIN_DB.contains(&db))
        {
            return Err(invalid(format!(
                "track {id}: overlay_gain_db must be finite and between -144.0 and 0.0"
            )));
        }
        Ok(())
    }

    pub fn track_audio(
        &self,
        common: &AudioSpec,
        cast: &BTreeMap<String, CastMember>,
    ) -> TrackAudio {
        let base = common
            .clone()
            .overlay(self.audio.as_ref())
            .overlay(self.voices_template.as_ref());
        match &self.voices {
            Some(voices) => TrackAudio::Voices(
                voices
                    .iter()
                    .map(|(name, overrides)| (name.clone(), base.clone().overlay(Some(overrides))))
                    .collect(),
            ),
            None if self.voices_template.is_some()
                || (!cast.is_empty()
                    && base
                        .edit
                        .as_deref()
                        .is_some_and(|edit| edit.contains("{speaker}"))) =>
            {
                TrackAudio::Voices(
                    cast.keys()
                        .map(|name| (name.clone(), base.clone()))
                        .collect(),
                )
            }
            None => TrackAudio::Single(base),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReferenceSpec {
    pub id: String,
    pub audio: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub kind: Option<ReferenceKind>,
    #[serde(default)]
    pub track: Option<String>,
}

impl ReferenceSpec {
    pub fn validate_track(&self, track_ids: &HashSet<String>) -> io::Result<()> {
        match (self.kind, self.track.as_deref()) {
            (Some(ReferenceKind::AlternateTake), Some(track)) if track_ids.contains(track) => {
                Ok(())
            }
            (Some(ReferenceKind::AlternateTake), _) => Err(invalid(format!(
                "reference {}: alternate_take requires a declared track",
                self.id
            ))),
            (_, Some(_)) => Err(invalid(format!(
                "reference {}: track is only allowed for alternate_take",
                self.id
            ))),
            _ => Ok(()),
        }
    }
}

pub(super) fn validate_finite_ref(scope: &str, reference_lufs: Option<f64>) -> io::Result<()> {
    if reference_lufs.is_some_and(|v| !v.is_finite()) {
        return Err(invalid(format!("{scope}: reference_lufs must be finite")));
    }
    Ok(())
}
