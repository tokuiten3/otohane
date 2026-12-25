use super::{SoundcraftError, WavReadback};
use crate::projection::session::{SessionProjection, VoiceRegionProjection};
use otohane_dsp::loudness::LoudnessMeter;
use otohane_io::audio::Pcm24File;
use otohane_plan::snapshot::ContentHash;
use serde::Serialize;
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct EarFinding {
    pub check: &'static str,
    pub speaker: String,
    pub block_id: String,
    pub ear: &'static str,
    pub range: [usize; 2],
    pub target_pcm: String,
}

fn meter(ear: usize, rate: u32) -> Result<LoudnessMeter<'static>, SoundcraftError> {
    let weights = if ear == 0 { &[1., 0.] } else { &[0., 1.] };
    Ok(LoudnessMeter::with_window(weights, rate, 200)?)
}

pub(super) fn measure(
    project: &SessionProjection,
    root: &Path,
    wavs: &BTreeMap<String, WavReadback>,
) -> Result<Vec<EarFinding>, SoundcraftError> {
    let tracks: BTreeMap<_, _> = project
        .tracks
        .iter()
        .filter_map(|t| t.speaker.as_deref().map(|s| (t.track_id.as_str(), s)))
        .collect();
    let read = |name: &str| {
        let wav = wavs.get(name).ok_or("missing ear QC stem")?;
        let sha = ContentHash::parse_hex(&wav.wav_sha256).map_err(|e| e.to_string())?;
        Pcm24File::open(&root.join(&wav.filename), sha).map_err(SoundcraftError::io)
    };
    let mut sources = BTreeMap::<&str, Pcm24File>::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut beds = Vec::new();
    let mut by_block = BTreeMap::<&str, Vec<(&str, &VoiceRegionProjection)>>::new();
    for region in &project.regions {
        let Some(turn) = &region.utterance else {
            continue;
        };
        let speaker = *tracks
            .get(region.track_id.as_str())
            .ok_or("missing speaker for ear QC")?;
        if region.muted
            || !seen.insert((
                speaker,
                &turn.block_id,
                &turn.utterance_id,
                region.program_start_frame,
                region.frame_count,
            ))
        {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = sources.entry(speaker) {
            entry.insert(read(&format!("voice_{speaker}"))?);
        }
        if turn.role == "overlay" && turn.block_id == turn.utterance_id {
            beds.push((speaker, region));
            continue;
        }
        by_block
            .entry(&turn.block_id)
            .or_default()
            .push((speaker, region));
    }
    if by_block.is_empty() {
        return Ok(vec![]);
    }
    let rate = u32::try_from(project.sample_rate).map_err(|e| e.to_string())?;
    let se = read("se")?;
    let mut findings = Vec::new();
    for (block, regions) in by_block {
        for &(speaker, lead) in &regions {
            let role = &lead
                .utterance
                .as_ref()
                .ok_or("missing voice utterance")?
                .role;
            if role == "overlay" {
                continue;
            }
            let start = usize::try_from(lead.program_start_frame).map_err(|e| e.to_string())?;
            let length = usize::try_from(lead.frame_count).map_err(|e| e.to_string())?;
            let end = start.checked_add(length).ok_or("ear QC range overflow")?;
            let meters = |ear| -> Result<_, SoundcraftError> {
                Ok([meter(ear, rate)?, meter(ear, rate)?, meter(ear, rate)?])
            };
            let mut ears = [meters(0)?, meters(1)?];
            for first in (start..end).step_by(65536) {
                let last = end.min(first + 65536);
                let mut overlay = vec![0.; (last - first) * 2];
                for &(actor, region) in regions.iter().chain(&beds) {
                    if region
                        .utterance
                        .as_ref()
                        .ok_or("missing voice utterance")?
                        .role
                        != "overlay"
                        || speaker == actor
                    {
                        continue;
                    }
                    let a = (region.program_start_frame as usize).max(first);
                    let b = ((region.program_start_frame + region.frame_count) as usize).min(last);
                    if a < b {
                        for (sample, add) in overlay[(a - first) * 2..(b - first) * 2]
                            .iter_mut()
                            .zip(sources[actor].read(a..b).map_err(SoundcraftError::io)?)
                        {
                            *sample += add;
                        }
                    }
                }
                let voice = sources[speaker]
                    .read(first..last)
                    .map_err(SoundcraftError::io)?;
                let se = se.read(first..last).map_err(SoundcraftError::io)?;

                for [main, fx, other] in &mut ears {
                    main.consume(&voice)?;
                    fx.consume(&se)?;
                    other.consume(&overlay)?;
                }
            }
            for (ear, [main, fx, other]) in ears.into_iter().enumerate() {
                let v = main.finish()?.blocks;
                for (check, bus) in [("se_qc", fx), ("voice_masks_voice", other)] {
                    for (main, other) in v.iter().zip(bus.finish()?.blocks) {
                        // CAL-22 local-voice activity floor and excess level.
                        if main.weighted_energy > 10f64.powf((-65. + 0.691) / 10.)
                            && other.weighted_energy > main.weighted_energy * 10f64.powf(6. / 10.)
                        {
                            findings.push(EarFinding {
                                check,
                                speaker: speaker.into(),
                                block_id: block.into(),
                                ear: if ear == 0 { "L" } else { "R" },
                                range: [start + main.start_frame, start + main.end_frame],
                                target_pcm: wavs["mix"].pcm_sha256.clone(),
                            });
                        }
                    }
                }
            }
        }
    }
    Ok(findings)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_pcm24_stereo(path: &Path, frames: usize, amplitude: f64) -> WavReadback {
        let channels = 2usize;
        let data_len = frames * channels * 3;
        let mut wav = Vec::with_capacity(44 + data_len);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36u32 + data_len as u32).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes());
        wav.extend_from_slice(&(channels as u16).to_le_bytes());
        wav.extend_from_slice(&48_000u32.to_le_bytes());
        wav.extend_from_slice(&(48_000u32 * channels as u32 * 3).to_le_bytes());
        wav.extend_from_slice(&((channels * 3) as u16).to_le_bytes());
        wav.extend_from_slice(&24u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&(data_len as u32).to_le_bytes());
        for frame in 0..frames {
            let s = if amplitude == 0.0 {
                0i32
            } else {
                let phase = frame as f64 * std::f64::consts::TAU / 48.0;
                (amplitude * 8_388_607.0 * phase.sin()).round() as i32
            }
            .clamp(-8_388_608, 8_388_607);
            let b = &s.to_le_bytes()[..3];
            wav.extend_from_slice(b);
            wav.extend_from_slice(b);
        }
        std::fs::write(path, wav).unwrap();
        let sha = otohane_io::snapshot::hash_path(path).unwrap().to_hex();
        WavReadback {
            filename: path.file_name().unwrap().to_string_lossy().into_owned(),
            sample_rate: 48_000,
            channels: 2,
            bit_depth: 24,
            frame_count: frames as i64,
            wav_sha256: sha.clone(),
            pcm_sha256: sha,
        }
    }

    #[test]
    fn voice_masks_voice_checks_peer_against_overlay_but_not_peer() {
        let dir = tempfile::tempdir().unwrap();
        let mut wavs = BTreeMap::new();
        for (key, amp) in [
            ("voice_Lead", 0.05),
            ("voice_Peer", 0.05),
            ("voice_Overlay", 0.35),
            ("se", 0.0),
            ("mix", 0.0),
        ] {
            let path = dir.path().join(format!("{key}.wav"));
            wavs.insert(key.to_owned(), write_pcm24_stereo(&path, 48_000, amp));
        }
        let dummy = "00".repeat(32);
        let mut project: SessionProjection = serde_json::from_value(serde_json::json!({
            "sample_rate": 48_000,
            "program_frame_count": 48_000,
            "media": [
                {"media_id": "mL", "source_id": "lead", "path": dir.path().join("voice_Lead.wav"), "content_sha256": dummy, "frame_count": 48_000},
                {"media_id": "mP", "source_id": "peer", "path": dir.path().join("voice_Peer.wav"), "content_sha256": dummy, "frame_count": 48_000},
                {"media_id": "mO", "source_id": "overlay", "path": dir.path().join("voice_Overlay.wav"), "content_sha256": dummy, "frame_count": 48_000}
            ],
            "tracks": [
                {"track_id": "Lead", "speaker": "Lead", "source_id": "lead", "roles": ["edit_source"]},
                {"track_id": "Peer", "speaker": "Peer", "source_id": "peer", "roles": ["edit_source"]},
                {"track_id": "Overlay", "speaker": "Overlay", "source_id": "overlay", "roles": ["edit_source"]}
            ],
            "regions": [
                {"region_id": "rL", "track_id": "Lead", "media_id": "mL", "program_start_frame": 0, "source_start_frame": 0, "frame_count": 48_000, "utterance": {"block_id": "b0001", "utterance_id": "b0002", "role": "lead"}},
                {"region_id": "rP", "track_id": "Peer", "media_id": "mP", "program_start_frame": 0, "source_start_frame": 0, "frame_count": 48_000, "utterance": {"block_id": "b0001", "utterance_id": "b0003", "role": "peer"}},
                {"region_id": "rO", "track_id": "Overlay", "media_id": "mO", "program_start_frame": 0, "source_start_frame": 0, "frame_count": 48_000, "utterance": {"block_id": "b0001", "utterance_id": "b0004", "role": "overlay"}}
            ],
            "se_media": [],
            "se_tracks": [],
            "se_regions": []
        }))
        .unwrap();
        let masked = measure(&project, dir.path(), &wavs).unwrap();
        assert!(masked.iter().all(|f| f.check == "voice_masks_voice"));
        assert!(masked.iter().any(|f| f.speaker == "Lead"));
        assert!(masked.iter().any(|f| f.speaker == "Peer"));
        assert!(masked
            .iter()
            .all(|f| f.target_pcm == wavs["mix"].pcm_sha256));

        project.regions[2].utterance.as_mut().unwrap().block_id = "b0004".into();
        assert_eq!(measure(&project, dir.path(), &wavs).unwrap(), masked);
        project.regions[2].utterance.as_mut().unwrap().role = "peer".into();
        let peer_only = measure(&project, dir.path(), &wavs).unwrap();
        assert!(!peer_only.iter().any(|f| f.check == "voice_masks_voice"));
    }

    #[test]
    fn ear_windows_follow_96khz_program_frames() {
        let mut left = meter(0, 96000).unwrap();
        left.consume(&vec![0.; 57600]).unwrap();
        let blocks = left.finish().unwrap().blocks;
        assert_eq!(
            blocks
                .iter()
                .map(|b| [b.start_frame, b.end_frame])
                .collect::<Vec<_>>(),
            [[0, 19200], [9600, 28800]]
        );
    }
}
