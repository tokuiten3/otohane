use super::process::run_session;
use super::session::{self, SoundcraftSession};
use super::SoundcraftError;
use serde::Deserialize;
use serde_json::Value;
use std::{collections::HashMap, path::Path};

fn finite_f64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<f64, D::Error> {
    let value = f64::deserialize(d)?;
    if value.is_finite() {
        Ok(value)
    } else {
        Err(serde::de::Error::custom("expected a finite number"))
    }
}
fn finite_f64s<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<f64>, D::Error> {
    let values = Vec::<f64>::deserialize(d)?;
    if values.iter().all(|v| v.is_finite()) {
        Ok(values)
    } else {
        Err(serde::de::Error::custom("expected finite numbers"))
    }
}
fn mute_bool<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    match Value::deserialize(d)? {
        Value::Bool(b) => Ok(b),
        Value::Number(n) => match n.as_i64() {
            Some(0) => Ok(false),
            Some(1) => Ok(true),
            _ => Err(serde::de::Error::custom("expected a boolean or 0/1")),
        },
        _ => Err(serde::de::Error::custom("expected a boolean or 0/1")),
    }
}
#[derive(Debug, Clone, Deserialize)]
pub struct InspectionSource {
    pub id: i64,
    pub path: String,
    pub channels: i64,
    pub frames: i64,
    #[serde(default)]
    pub loaded: bool,
}
#[derive(Debug, Clone, Deserialize)]
pub struct InspectionClip {
    pub id: i64,
    pub start: i64,
    pub length: i64,
    pub offset: i64,
    pub source: i64,
    pub fade_in: i64,
    pub fade_out: i64,
    #[serde(deserialize_with = "mute_bool")]
    pub muted: bool,
    #[serde(deserialize_with = "finite_f64")]
    pub gain_db: f64,
}
#[derive(Debug, Clone, Deserialize)]
pub struct InspectionTrack {
    pub id: i64,
    #[serde(deserialize_with = "finite_f64s")]
    pub pan: Vec<f64>,
    #[serde(deserialize_with = "finite_f64")]
    pub volume_db: f64,
    #[serde(deserialize_with = "mute_bool")]
    pub mute: bool,
    pub comments: String,
    #[serde(default)]
    pub clips: Vec<InspectionClip>,
}
#[derive(Debug, Clone, Deserialize)]
pub struct EngineInspection {
    pub sources: Vec<InspectionSource>,
    pub tracks: Vec<InspectionTrack>,
}
fn isclose(a: f64, b: f64, rel: f64, abs: f64) -> bool {
    if a == b {
        return true;
    }
    if !a.is_finite() || !b.is_finite() {
        return false;
    }
    (a - b).abs() <= abs.max(rel * a.abs().max(b.abs()))
}
pub fn inspect(binary: &Path, session: &SoundcraftSession) -> Result<Value, String> {
    inspect_typed(binary, session).map_err(|e| e.to_string())
}
pub(super) fn inspect_typed(
    binary: &Path,
    session: &SoundcraftSession,
) -> Result<Value, SoundcraftError> {
    let output = run_session(
        binary,
        &session.session_path,
        ["--inspect".into(), "--compact".into()],
    )?;
    verify_inspection(&output, session)
}

fn verify_inspection(output: &str, session: &SoundcraftSession) -> Result<Value, SoundcraftError> {
    let observed: Value = serde_json::from_str(output).map_err(|e| e.to_string())?;
    let parsed: EngineInspection =
        serde_json::from_value(observed.clone()).map_err(|e| e.to_string())?;
    let expected_sources = session.document["sources"]
        .as_array()
        .ok_or("invalid sources")?;
    let sources: HashMap<_, _> = parsed.sources.iter().map(|s| (s.id, s)).collect();
    if sources.len() != parsed.sources.len()
        || sources.len() != expected_sources.len()
        || parsed.sources.iter().any(|s| !s.loaded)
    {
        return Err("SoundCraft did not load every referenced medium".into());
    }
    for expected in expected_sources {
        let actual = sources.get(&expected["id"].as_i64().ok_or("invalid source id")?);
        if !actual.is_some_and(|a| {
            expected["path"].as_str() == Some(a.path.as_str())
                && expected["channels"].as_i64() == Some(a.channels)
                && expected["frames"].as_i64() == Some(a.frames)
        }) {
            return Err("SoundCraft engine source readback mismatch".into());
        }
    }
    let expected_tracks = session.document["tracks"]
        .as_array()
        .ok_or("invalid tracks")?;
    let tracks: HashMap<_, _> = parsed.tracks.iter().map(|t| (t.id, t)).collect();
    if tracks.len() != parsed.tracks.len() || tracks.len() != expected_tracks.len() {
        return Err("SoundCraft engine clip/track inventory mismatch".into());
    }
    let mut clips = HashMap::new();
    for expected_track in expected_tracks {
        let track_id = expected_track["id"].as_i64().ok_or("invalid track id")?;
        let track = tracks
            .get(&track_id)
            .ok_or("missing SoundCraft engine track")?;
        let expected = expected_track["playlists"][0]["clips"]
            .as_array()
            .ok_or("invalid clips")?;
        let by_id: HashMap<_, _> = track.clips.iter().map(|clip| (clip.id, clip)).collect();
        if by_id.len() != track.clips.len() || by_id.len() != expected.len() {
            return Err("SoundCraft engine clip/track inventory mismatch".into());
        }
        for entry in expected {
            let id = entry["id"].as_i64().ok_or("invalid clip id")?;
            let actual = by_id
                .get(&id)
                .ok_or("SoundCraft engine clip track mismatch")?;
            if clips.insert(id, (*actual, entry)).is_some() {
                return Err("duplicate SoundCraft clip id".into());
            }
        }
        let mixer = &expected_track["mixer"];
        let pan = mixer["pan"].as_array().ok_or("invalid pan")?;
        if track.pan.len() != pan.len()
            || track
                .pan
                .iter()
                .zip(pan)
                .any(|(x, y)| !isclose(*x, y.as_f64().unwrap_or(f64::NAN), 1e-9, 1e-6))
            || !isclose(
                track.volume_db,
                mixer["volume_db"].as_f64().unwrap_or(f64::NAN),
                1e-6,
                1e-5,
            )
            || track.mute != mixer["mute"].as_bool().unwrap_or(false)
            || expected_track["comments"].as_str() != Some(track.comments.as_str())
        {
            return Err("SoundCraft engine mixer readback mismatch".into());
        }
    }
    for placement in &session.placements {
        for segment in &placement.segments {
            let (clip, expected) = clips
                .get(&segment.clip_id)
                .ok_or("SoundCraft engine placement readback mismatch")?;
            if clip.start != segment.start
                || clip.length != segment.length
                || clip.offset != segment.offset
            {
                return Err("SoundCraft engine placement readback mismatch".into());
            }
            if expected["content"]["Audio"]["source"].as_i64() != Some(clip.source)
                || expected["fade_in"]["len"].as_i64() != Some(clip.fade_in)
                || expected["fade_out"]["len"].as_i64() != Some(clip.fade_out)
                || clip.muted != expected["muted"].as_bool().unwrap_or(false)
                || !isclose(
                    clip.gain_db,
                    expected["gain_db"].as_f64().ok_or("invalid gain")?,
                    1e-6,
                    1e-5,
                )
            {
                return Err("SoundCraft engine clip processing readback mismatch".into());
            }
        }
    }
    Ok(observed)
}
pub(super) fn check_media_typed(session: &SoundcraftSession) -> Result<(), SoundcraftError> {
    let root = session
        .session_path
        .parent()
        .ok_or("SoundCraft session has no parent")?;
    for m in &session.media {
        if session::file_sha256_typed(&root.join(&m.path))? != m.content_sha256 {
            return Err("referenced media changed during SoundCraft export".into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{isclose, verify_inspection, SoundcraftSession};
    use serde_json::json;

    #[test]
    fn inspection_checks_clip_ids_by_track() {
        let mixer = json!({"pan": [0.0], "volume_db": 0, "mute": false});
        let expected = |id, ids: &[i64]| {
            json!({
                "id": id, "comments": "", "mixer": mixer,
                "playlists": [{"clips": ids.iter().map(|id| json!({"id":id})).collect::<Vec<_>>()}]
            })
        };
        let actual = |id, ids: &[i64]| {
            json!({
                "id": id, "comments": "", "pan": [0.0], "volume_db": 0, "mute": false,
                "clips": ids.iter().map(|id| json!({"id":id, "start":0, "length":1, "offset":0,
                    "source":1, "fade_in":0, "fade_out":0, "muted":false, "gain_db":0})).collect::<Vec<_>>()
            })
        };
        let session = SoundcraftSession {
            session_path: Default::default(),
            document: json!({"sources": [], "tracks": [expected(1, &[10,11]), expected(2, &[20])]}),
            placements: vec![],
            media: vec![],
        };
        let response = |first: &[i64], second: &[i64]| {
            json!({
                "sources": [], "tracks": [actual(2, second), actual(1, first)]
            })
        };
        let valid = response(&[11, 10], &[20]);
        assert_eq!(
            verify_inspection(&valid.to_string(), &session).expect("valid inspection"),
            valid
        );
        for invalid in [
            response(&[20, 11], &[10]),
            response(&[10, 11, 10], &[20]),
            response(&[10, 11], &[20, 10]),
        ] {
            assert!(
                verify_inspection(&invalid.to_string(), &session).is_err(),
                "{invalid}"
            );
        }
    }

    #[test]
    fn isclose_is_symmetric_and_finite() {
        let cases: &[(f64, f64, f64, f64, bool)] = &[
            (1.0, 1.1, 0.1, 0.0, true),
            (1.1, 1.0, 0.1, 0.0, true),
            (0.0, 1e-6, 1e-9, 1e-6, true),
            (0.0, 1.0001e-6, 1e-9, 1e-6, false),
            (f64::NAN, 1.0, 0.1, 1e-6, false),
            (1.0, f64::NAN, 0.1, 1e-6, false),
            (f64::INFINITY, f64::INFINITY, 0.1, 0.0, true),
            (f64::INFINITY, 1.0, 0.1, 1e-6, false),
            (f64::INFINITY, f64::NEG_INFINITY, 1.0, 1e6, false),
        ];
        for &(a, b, rel, abs, expected) in cases {
            assert_eq!(
                isclose(a, b, rel, abs),
                expected,
                "isclose({a}, {b}, {rel}, {abs})"
            );
            assert_eq!(
                isclose(b, a, rel, abs),
                expected,
                "isclose({b}, {a}, {rel}, {abs})"
            );
        }
    }
}
