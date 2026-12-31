use super::*;
use crate::wav;
use otohane_dsp::{
    loudness::{integrated_lufs, LoudnessMeter},
    stats,
};
use otohane_io::{audio::with_verified_audio, script::LineKind, timeline_v3::Timeline};

type Session = (String, String);

pub(super) struct SessionLevels {
    pub median: f64,
    pub levels: BTreeMap<Session, f64>,
}

impl SessionLevels {
    pub(super) fn gain(
        &self,
        speaker: &str,
        audio: &otohane_io::work::AudioPaths,
    ) -> io::Result<pass::speaker_build::SpeakerGain> {
        let normal_lufs = self.levels[&(speaker.to_owned(), audio.recording_session.clone())];
        let offset_db =
            otohane_plan::gain_plan::quantize(self.median - normal_lufs).map_err(invalid)?;
        Ok(pass::speaker_build::SpeakerGain {
            recording_session: audio.recording_session.clone(),
            normal_lufs,
            offset_db,
        })
    }
}
pub(super) fn session_levels(
    tracks: &[(&Track, Timeline)],
    cast: &BTreeMap<String, otohane_foundation::config::CastMember>,
) -> io::Result<SessionLevels> {
    let mut measurements = BTreeMap::<Session, Vec<f64>>::new();
    let mut references = BTreeMap::new();
    for (track, timeline) in tracks {
        let full = Script::load_with_cast(&track.script, cast)?;
        for (speaker, lane) in &timeline.lanes {
            let audio = &track.voices[speaker];
            let key = (speaker.clone(), audio.recording_session.clone());
            if let Some(value) = audio.reference_lufs {
                if !value.is_finite()
                    || references
                        .insert(key.clone(), value)
                        .is_some_and(|v| v != value)
                {
                    return Err(invalid("conflicting or invalid session reference LUFS"));
                }
            }
            let energies = measurements.entry(key).or_default();
            let mut script = full.clone();
            script.retain_voice(speaker)?;
            let mut normal = true;
            let mut lines = std::collections::BTreeSet::new();
            for line in &script.lines {
                match &line.kind {
                    LineKind::Binaural { voice, .. } => {
                        normal = voice == "通常発声" || voice == "normal"
                    }
                    LineKind::Dialogue(_) if normal => {
                        lines.insert(&line.id);
                    }
                    _ => {}
                }
            }
            with_verified_audio(
                &audio.edit,
                ContentHash::parse_hex(&lane.sha256).map_err(invalid)?,
                |reader| {
                    let info = reader.info();
                    let channels = info.channels as usize;
                    if !(1..=2).contains(&channels) || info.sample_rate != lane.sample_rate {
                        return Err(invalid("invalid session audio"));
                    }
                    let mut meter = LoudnessMeter::new(&[1., 1.][..channels], info.sample_rate)
                        .map_err(invalid)?;
                    let mut data = vec![0.; 8192 * channels];
                    for span in lane
                        .clips
                        .iter()
                        .filter(|c| lines.contains(&c.utterance_id))
                        .flat_map(|c| &c.speech)
                    {
                        reader.seek_frame(span[0] as u64)?;
                        let mut remaining = span[1] - span[0];
                        while remaining > 0 {
                            let count = remaining.min(8192);
                            let chunk = &mut data[..count as usize * channels];
                            wav::read_exact_frames(reader, chunk)?;
                            meter.consume(chunk).map_err(invalid)?;
                            remaining -= count;
                        }
                    }
                    energies.extend(
                        meter
                            .finish()
                            .map_err(invalid)?
                            .blocks
                            .iter()
                            .map(|b| b.weighted_energy),
                    );
                    Ok(())
                },
            )?;
        }
    }
    let levels = measurements
        .into_iter()
        .map(|(key, blocks)| {
            let level = integrated_lufs(&blocks)
                .map_err(invalid)?
                .or_else(|| references.get(&key).copied())
                .ok_or_else(|| {
                    invalid(format!(
                        "missing normal voice LUFS for {key:?}; specify reference_lufs"
                    ))
                })?;
            Ok((key, level))
        })
        .collect::<io::Result<BTreeMap<_, _>>>()?;
    let median = stats::median(&mut levels.values().copied().collect::<Vec<_>>());
    Ok(SessionLevels { median, levels })
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header};
    use serde_json::json;

    #[test]
    fn session_reference_excludes_whispers_and_applies_across_tracks() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        fs::write(root.join("otohane.yaml"),"schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast: {a: {name: A}, b: {name: B}}\ntracks: [Tr1, Tr2]\nscript: '{track}.yaml'\naudio: {edit: '{track}-{speaker}.wav', recording_session: booth, reference_lufs: -42}\n").unwrap();
        for (track, voice, amplitude) in [("Tr1", "normal", 0.1), ("Tr2", "whisper", 0.01)] {
            fs::write(root.join(format!("{track}.yaml")), format!("schema: otohane.script.v1\nvariant: recording\ncast: {{a: {{}}, b: {{}}}}\ntimeline:\n  - {{id: b0001, kind: utterance, speaker: a, text: あ, binaural: {{angle: 0, distance_m: 1, voice: {voice}}}}}\n  - {{id: b0002, kind: utterance, speaker: b, text: い, binaural: {{angle: 0, distance_m: 1, voice: normal}}}}\n")).unwrap();
            let mut samples = pcm24_wave_header(48000, 48000, 1).unwrap();
            append_pcm24(
                &(0..48000)
                    .map(|n| amplitude * (f64::from(n) * std::f64::consts::TAU / 48.).sin())
                    .collect::<Vec<_>>(),
                &mut samples,
            );
            for speaker in ["a", "b"] {
                fs::write(root.join(format!("{track}-{speaker}.wav")), &samples).unwrap();
            }
        }
        let work = Work::load(root).unwrap();
        let tracks=work.tracks.iter().map(|track|{
            let mut lanes=BTreeMap::new();
            for (s,audio) in &track.voices {
                let id=if s=="a" {"b0001"} else {"b0002"};
                let mut clip = json!({"segment":id,"utterance_id":id,"block_id":id,"role":"peer","source":[0,48000],"program":[0,48000],"acoustic":[[0,48000]]});
                if s == "a" { clip["speech"] = json!([[0,48000]]); }
                lanes.insert(s,json!({"source":s,"sha256":hash_path(&audio.edit).unwrap().to_hex(),"snapshot_sha256":"11".repeat(32),"frames":48000,"sample_rate":48000,"clock_id":1,"clips":[clip]}));
            }
            let t=json!({"schema":"otohane.timeline.v3","program_clock":48000,"program_frames":48000,"lanes":lanes,"blocks":{"b0001":[0,48000],"b0002":[0,48000]}});
            (track,Timeline::decode(&serde_json::to_vec(&t).unwrap()).unwrap())
        }).collect::<Vec<_>>();
        let all = session_levels(&tracks, &BTreeMap::new()).unwrap();
        let single = session_levels(&tracks[..1], &BTreeMap::new()).unwrap();
        assert_eq!(all.levels, single.levels);
        assert_eq!(all.levels[&("b".into(), "booth".into())], -42.);
        assert!((all.levels[&("a".into(), "booth".into())] + 23.).abs() < 0.2);
    }
}
