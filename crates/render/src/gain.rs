use crate::types::invalid;
use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex},
};

use otohane_dsp::loudness::LoudnessMeter;
use otohane_io::{
    audio::{with_verified_audio, with_verified_audio_with_registry},
    snapshot::VerifiedAudioRegistry,
    timeline,
    work::Work,
};
use otohane_plan::{
    bundle::Channels,
    decisions::Id,
    edit::{GainReference, DEFAULT_PEAK_CEILING_DBFS},
    gain_plan::{self, GainOutcome, RetainedVoice, TrackMeasurement},
    interval::SourceRange,
    measurement::{
        FiniteValue, MeasurementResult, MeasurementState, MeasurementTarget, RenderScope,
    },
    observation::MethodIdentity,
    snapshot::{ContentHash, InputSnapshot},
    timeline::TimelineIr,
};
use sha2::{Digest, Sha256};

use crate::{physical_qc::method_identity, voice_lanes};

mod cache;
pub use cache::RetainedGainCache;

#[derive(Debug, Default)]
pub struct RetainedMeasurementCache {
    values: otohane_foundation::single_flight::SingleFlight<
        String,
        (ContentHash, MeasurementState<RetainedVoice>),
    >,
    pending: Mutex<Vec<(cache::Entry, ContentHash, RetainedVoice)>>,
}

impl RetainedMeasurementCache {
    /// Builds call this only after publishing or reusing an artifact, so a
    /// build that stops or is not run leaves nothing in its output directory.
    pub fn persist(&self) {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        for (entry, pcm, value) in pending {
            entry.save(pcm, &value);
        }
    }
}

pub struct RetainedTrack<'a> {
    pub snapshot: &'a InputSnapshot,
    pub ir: &'a TimelineIr,
}

#[derive(Debug)]
pub struct WorkGainEvidence {
    pub outcome: GainOutcome,
    pub measurements: Vec<MeasurementResult<RetainedVoice>>,
}

#[derive(Debug)]
pub struct ReferenceGainOutcome {
    pub outcome: GainOutcome,
    pub measurements: Vec<MeasurementResult<RetainedVoice>>,
    pub reference: Option<GainReference>,
}

pub fn measure_track_gain_with_reference_cached(
    work: &Work,
    track: &RetainedTrack<'_>,
    target_lufs: f64,
    existing_reference: Option<&GainReference>,
    cache: Option<RetainedGainCache<'_>>,
    session: &RetainedMeasurementCache,
    verified: Option<&VerifiedAudioRegistry>,
) -> io::Result<ReferenceGainOutcome> {
    let work_id = Id::parse(work.work_id.clone()).map_err(|error| invalid(format!("{error:?}")))?;
    let track_id = track.snapshot.source_binding().track_id().clone();
    let method = method_identity("retained-voice-gain").map_err(invalid)?;
    let measurement = measure(track, work, &method, cache.as_ref(), session, verified)?;
    let audible = matches!(measurement.state(), MeasurementState::Measured(_));
    let input = TrackMeasurement {
        snapshot: track.snapshot,
        measurement: &measurement,
        audible,
    };
    let (reference, outcome) = match measurement.state() {
        MeasurementState::Measured(value) => {
            let reference = match existing_reference {
                Some(frozen) => *frozen,
                None => gain_plan::freeze_gain_reference(
                    value.integrated_lufs.value(),
                    value.sample_peak_dbfs.value(),
                    target_lufs,
                    DEFAULT_PEAK_CEILING_DBFS,
                )
                .map_err(invalid)?,
            };
            let outcome = gain_plan::plan_with_reference(&work_id, &track_id, &input, &reference)
                .map_err(invalid)?;
            (Some(reference), outcome)
        }
        MeasurementState::Unmeasured { .. } | MeasurementState::NotApplicable { .. } => {
            let probe_ref = existing_reference.copied().unwrap_or(
                GainReference::new(target_lufs, target_lufs, DEFAULT_PEAK_CEILING_DBFS)
                    .map_err(invalid)?,
            );
            let outcome = gain_plan::plan_with_reference(&work_id, &track_id, &input, &probe_ref)
                .map_err(invalid)?;
            (None, outcome)
        }
    };
    Ok(ReferenceGainOutcome {
        outcome,
        measurements: vec![measurement],
        reference,
    })
}

pub fn measure_work_gain_for_work_cached(
    work: &Work,
    tracks: &[RetainedTrack<'_>],
    cache: Option<RetainedGainCache<'_>>,
    session: &RetainedMeasurementCache,
    verified: Option<&VerifiedAudioRegistry>,
) -> io::Result<WorkGainEvidence> {
    let work_id = Id::parse(work.work_id.clone()).map_err(|error| invalid(format!("{error:?}")))?;
    let expected = work
        .tracks
        .iter()
        .map(|track| Id::parse(track.name.clone()).map_err(|error| invalid(format!("{error:?}"))))
        .collect::<io::Result<Vec<_>>>()?;
    let method = method_identity("retained-voice-gain").map_err(invalid)?;
    let measurements = tracks
        .iter()
        .map(|track| measure(track, work, &method, cache.as_ref(), session, verified))
        .collect::<io::Result<Vec<_>>>()?;
    let inputs = tracks
        .iter()
        .zip(&measurements)
        .map(|(track, measurement)| TrackMeasurement {
            snapshot: track.snapshot,
            measurement,
            audible: matches!(measurement.state(), MeasurementState::Measured(_)),
        })
        .collect::<Vec<_>>();
    let outcome = gain_plan::plan(&work_id, &expected, &inputs).map_err(invalid)?;
    Ok(WorkGainEvidence {
        outcome,
        measurements,
    })
}

fn measure(
    track: &RetainedTrack<'_>,
    work: &Work,
    method: &MethodIdentity,
    cache: Option<&RetainedGainCache<'_>>,
    session: &RetainedMeasurementCache,
    verified: Option<&VerifiedAudioRegistry>,
) -> io::Result<MeasurementResult<RetainedVoice>> {
    let snapshot = track.snapshot;
    let ir = track.ir;
    let ir_sha = timeline::encode(snapshot, ir)?.sha256;
    let lanes = voice_lanes::voice_lanes_for_work(snapshot, work).map_err(invalid)?;
    let entry = cache.and_then(|cache| {
        cache::Entry::new(
            cache,
            snapshot.source_binding().track_id().as_str(),
            snapshot.identity(),
            ir_sha,
            method,
            &lanes,
        )
    });
    let memory_hit = entry.as_ref().and_then(|entry| {
        session
            .values
            .get_ready(&entry.key().to_owned())
            .map(|hit| (entry, hit))
    });
    let cached = if let Some((entry, hit)) = memory_hit {
        entry.validate_sources(&lanes, verified)?;
        match hit.as_ref() {
            (pcm, MeasurementState::Measured(value)) => Some((*pcm, value.clone())),
            _ => None,
        }
    } else {
        entry
            .as_ref()
            .map(|entry| entry.load_with_verified(&lanes, verified))
            .transpose()?
            .flatten()
    };
    let (pcm_sha, state) = match cached {
        Some((pcm, value)) => (pcm, MeasurementState::Measured(value)),
        None => {
            let computed = if let Some(entry) = entry.as_ref() {
                session.values.get_or_try_init(entry.key().to_owned(), || {
                    let (pcm, state) = read_retained(snapshot, ir, &lanes, verified)?;
                    if let MeasurementState::Measured(value) = &state {
                        session
                            .pending
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .push((entry.clone(), pcm, value.clone()));
                    }
                    Ok::<_, io::Error>((pcm, state))
                })?
            } else {
                let (pcm, state) = read_retained(snapshot, ir, &lanes, verified)?;
                Arc::new((pcm, state))
            };
            (computed.0, computed.1.clone())
        }
    };
    let target = MeasurementTarget::rendered(snapshot, ir, ir_sha, pcm_sha, RenderScope::Voice)
        .map_err(invalid)?;
    let context = crate::types::required_context(
        "voice.integrated-retained",
        target,
        method.clone(),
        BTreeMap::from([("contract".into(), "CAL-02/CAL-03".into())]),
    )
    .map_err(invalid)?;
    MeasurementResult::new(context, state, vec![]).map_err(invalid)
}

fn read_retained(
    snapshot: &InputSnapshot,
    ir: &TimelineIr,
    lanes: &[voice_lanes::VoiceLane<'_>],
    verified: Option<&VerifiedAudioRegistry>,
) -> io::Result<(ContentHash, MeasurementState<RetainedVoice>)> {
    let ranges: Vec<_> = ir
        .items()
        .iter()
        .filter_map(|item| item.voice().map(|clip| clip.source()))
        .collect();
    let chosen = snapshot.bundle().render_voice().id();
    let mut pcm = Sha256::new();
    pcm.update(b"otohane.retained-voice-pcm.v1\0");
    pcm.update(ir.clock().rate().hz().to_le_bytes());
    let mut integrated = None;
    let mut max_peak: f64 = 0.0;
    for lane in lanes.iter().filter(|lane| !lane.muted) {
        let primary = lane.audio.media().id() == chosen;
        let channels = match lane.audio.media().channels() {
            Channels::Mono => 1,
            Channels::Stereo => 2,
        };
        let weights = [1.0; 2];
        let mut meter = primary
            .then(|| LoudnessMeter::new(&weights[..channels], ir.clock().rate().hz()))
            .transpose()
            .map_err(invalid)?;
        pcm.update(lane.role().as_bytes());
        pcm.update([0, channels as u8]);
        let consume = |reader: &mut otohane_io::audio::AudioReader| {
            let info = reader.info();
            if info.frames as i64 != lane.audio.media().frames()
                || info.sample_rate != ir.clock().rate().hz()
                || info.channels as usize != channels
            {
                return Err(invalid(
                    "retained voice source geometry differs from the snapshot",
                ));
            }
            consume_ranges(&ranges, channels, reader, |chunk| {
                for sample in chunk {
                    max_peak = max_peak.max(sample.abs());
                }
                crate::physical_qc::update_f64_samples(&mut pcm, chunk);
                if let Some(meter) = &mut meter {
                    meter.consume(chunk).map_err(invalid)?;
                }
                Ok(())
            })
        };
        if let Some(registry) = verified {
            with_verified_audio_with_registry(&lane.path, lane.audio.sha256(), registry, consume)?;
        } else {
            with_verified_audio(&lane.path, lane.audio.sha256(), consume)?;
        }
        if let Some(meter) = meter {
            integrated = meter.finish().map_err(invalid)?.integrated_lufs;
        }
    }
    let pcm_sha = ContentHash::parse_hex(&format!("{:x}", pcm.finalize())).map_err(invalid)?;
    let state = match integrated {
        Some(lufs) if max_peak > 0.0 => MeasurementState::Measured(RetainedVoice {
            integrated_lufs: FiniteValue::new(lufs).map_err(invalid)?,
            sample_peak_dbfs: FiniteValue::new(20.0 * max_peak.log10()).map_err(invalid)?,
        }),
        _ => MeasurementState::Unmeasured {
            reason: "retained render voice is muted or has no audible complete loudness block"
                .into(),
        },
    };
    Ok((pcm_sha, state))
}

fn consume_ranges(
    ranges: &[SourceRange],
    channels: usize,
    reader: &mut otohane_io::audio::AudioReader,
    mut consume: impl FnMut(&[f64]) -> io::Result<()>,
) -> io::Result<()> {
    const BLOCK_FRAMES: usize = 16_384;
    let mut samples = vec![0.0; BLOCK_FRAMES * channels];
    for range in ranges {
        reader.seek_frame(range.start().value() as u64)?;
        let mut remaining = range.len() as u64;
        while remaining > 0 {
            let frames = remaining.min(BLOCK_FRAMES as u64) as usize;
            let chunk = &mut samples[..frames * channels];
            if reader.read_frames(chunk)? != frames {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "short retained voice read",
                ));
            }
            consume(chunk)?;
            remaining -= frames as u64;
        }
    }
    Ok(())
}
