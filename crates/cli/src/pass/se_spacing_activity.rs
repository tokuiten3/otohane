use crate::commands::util::InvalidResultExt;
use std::io;

use otohane_dsp::silence::{levels_db, quiet_cutoff_db};
use otohane_io::{envelope_levels::EnvelopeLevels, observations::pause_window_frames};
use otohane_plan::{
    bundle::Channels,
    interval::{DisjointSpans, SourceRange},
    snapshot::AudioIdentity,
    time::Source,
};

use super::{acoustics::LoadedAcoustics, invalid};

/// Two 20 ms envelope windows cover a spike that straddles a window edge.
const MAX_IGNORED_SPIKE_WINDOWS: usize = 2;
/// Five 20 ms windows require a real quiet shoulder on both sides.
const MIN_QUIET_SHOULDER_WINDOWS: usize = 5;

pub(super) struct SpacingActivity {
    pub audible: DisjointSpans<Source>,
}

fn channel_active_cutoff_db(levels: &[f32]) -> Option<f32> {
    let (floor, cutoff) = quiet_cutoff_db(levels)?;
    if floor > -200.0 {
        return Some(cutoff);
    }
    let nz: Vec<f32> = levels.iter().copied().filter(|&db| db > -200.0).collect();
    let (_, nz_cutoff) = quiet_cutoff_db(&nz)?;
    Some(nz_cutoff.min(crate::commands::map::audio::SPLICE_ABSOLUTE_DBFS))
}

pub(super) fn channel_active_from_levels(
    audio: &AudioIdentity,
    extent: SourceRange,
    levels: &EnvelopeLevels,
) -> io::Result<DisjointSpans<Source>> {
    let window_frames = levels.key().window_frames;
    if window_frames != pause_window_frames(audio.clock().rate().hz())? {
        return Err(invalid(
            "spacing envelope window differs from the source clock",
        ));
    }
    let channels = match audio.media().channels() {
        Channels::Mono => 1usize,
        Channels::Stereo => 2usize,
    };
    let key = levels.key();
    if key.channels as usize != channels
        || key.sample_rate != audio.clock().rate().hz()
        || key.frames != audio.media().frames() as u64
        || key.window_frames != window_frames
    {
        return Err(invalid(
            "observation source geometry differs from the snapshot",
        ));
    }
    let mut ranges = Vec::with_capacity(levels.windows().len());
    for index in 0..levels.windows().len() as u64 {
        let start = index
            .checked_mul(u64::from(window_frames))
            .ok_or_else(|| invalid("spacing window offset overflow"))?;
        let end = start
            .checked_add(u64::from(window_frames))
            .map_or(key.frames, |end| end.min(key.frames));
        ranges.push(
            SourceRange::from_values(
                audio.clock(),
                i64::try_from(start).or_invalid()?,
                i64::try_from(end).or_invalid()?,
            )
            .or_invalid()?,
        );
    }
    if ranges.is_empty() {
        return Err(invalid("edit audio contains no windows"));
    }
    let mut active = vec![false; ranges.len()];
    for channel in 0..channels {
        let rms = levels.channel_rms(channel)?;
        if rms.len() != ranges.len() || rms.iter().any(|value| !value.is_finite()) {
            return Err(invalid("non-finite source spacing RMS"));
        }
        let dbfs = levels_db(rms);
        let Some(cutoff) = channel_active_cutoff_db(&dbfs) else {
            continue;
        };
        for (slot, level) in active.iter_mut().zip(dbfs) {
            if level > -200.0 && level >= cutoff {
                *slot = true;
            }
        }
    }
    let spans = ranges
        .into_iter()
        .zip(active)
        .filter(|&(_, is_active)| is_active)
        .filter_map(|(range, _)| range.intersection(extent).transpose())
        .collect::<otohane_plan::Result<_>>()
        .or_invalid()?;
    DisjointSpans::new(audio.clock(), spans).or_invalid()
}

pub(super) fn derive_spacing_activity(
    acoustics: &LoadedAcoustics,
    pause_quiet: &DisjointSpans<Source>,
    channel_active: &DisjointSpans<Source>,
    performance: &DisjointSpans<Source>,
) -> io::Result<SpacingActivity> {
    let legacy = acoustics
        .measured
        .difference(&acoustics.quiet)
        .or_invalid()?;
    let pause_quiet = pause_quiet.intersection(&acoustics.measured).or_invalid()?;
    let channel_active = channel_active
        .intersection(&acoustics.measured)
        .or_invalid()?;
    let base = legacy.union(&channel_active).or_invalid()?;
    let shoulders = acoustics.quiet.intersection(&pause_quiet).or_invalid()?;
    let protected = acoustics.protected.union(performance).or_invalid()?;
    let spikes = isolated_microspikes(&base, &shoulders, &pause_quiet, &protected)?;
    let audible = base.difference(&spikes).or_invalid()?;
    Ok(SpacingActivity { audible })
}

fn isolated_microspikes(
    audible: &DisjointSpans<Source>,
    quiet: &DisjointSpans<Source>,
    pause_quiet: &DisjointSpans<Source>,
    protected: &DisjointSpans<Source>,
) -> io::Result<DisjointSpans<Source>> {
    let clock = audible.clock();
    let window = i64::from(pause_window_frames(clock.rate().hz())?);
    let max_spike = window
        .checked_mul(MAX_IGNORED_SPIKE_WINDOWS as i64)
        .ok_or_else(|| invalid("SE spacing spike window overflows"))?;
    let shoulder = window
        .checked_mul(MIN_QUIET_SHOULDER_WINDOWS as i64)
        .ok_or_else(|| invalid("SE spacing quiet shoulder overflows"))?;
    let mut ignored = Vec::new();
    for spike in audible.spans() {
        if spike.len() > max_spike {
            continue;
        }
        let before = spike
            .start()
            .value()
            .checked_sub(shoulder)
            .and_then(|start| SourceRange::from_values(clock, start, spike.start().value()).ok());
        let after = spike
            .end()
            .value()
            .checked_add(shoulder)
            .and_then(|end| SourceRange::from_values(clock, spike.end().value(), end).ok());
        let shouldered = |range: Option<SourceRange>| {
            range.map_or(Ok(false), |range| quiet.contains(range).or_invalid())
        };
        if pause_quiet.contains(*spike).or_invalid()?
            && !protected.intersects(*spike).or_invalid()?
            && shouldered(before)?
            && shouldered(after)?
        {
            ignored.push(*spike);
        }
    }
    DisjointSpans::new(clock, ignored).or_invalid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_dsp::silence::window_downmix_rms;
    use otohane_io::{
        envelope_levels::read_verified_levels_with_window, observation_cache::ObservationCache,
        observations::pause_quiet_from_levels, snapshot::hash_path,
    };
    use otohane_plan::{
        bundle::{MediaAsset, MediaId},
        snapshot::AudioRole,
        time::{Clock, SampleRate},
    };
    use std::{fs, path::Path};

    const RATE: u32 = 48_000;
    const WINDOW: i64 = 960;

    use crate::pass::test_support::{acoustics, spans};

    fn activity(
        clock: Clock<Source>,
        audible: &[(i64, i64)],
        pause_quiet: &[(i64, i64)],
        protected: &[(i64, i64)],
        performance: &[(i64, i64)],
    ) -> io::Result<DisjointSpans<Source>> {
        let measured = spans(clock, &[(0, 20 * WINDOW)]);
        let quiet = measured.difference(&spans(clock, audible)).unwrap();
        let pause = spans(clock, pause_quiet);
        derive_spacing_activity(
            &acoustics(clock, &[(0, 20 * WINDOW)], &rows(&quiet), protected),
            &pause,
            &DisjointSpans::empty(clock),
            &spans(clock, performance),
        )
        .map(|derived| derived.audible)
    }

    fn rows(value: &DisjointSpans<Source>) -> Vec<(i64, i64)> {
        value
            .spans()
            .iter()
            .map(|range| (range.start().value(), range.end().value()))
            .collect()
    }

    fn write_pcm24(
        path: &Path,
        rate: u32,
        channels: u16,
        frames: usize,
        sample: impl Fn(usize, usize) -> f64,
    ) -> Vec<f32> {
        let mut wav =
            otohane_audio::output::wav::pcm24_wave_header(frames as u64, rate, channels).unwrap();
        let mut samples = Vec::with_capacity(frames * channels as usize);
        for frame in 0..frames {
            for channel in 0..channels as usize {
                let value = (sample(frame, channel) * 8_388_608.0)
                    .round()
                    .clamp(-8_388_608.0, 8_388_607.0) as i32;
                samples.push((f64::from(value) / 8_388_608.0) as f32);
                wav.extend_from_slice(&value.to_le_bytes()[..3]);
            }
        }
        fs::write(path, wav).unwrap();
        samples
    }

    struct WavSpacingResult {
        legacy: DisjointSpans<Source>,
        pause: DisjointSpans<Source>,
        channel_active: DisjointSpans<Source>,
        derived: DisjointSpans<Source>,
    }

    fn wav_spacing_with_samples(
        path: &Path,
        rate: u32,
        channels: u16,
        seconds: usize,
        sample: impl Fn(usize, usize) -> f64,
    ) -> io::Result<WavSpacingResult> {
        let frames = rate as usize * seconds;
        let pcm_samples = write_pcm24(path, rate, channels, frames, sample);
        let sha = hash_path(path).or_invalid()?;
        let source_bytes = fs::read(path).or_invalid()?;
        let sample_rate = SampleRate::new(rate).or_invalid()?;
        let clock = Clock::new(1, sample_rate).or_invalid()?;
        let media = MediaAsset::new(
            MediaId::new("synthetic-source").or_invalid()?,
            sample_rate,
            frames as i64,
            if channels == 1 {
                Channels::Mono
            } else {
                Channels::Stereo
            },
        )
        .or_invalid()?;
        let audio = AudioIdentity::new(AudioRole::Edit, media.clone(), sha, clock).or_invalid()?;
        let window = pause_window_frames(rate)?;
        let levels =
            read_verified_levels_with_window(path, sha, &ObservationCache::disabled(), |_| {
                Ok(window)
            })
            .or_invalid()?;
        let extent = SourceRange::from_values(clock, 0, frames as i64).or_invalid()?;
        let pause = pause_quiet_from_levels(&audio, extent, &levels).or_invalid()?;
        let channel_active = channel_active_from_levels(&audio, extent, &levels).or_invalid()?;
        let measured = spans(clock, &[(0, frames as i64)]);
        let dbfs = levels_db(window_downmix_rms(
            &pcm_samples,
            channels as usize,
            window as usize,
        ));
        let cutoff = quiet_cutoff_db(&dbfs).ok_or_else(|| invalid("empty fixture"))?;
        let legacy = spans(
            clock,
            &dbfs
                .iter()
                .enumerate()
                .filter(|(_, level)| **level > -200.0 && **level >= cutoff.1)
                .map(|(index, _)| {
                    let start = index as i64 * i64::from(window);
                    (start, (start + i64::from(window)).min(frames as i64))
                })
                .collect::<Vec<_>>(),
        );
        let quiet = measured.difference(&legacy).or_invalid()?;
        let derived = derive_spacing_activity(
            &acoustics(clock, &rows(&measured), &rows(&quiet), &[]),
            &pause,
            &channel_active,
            &DisjointSpans::empty(clock),
        )
        .map(|result| result.audible)?;
        if fs::read(path).or_invalid()? != source_bytes {
            return Err(invalid("spacing observation modified audio.edit"));
        }
        Ok(WavSpacingResult {
            legacy,
            pause,
            channel_active,
            derived,
        })
    }

    fn wav_spacing_activity(
        path: &Path,
        rate: u32,
        channels: u16,
        seconds: usize,
        level: impl Fn(usize, usize) -> Option<f64>,
    ) -> io::Result<DisjointSpans<Source>> {
        wav_spacing_with_samples(path, rate, channels, seconds, |frame, channel| {
            let Some(db) = level(frame, channel) else {
                return 0.0;
            };
            let amplitude = 10.0_f64.powf(db / 20.0) * 2.0_f64.sqrt();
            amplitude * (frame as f64 * 0.73 + channel as f64 * 0.19).sin()
        })
        .map(|result| result.derived)
    }

    #[test]
    fn suppresses_only_isolated_unprotected_spikes_with_quiet_shoulders() {
        let clock = Clock::new(1, SampleRate::new(RATE).unwrap()).unwrap();
        let range = |a, b| (a * WINDOW, b * WINDOW);
        let spike = range(5, 6);
        let whole = &[range(0, 20)][..];
        let check = |audible: &[(i64, i64)],
                     pause: &[(i64, i64)],
                     protected: &[(i64, i64)],
                     performance: &[(i64, i64)],
                     expected: &[(i64, i64)]| {
            let result = activity(clock, audible, pause, protected, performance).unwrap();
            assert_eq!(
                rows(&result),
                expected,
                "audible={audible:?}, pause={pause:?}"
            );
        };
        for end in [6, 7] {
            check(&[range(5, end)], whole, &[], &[], &[]);
        }
        for keep in [range(5, 8), range(0, 1), range(19, 20)] {
            check(&[keep], whole, &[], &[], &[keep]);
        }
        for quiet in [[range(0, 5), range(6, 20)], [range(0, 4), range(7, 20)]] {
            check(&[spike], &quiet, &[], &[], &[spike]);
        }
        check(&[spike], whole, &[spike], &[], &[spike]);
        check(&[spike], whole, &[], &[spike], &[spike]);
        check(&[spike], whole, &[(spike.0 + 1, spike.1)], &[], &[spike]);
        let nearby = [range(4, 5), range(6, 7)];
        check(&nearby, whole, &[], &[], &nearby);
    }

    #[test]
    fn digital_zero_has_no_spacing_activity_and_clock_mismatch_is_an_error() {
        let clock = Clock::new(1, SampleRate::new(RATE).unwrap()).unwrap();
        let measured = spans(clock, &[(0, 20 * WINDOW)]);
        let source = acoustics(clock, &rows(&measured), &rows(&measured), &[]);
        let empty = DisjointSpans::empty(clock);
        let derive = |pause, activity| derive_spacing_activity(&source, pause, activity, &empty);
        assert!(derive(&measured, &empty)
            .unwrap()
            .audible
            .spans()
            .is_empty());
        let other = spans(Clock::new(2, clock.rate()).unwrap(), &[(0, 20 * WINDOW)]);
        assert!(derive(&other, &empty).is_err());
        assert!(derive(&measured, &other).is_err());
    }

    #[test]
    fn synthetic_wav_spikes_are_ignored_but_breath_word_tail_and_zero_are_preserved() {
        for (rate, channels) in [(48_000, 2), (44_100, 1)] {
            let temp = tempfile::tempdir().unwrap();
            let path = temp.path().join("edit.wav");
            let derived = wav_spacing_activity(&path, rate, channels, 10, |frame, _| {
                let time = frame as f64 / f64::from(rate);
                if (9.9..10.0).contains(&time) {
                    Some(-200.0)
                } else if (2.0..3.0).contains(&time) || (6.8..8.0).contains(&time) {
                    Some(-40.0)
                } else if (3.0..3.2).contains(&time) {
                    Some(-55.0)
                } else if (6.0..6.8).contains(&time) {
                    Some(-63.0)
                } else if [(3.6..3.62), (4.6..4.62), (5.6..5.62)]
                    .iter()
                    .any(|range| range.contains(&time))
                {
                    Some(-66.0)
                } else {
                    Some(-76.0)
                }
            })
            .unwrap();
            let frame = |time: f64| (time * f64::from(rate)).round() as i64;
            let range =
                |a, b| SourceRange::from_values(derived.clock(), frame(a), frame(b)).unwrap();
            for (start, end) in [(3.6, 3.62), (4.6, 4.62), (5.6, 5.62), (9.9, 10.0)] {
                assert!(
                    !derived.intersects(range(start, end)).unwrap(),
                    "{rate} quiet {start}"
                );
            }
            for (start, end) in [(6., 6.8), (3., 3.2)] {
                assert!(
                    derived.contains(range(start, end)).unwrap(),
                    "{rate} voice {start}"
                );
            }
        }
    }

    #[test]
    fn synthetic_wav_channel_separated_activity_survives_a_cancelling_downmix() {
        let temp = tempfile::tempdir().unwrap();
        for mode in [0, 1, 2] {
            let path = temp.path().join(format!("edit-{mode}.wav"));
            let derived = wav_spacing_activity(&path, 48_000, 2, 3, |frame, channel| {
                if frame < 96_000 {
                    Some(-76.0)
                } else if mode == 0 || channel as i64 == i64::from(mode - 1) {
                    Some(-40.0)
                } else {
                    Some(-200.0)
                }
            })
            .unwrap();
            let signal = SourceRange::from_values(derived.clock(), 96_000, 144_000).unwrap();
            assert!(derived.contains(signal).unwrap(), "mode {mode}");
        }
    }

    #[test]
    fn short_quiet_gap_under_one_hundred_ms_stays_quiet() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("edit.wav");
        let result = wav_spacing_activity(&path, RATE, 2, 3, |frame, _| {
            if (48_000..50_880).contains(&frame) || frame >= 100_000 {
                Some(-76.0)
            } else {
                Some(-35.0)
            }
        })
        .unwrap();
        let gap = SourceRange::from_values(result.clock(), 48_000, 50_880).unwrap();
        assert!(!result.intersects(gap).unwrap());
        let left = SourceRange::from_values(result.clock(), 0, 48_000).unwrap();
        let right = SourceRange::from_values(result.clock(), 50_880, 100_000).unwrap();
        assert!(result.contains(left).unwrap());
        assert!(result.contains(right).unwrap());
    }

    #[test]
    fn digital_zero_heavy_file_keeps_quiet_room_tone_gap_quiet() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("edit.wav");
        let result = wav_spacing_with_samples(&path, RATE, 2, 8, |frame, _| {
            let level = match frame {
                48_000..50_880 => 20.0 / 32_768.0,
                0..100_000 | 144_000..146_400 | 335_040..384_000 => 2_000.0 / 32_768.0,
                _ => 0.0,
            };
            level * ((frame % 48) as f64 / 48.0 * std::f64::consts::TAU).sin()
        })
        .unwrap();
        let clock = result.derived.clock();
        let gap = SourceRange::from_values(clock, 48_000, 50_880).unwrap();
        assert!(!result.pause.contains(gap).unwrap());
        assert!(!result.channel_active.intersects(gap).unwrap());
        let measured = spans(clock, &[(0, 384_000)]);
        let legacy = spans(
            clock,
            &[
                (0, 48_000),
                (50_880, 100_000),
                (144_000, 146_400),
                (335_040, 384_000),
            ],
        );
        let quiet = measured.difference(&legacy).unwrap();
        let derived = derive_spacing_activity(
            &acoustics(clock, &rows(&measured), &rows(&quiet), &[]),
            &result.pause,
            &result.channel_active,
            &DisjointSpans::empty(clock),
        )
        .unwrap()
        .audible;
        assert!(!derived.intersects(gap).unwrap());
        let left = SourceRange::from_values(clock, 0, 48_000).unwrap();
        let right = SourceRange::from_values(clock, 50_880, 100_000).unwrap();
        assert!(derived.contains(left).unwrap());
        assert!(derived.contains(right).unwrap());
    }

    #[test]
    fn phase_cancelled_stereo_signal_survives_downmix_with_room_tone_and_digital_zero() {
        let temp = tempfile::tempdir().unwrap();
        for zero_heavy in [false, true] {
            let path = temp.path().join(format!("cancelled-{zero_heavy}.wav"));
            let result = wav_spacing_with_samples(&path, RATE, 2, 3, |frame, channel| {
                if frame < 96_000 {
                    if zero_heavy && frame < 90_000 {
                        0.0
                    } else {
                        let room = 10.0_f64.powf(-76.0 / 20.0) * 2.0_f64.sqrt();
                        room * (frame as f64 * 0.73 + channel as f64 * 0.19).sin()
                    }
                } else {
                    let amplitude = 10.0_f64.powf(-40.0 / 20.0) * 2.0_f64.sqrt();
                    let polarity = if channel == 0 { 1.0 } else { -1.0 };
                    polarity * amplitude * (frame as f64 * 0.73).sin()
                }
            })
            .unwrap();
            let signal = SourceRange::from_values(result.derived.clock(), 96_000, 144_000).unwrap();
            assert!(!result.legacy.intersects(signal).unwrap());
            assert!(
                result.derived.contains(signal).unwrap(),
                "zero_heavy={zero_heavy}"
            );
        }
    }

    #[test]
    fn spacing_observation_and_activity_do_not_depend_on_processed_audio() {
        let temp = tempfile::tempdir().unwrap();
        let edit = temp.path().join("edit.wav");
        let processed = temp.path().join("processed.wav");
        write_pcm24(&edit, RATE, 2, 96_000, |frame, _| {
            if (48_000..49_920).contains(&frame) {
                10.0_f64.powf(-66.0 / 20.0) * 2.0_f64.sqrt() * (frame as f64 * 0.73).sin()
            } else {
                10.0_f64.powf(-76.0 / 20.0) * 2.0_f64.sqrt() * (frame as f64 * 0.73).sin()
            }
        });
        write_pcm24(&processed, RATE, 2, 96_000, |_, _| 0.5);
        let edit_bytes = fs::read(&edit).unwrap();
        let processed_bytes = fs::read(&processed).unwrap();
        let clock = Clock::new(1, SampleRate::new(RATE).unwrap()).unwrap();
        let snapshots = [None, Some(hash_path(&processed).unwrap())].map(|processed| {
            crate::pass::test_support::snapshot(
                clock,
                96_000,
                hash_path(&edit).unwrap(),
                None,
                processed,
            )
        });
        let measured = spans(clock, &[(0, 96_000)]);
        let legacy = spans(clock, &[(48_000, 49_920)]);
        let quiet = measured.difference(&legacy).unwrap();
        let window = pause_window_frames(RATE).unwrap();
        let mut results = Vec::new();
        for snapshot in &snapshots {
            let audio = snapshot.audio(AudioRole::Edit).unwrap();
            let levels = read_verified_levels_with_window(
                &edit,
                audio.sha256(),
                &ObservationCache::disabled(),
                |_| Ok(window),
            )
            .unwrap();
            let pause =
                pause_quiet_from_levels(audio, snapshot.bundle().extent(), &levels).unwrap();
            let channel_active =
                channel_active_from_levels(audio, snapshot.bundle().extent(), &levels).unwrap();
            let derived = derive_spacing_activity(
                &acoustics(clock, &[(0, 96_000)], &rows(&quiet), &[]),
                &pause,
                &channel_active,
                &DisjointSpans::empty(clock),
            )
            .unwrap();
            assert!(derived.audible.spans().is_empty());
            results.push((pause, channel_active));
        }
        assert_eq!(results[0], results[1]);
        assert_eq!(fs::read(&edit).unwrap(), edit_bytes);
        assert_eq!(fs::read(&processed).unwrap(), processed_bytes);
    }
}
