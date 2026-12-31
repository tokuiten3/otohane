use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    path::{Path, PathBuf},
    thread,
};

use serde::Serialize;

use super::{
    merge_ranges,
    rollout::{read_rollout, HeardAudio, Rejection, Rollout, RolloutAudio, SourceMedia, Window},
    waveform::{compare, decode_chunk, WaveformMatch},
};

const DURATION_TOLERANCE_SEC: f64 = 0.25;
const LABEL_TOLERANCE_NS: i64 = 1_000_000;
const TAIL_TOLERANCE_NS: i64 = 5_000_000;

#[derive(Clone, Debug)]
pub(super) struct MediaSpec {
    pub id: String,
    pub wav: PathBuf,
    pub wav_sha256: String,
    pub names: Vec<String>,
    pub duration_seconds: f64,
    pub mp4_duration_seconds: Option<f64>,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct MediaCoverage {
    pub media_id: String,
    pub duration_seconds: f64,
    pub coverage_ratio: f64,
    pub chunks_verified: usize,
    pub missing_intervals: Vec<[f64; 2]>,
}

impl MediaCoverage {
    pub(super) fn complete(&self) -> bool {
        self.chunks_verified > 0 && self.missing_intervals.is_empty()
    }
}

#[derive(Debug, Serialize)]
pub(super) struct LogReport {
    pub log_sha256: String,
    #[serde(skip)]
    first_event: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub models: BTreeSet<String>,
    pub compaction_count: usize,
    pub rate_limited_calls: usize,
    pub failed_calls: usize,
    pub undelivered_views: usize,
    pub delivered_chunks: usize,
    pub verified_chunks: usize,
    pub silent_chunks: usize,
    pub rejected_chunks: Vec<Rejection>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ncc_min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ncc_median: Option<f64>,
    pub max_abs_lag_seconds: f64,
    pub waveform_basis: &'static str,
    pub media: Vec<MediaCoverage>,
    #[serde(skip)]
    pub final_answer: Option<String>,
}

impl LogReport {
    pub(super) fn listener_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.session_id
            .iter()
            .map(|id| format!("session:{id}"))
            .chain(self.first_event.iter().map(|hash| format!("event:{hash}")))
            .chain([format!("log:{}", self.log_sha256)])
    }
    pub(super) fn replay_keys(&self) -> impl Iterator<Item = String> + '_ {
        self.listener_keys()
            .filter(|key| self.first_event.is_some() || key.starts_with("log:"))
    }
    pub(super) fn problems(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.compaction_count > 0 {
            out.push(format!("compaction_detected({})", self.compaction_count));
        }
        if self.models.len() != 1 {
            out.push(format!("model_identity({})", self.models.len()));
        }
        if self.verified_chunks == 0 {
            out.push("no_verified_audio".into());
        }
        if let Some(first) = self.rejected_chunks.first() {
            out.push(format!(
                "rejected_chunks({}: {} {})",
                self.rejected_chunks.len(),
                first.reason,
                first.detail
            ));
        }
        out
    }

    pub(super) fn covers(&self, media_id: &str) -> bool {
        self.media
            .iter()
            .any(|media| media.media_id == media_id && media.complete())
    }
}

fn match_media<'a>(media: &'a [MediaSpec], source: &SourceMedia) -> Option<&'a MediaSpec> {
    let timed: Vec<_> = media
        .iter()
        .filter(|item| {
            [
                Some(item.duration_seconds),
                Some(item.duration_seconds.ceil()),
                item.mp4_duration_seconds,
            ]
            .into_iter()
            .flatten()
            .any(|known| (known - source.duration_seconds).abs() <= DURATION_TOLERANCE_SEC)
        })
        .collect();
    let name = source.path.as_deref().map(|path| {
        path.rsplit(['/', '\\'])
            .next()
            .unwrap_or_default()
            .to_owned()
    });
    let named: Vec<_> = timed
        .iter()
        .copied()
        .filter(|item| name.as_ref().is_some_and(|name| item.names.contains(name)))
        .collect();
    match (named.as_slice(), timed.as_slice()) {
        ([one], _) | ([], [one]) => Some(one),
        _ => None,
    }
}

fn ns(seconds: f64) -> i64 {
    (seconds * 1e9).round() as i64
}

fn coverage(media: &MediaSpec, heard: &[(f64, f64)]) -> MediaCoverage {
    let total = ns(media.duration_seconds);
    let merged = merge_ranges(
        heard
            .iter()
            .map(|&(start, end)| [ns(start), ns(end).min(total)])
            .collect(),
    );
    let mut cursor = 0;
    let mut missing = Vec::new();
    for [start, end] in merged {
        if start - cursor > LABEL_TOLERANCE_NS {
            missing.push((cursor, start));
        }
        cursor = end;
    }
    if total - cursor > TAIL_TOLERANCE_NS {
        missing.push((cursor, total));
    }
    let lost: i64 = missing.iter().map(|(start, end)| end - start).sum();
    MediaCoverage {
        media_id: media.id.clone(),
        duration_seconds: media.duration_seconds,
        coverage_ratio: (total - lost) as f64 / total.max(1) as f64,
        chunks_verified: heard.len(),
        missing_intervals: missing
            .into_iter()
            .map(|(start, end)| [start as f64 / 1e9, end as f64 / 1e9])
            .collect(),
    }
}

struct Verified {
    media_id: String,
    range: (f64, f64),
}

#[derive(Default)]
struct Verification {
    verified: Vec<Verified>,
    rejected: Vec<Rejection>,
    scores: Vec<f64>,
    silent_chunks: usize,
    max_abs_lag_seconds: f64,
}

fn verify_chunk(
    sources: &BTreeMap<String, SourceMedia>,
    media: &[MediaSpec],
    chunk: &HeardAudio,
    min_ncc: f64,
) -> io::Result<Result<(Verified, WaveformMatch), Rejection>> {
    let window = format!("[{}, {}]", chunk.start_seconds, chunk.end_seconds);
    let Some(target) = sources
        .get(&chunk.source_ref)
        .and_then(|source| match_media(media, source))
    else {
        return Ok(Err(Rejection::new("unverified_source", None, window)));
    };
    let reject = |reason: &'static str, detail: String| {
        Ok(Err(Rejection::new(reason, Some(&target.id), detail)))
    };
    let decoded = match decode_chunk(&chunk.wav) {
        Ok(decoded) => decoded,
        Err(error) => return reject("invalid_wav", format!("{window} {error}")),
    };
    let duration = decoded.samples.len() as f64 / f64::from(decoded.sample_rate);
    if (chunk.end_seconds - chunk.start_seconds - duration).abs() > 0.01 {
        return reject(
            "duration_mismatch",
            format!("{window} lasts {duration:.3}s"),
        );
    }
    Ok(
        compare(&target.wav, chunk.start_seconds, &decoded, min_ncc)?
            .map(|wave| {
                (
                    Verified {
                        media_id: target.id.clone(),
                        range: (chunk.start_seconds, chunk.start_seconds + duration),
                    },
                    wave,
                )
            })
            .map_err(|detail| {
                Rejection::new(
                    "waveform_mismatch",
                    Some(&target.id),
                    format!("{window} {detail}"),
                )
            }),
    )
}

pub(super) fn verify_log(path: &Path, media: &[MediaSpec], min_ncc: f64) -> io::Result<LogReport> {
    let Rollout { log, audio } = read_rollout(path)?;
    let (mut check, first_event, delivered_chunks, waveform_basis) = match audio {
        RolloutAudio::Delivered {
            sources,
            heard,
            rejections,
        } => (
            verify_delivered(&sources, &heard, rejections, media, min_ncc)?,
            None,
            heard.len(),
            "mono_downmix",
        ),
        RolloutAudio::Hashed {
            first_event,
            windows,
        } => (
            verify_hashed(&windows, media),
            Some(first_event),
            windows.len(),
            "media_sha256_prefix128",
        ),
    };
    check.scores.sort_by(f64::total_cmp);
    let Verification {
        verified,
        rejected,
        scores,
        silent_chunks,
        max_abs_lag_seconds,
    } = check;
    let media = media
        .iter()
        .map(|item| {
            let heard: Vec<_> = verified
                .iter()
                .filter(|chunk| chunk.media_id == item.id)
                .map(|chunk| chunk.range)
                .collect();
            coverage(item, &heard)
        })
        .collect();
    Ok(LogReport {
        log_sha256: log.sha256,
        first_event,
        session_id: log.session_id,
        models: log.models,
        compaction_count: log.compactions,
        rate_limited_calls: log.rate_limited_calls,
        failed_calls: log.failed_calls,
        undelivered_views: log.undelivered_views,
        delivered_chunks,
        verified_chunks: verified.len(),
        silent_chunks,
        rejected_chunks: rejected,
        ncc_min: scores.first().copied(),
        ncc_median: scores.get(scores.len() / 2).copied(),
        max_abs_lag_seconds,
        waveform_basis,
        media,
        final_answer: log.final_answer,
    })
}

fn verify_delivered(
    sources: &BTreeMap<String, SourceMedia>,
    heard: &[HeardAudio],
    rejected: Vec<Rejection>,
    media: &[MediaSpec],
    min_ncc: f64,
) -> io::Result<Verification> {
    let workers = thread::available_parallelism().map_or(1, |n| n.get().min(8));
    let size = heard.len().div_ceil(workers).max(1);
    let checked: Vec<_> = thread::scope(|scope| {
        let tasks: Vec<_> = heard
            .chunks(size)
            .map(|part| {
                scope.spawn(move || {
                    part.iter()
                        .map(|chunk| verify_chunk(sources, media, chunk, min_ncc))
                        .collect::<io::Result<Vec<_>>>()
                })
            })
            .collect();
        tasks
            .into_iter()
            .map(|task| {
                task.join()
                    .unwrap_or_else(|_| Err(io::Error::other("waveform worker failed")))
            })
            .collect::<io::Result<Vec<_>>>()
    })?
    .into_iter()
    .flatten()
    .collect();

    let mut check = Verification {
        rejected,
        ..Default::default()
    };
    for result in checked {
        match result {
            Ok((chunk, wave)) => {
                check.verified.push(chunk);
                if let Some(score) = wave.ncc {
                    check.scores.push(score);
                } else {
                    check.silent_chunks += 1;
                }
                check.max_abs_lag_seconds = check.max_abs_lag_seconds.max(wave.lag_seconds.abs());
            }
            Err(error) => check.rejected.push(error),
        }
    }
    Ok(check)
}

fn verify_hashed(windows: &[Window], media: &[MediaSpec]) -> Verification {
    let mut check = Verification::default();
    for window in windows {
        let mut matches = media
            .iter()
            .filter(|m| m.wav_sha256.starts_with(&window.prefix));
        let (Some(target), None) = (matches.next(), matches.next()) else {
            check.rejected.push(Rejection::new(
                "media_hash_mismatch",
                None,
                "expected one pack WAV",
            ));
            continue;
        };
        if (target.duration_seconds * 1000.0 - window.total as f64).abs() > 1.0 + 1e-8 {
            check.rejected.push(Rejection::new(
                "duration_mismatch",
                Some(&target.id),
                "TOTAL differs from pack WAV",
            ));
            continue;
        }
        check.verified.push(Verified {
            media_id: target.id.clone(),
            range: (window.start as f64 / 1000., window.end as f64 / 1000.),
        });
    }

    check
}
