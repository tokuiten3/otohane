use super::{SoundcraftError, WavReadback};
use crate::projection::session::SessionProjection;
use otohane_dsp::loudness::{lufs_to_energy, LoudnessMeter};
use otohane_io::audio::Pcm24File;
use otohane_io::timeline_v3::ClipRole;
use otohane_plan::snapshot::ContentHash;
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::{collections::BTreeMap, path::Path};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct EarFinding {
    pub check: Cow<'static, str>,
    pub speaker: String,
    pub block_id: String,
    pub ear: Cow<'static, str>,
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
    let read = |name: &str| -> Result<_, SoundcraftError> {
        let wav = wavs.get(name).ok_or("missing ear QC stem")?;
        let sha = ContentHash::parse_hex(&wav.wav_sha256).map_err(|e| e.to_string())?;
        Ok(Pcm24File::open(&root.join(&wav.filename), sha)?)
    };
    let mut sources = BTreeMap::<&str, Pcm24File>::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut beds = Vec::new();
    struct Turn<'a> {
        speaker: &'a str,
        frames: std::ops::Range<usize>,
        overlay: bool,
    }
    let mut by_block = BTreeMap::<&str, Vec<Turn<'_>>>::new();
    for region in &project.regions {
        let Some(turn) = &region.utterance else {
            continue;
        };
        let speaker = *tracks
            .get(region.track_id.as_str())
            .ok_or("missing speaker for ear QC")?;
        if !seen.insert((
            speaker,
            &turn.block_id,
            &turn.utterance_id,
            region.program_start_frame,
            region.frame_count,
        )) {
            continue;
        }
        if let std::collections::btree_map::Entry::Vacant(entry) = sources.entry(speaker) {
            entry.insert(read(&format!("voice_{speaker}"))?);
        }
        let start = usize::try_from(region.program_start_frame).map_err(|e| e.to_string())?;
        let length = usize::try_from(region.frame_count).map_err(|e| e.to_string())?;
        let end = start.checked_add(length).ok_or("ear QC range overflow")?;
        let entry = Turn {
            speaker,
            frames: start..end,
            overlay: turn.role == ClipRole::Overlay,
        };
        if entry.overlay && turn.block_id == turn.utterance_id {
            beds.push(entry);
        } else {
            by_block.entry(&turn.block_id).or_default().push(entry);
        }
    }
    if by_block.is_empty() {
        return Ok(vec![]);
    }
    let rate = project.sample_rate;
    let se = read("se")?;
    let mut findings = Vec::new();
    for (block, regions) in by_block {
        for lead in regions.iter().filter(|lead| !lead.overlay) {
            let speaker = lead.speaker;
            let std::ops::Range { start, end } = lead.frames;
            let meters = |ear| -> Result<_, SoundcraftError> {
                Ok([meter(ear, rate)?, meter(ear, rate)?, meter(ear, rate)?])
            };
            let mut ears = [meters(0)?, meters(1)?];
            for first in (start..end).step_by(65536) {
                let last = end.min(first + 65536);
                let mut overlay = vec![0.; (last - first) * 2];
                for turn in regions.iter().chain(&beds) {
                    if !turn.overlay || turn.speaker == speaker {
                        continue;
                    }
                    let a = turn.frames.start.max(first);
                    let b = turn.frames.end.min(last);
                    if a < b {
                        for (sample, add) in overlay[(a - first) * 2..(b - first) * 2]
                            .iter_mut()
                            .zip(sources[turn.speaker].read(a..b)?)
                        {
                            *sample += add;
                        }
                    }
                }
                let voice = sources[speaker].read(first..last)?;
                let se = se.read(first..last)?;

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
                        if main.weighted_energy > lufs_to_energy(-65.)
                            && other.weighted_energy > main.weighted_energy * 10f64.powf(6. / 10.)
                        {
                            findings.push(EarFinding {
                                check: check.into(),
                                speaker: speaker.into(),
                                block_id: block.into(),
                                ear: if ear == 0 { "L" } else { "R" }.into(),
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
    use otohane_audio::output::wav::pcm24_wave_header;

    fn write_pcm24_stereo(path: &Path, frames: usize, amplitude: f64) -> WavReadback {
        let mut wav = pcm24_wave_header(frames as u64, 48_000, 2).unwrap();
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
        let mut project = crate::projection::session::fixture::project(48000);
        for (track, media, id, role) in [
            ("Lead", "mL", "b0002", ClipRole::Lead),
            ("Peer", "mP", "b0003", ClipRole::Peer),
            ("Overlay", "mO", "b0004", ClipRole::Overlay),
        ] {
            project.add_voice(
                track,
                media,
                &dir.path().join(format!("voice_{track}.wav")),
                &dummy,
                0..48000,
                Some((id, role)),
            );
        }
        let masked = measure(&project, dir.path(), &wavs).unwrap();
        assert!(masked.iter().all(|f| f.check == "voice_masks_voice"));
        assert!(masked.iter().any(|f| f.speaker == "Lead"));
        assert!(masked.iter().any(|f| f.speaker == "Peer"));
        assert!(masked
            .iter()
            .all(|f| f.target_pcm == wavs["mix"].pcm_sha256));

        project.regions[2].utterance.as_mut().unwrap().block_id = "b0004".into();
        assert_eq!(measure(&project, dir.path(), &wavs).unwrap(), masked);
        project.regions[2].utterance.as_mut().unwrap().role = ClipRole::Peer;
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
