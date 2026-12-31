use otohane_foundation::config::ProjectConfig;
use std::io;

use otohane_io::work::PreparedTrack;
use otohane_perception::dialogue::performed_sound::{classify_sound, SoundKind};
use otohane_perception::observation::{check_line_reading, dialogue::ctc_labels_supported};
use otohane_plan::interval::SourceRange;
use otohane_plan::observation::{AsrTranscript, Observation};

use super::reading::{clause_spans, clause_text, ctc_reading_kana_count};
use super::{CtcEvidence, LineIdentity, Reason, Row, Status};
use crate::pass::dialogue::RecordedDialogue;
use crate::pass::source_frames;
use crate::util::InvalidResultExt;

const CTC_MIN_KANA_PER_SECOND: f64 = 1.9;
const CTC_READING_PAUSE_ALLOWANCE_SECONDS: f64 = 1.0;
const CTC_MIN_READING_LABELS: usize = 6;

fn ctc_reading_rejection(
    labels: usize,
    matched_seconds: f64,
    kana_count: Option<usize>,
) -> Option<Reason> {
    let Some(count) = kana_count else {
        return Some(Reason::CtcReadingLengthUnavailable);
    };
    if matched_seconds
        > CTC_READING_PAUSE_ALLOWANCE_SECONDS + count as f64 / CTC_MIN_KANA_PER_SECOND
    {
        return Some(Reason::CtcReadingTooLong);
    }
    (labels < CTC_MIN_READING_LABELS).then_some(Reason::CtcReadingTooShort)
}

#[derive(Clone, Copy)]
struct Anchor {
    frames: [i64; 2],
    covered: bool,
}

enum WindowReading {
    Found(CtcEvidence),
    Rejected(Reason, CtcEvidence),
    Inconclusive(CtcEvidence),
    Unmeasured,
    NoMatch(CtcEvidence),
}

impl WindowReading {
    fn precedence(&self) -> u8 {
        match self {
            Self::Found(_) => 0,
            Self::Rejected(..) => 1,
            Self::Inconclusive(_) => 2,
            Self::Unmeasured => 3,
            Self::NoMatch(_) => 4,
        }
    }
}

pub(super) fn check_unbound_readings(
    track: &PreparedTrack,
    transcript: &AsrTranscript,
    local: &RecordedDialogue,
    rows: &mut [Row],
) -> io::Result<()> {
    if local.emissions.ctc_emissions().is_none() {
        return Ok(());
    }
    let anchors: Vec<Vec<Anchor>> = rows
        .iter()
        .map(|row| {
            row.takes
                .iter()
                .filter_map(|take| {
                    Some(Anchor {
                        frames: take.source_frames?,
                        covered: take.status == Status::Covered,
                    })
                })
                .collect()
        })
        .collect();
    for (index, row) in rows.iter_mut().enumerate() {
        if row.reason != Reason::NoUniqueAsrBinding {
            continue;
        }
        let Some(takes) = surrounding_anchors(&anchors, index) else {
            continue;
        };
        let Some(labels) = local.line_labels(&row.line.line_id) else {
            continue;
        };
        let kana_count = ctc_reading_kana_count(
            &row.line.expected_text,
            local.line_words.get(&row.line.line_id).map(Vec::as_slice),
            &track.project,
        );
        let mut selected: Option<WindowReading> = None;
        for &between in takes.array_windows() {
            let [left, right] = between;
            if left.frames[1] == right.frames[0] {
                continue;
            }
            let reading = read_window(
                track, transcript, local, &row.line, &labels, kana_count, between,
            )?;
            if selected
                .as_ref()
                .is_none_or(|selected| reading.precedence() < selected.precedence())
            {
                selected = Some(reading);
            }
            if matches!(selected, Some(WindowReading::Found(_))) {
                break;
            }
        }
        let (status, reason, evidence) = match selected {
            None | Some(WindowReading::Unmeasured) => continue,
            Some(WindowReading::Found(evidence)) => {
                (Status::Uncertain, Reason::CtcReadingFound, evidence)
            }
            Some(WindowReading::Rejected(reason, evidence)) => {
                (Status::Uncertain, reason, evidence)
            }
            Some(WindowReading::Inconclusive(evidence)) => {
                (Status::Uncertain, Reason::AsrWindowInconclusive, evidence)
            }
            Some(WindowReading::NoMatch(evidence)) => {
                (Status::Missing, Reason::AsrUnboundCtcNoMatch, evidence)
            }
        };
        row.status = status;
        row.reason = reason;
        row.ctc = Some(evidence);
    }
    Ok(())
}

fn surrounding_anchors(anchors: &[Vec<Anchor>], index: usize) -> Option<Vec<Anchor>> {
    let (before, after) = anchors.split_at_checked(index)?;
    let left = before.iter().rfind(|takes| !takes.is_empty())?;
    let right = after.iter().skip(1).find(|takes| !takes.is_empty())?;
    if left.iter().map(|take| take.frames[1]).min() > right.iter().map(|take| take.frames[0]).max()
    {
        return None;
    }
    let mut takes: Vec<_> = left.iter().chain(right).copied().collect();
    takes.sort_unstable_by_key(|take| take.frames);
    takes
        .array_windows()
        .all(|[left, right]| left.frames[1] <= right.frames[0])
        .then_some(takes)
}

fn read_window(
    track: &PreparedTrack,
    transcript: &AsrTranscript,
    local: &RecordedDialogue,
    line: &LineIdentity,
    labels: &[&str],
    kana_count: Option<usize>,
    [left, right]: [Anchor; 2],
) -> io::Result<WindowReading> {
    let Ok(window) =
        SourceRange::from_values(transcript.coverage.clock(), left.frames[1], right.frames[0])
    else {
        return Ok(WindowReading::Unmeasured);
    };
    if !transcript.coverage.contains(window).or_invalid()?
        || !ctc_reading_usable(&local.emissions, window, labels)?
    {
        return Ok(WindowReading::Unmeasured);
    }
    let checked = check_line_reading(
        &track.snapshot,
        &local.emissions,
        format!("line-coverage-{}", line.line_id),
        window,
        labels,
    )
    .or_invalid()?;
    if checked.alignment.ctc_alignment().is_none() {
        return Ok(WindowReading::Unmeasured);
    }
    let evidence = CtcEvidence {
        emission_id: local.emissions.id().as_str().to_owned(),
        window_source_frames: source_frames(window),
        matched_source_frames: None,
        rejected_source_frames: None,
        mean_probability: checked.matched.map(|matched| matched.mean_probability),
        supported_tokens: checked.matched.map(|matched| matched.supported_tokens),
        total_tokens: checked.matched.map(|matched| matched.total_tokens),
    };
    let Some(matched) = checked.matched else {
        let conclusive = is_asr_reading(&line.expected_text, &track.project)
            && left.covered
            && right.covered
            && !asr_window_inconclusive(transcript, window, &track.project);
        return Ok(if conclusive {
            WindowReading::NoMatch(evidence)
        } else {
            WindowReading::Inconclusive(evidence)
        });
    };
    let matched_seconds = (matched.range.end().value() - matched.range.start().value()) as f64
        / f64::from(window.clock().rate().hz());
    let frames = Some(source_frames(matched.range));
    Ok(
        match ctc_reading_rejection(labels.len(), matched_seconds, kana_count) {
            Some(reason) => WindowReading::Rejected(
                reason,
                CtcEvidence {
                    rejected_source_frames: frames,
                    ..evidence
                },
            ),
            None => WindowReading::Found(CtcEvidence {
                matched_source_frames: frames,
                ..evidence
            }),
        },
    )
}

pub(super) fn ctc_reading_usable(
    emission: &Observation,
    window: SourceRange,
    labels: &[&str],
) -> io::Result<bool> {
    let Some(emissions) = emission.ctc_emissions() else {
        return Ok(false);
    };
    if !ctc_labels_supported(emission, window, labels).or_invalid()? {
        return Ok(false);
    }
    let start = emissions
        .frames
        .partition_point(|frame| frame.range.end().value() <= window.start().value());
    let end = emissions
        .frames
        .partition_point(|frame| frame.range.start().value() < window.end().value());
    let frames = &emissions.frames[start..end];
    Ok(frames
        .first()
        .is_some_and(|frame| frame.range.start().value() <= window.start().value())
        && frames
            .last()
            .is_some_and(|frame| frame.range.end().value() >= window.end().value())
        && frames
            .windows(2)
            .all(|pair| pair[0].range.end() == pair[1].range.start()))
}

fn is_asr_reading(text: &str, project_config: &ProjectConfig) -> bool {
    clause_spans(text).into_iter().any(|span| {
        !matches!(
            classify_sound(&clause_text(text, span), project_config),
            SoundKind::None | SoundKind::Cough | SoundKind::Swallow
        )
    })
}

fn asr_window_inconclusive(
    transcript: &AsrTranscript,
    window: SourceRange,
    project_config: &ProjectConfig,
) -> bool {
    let overlaps =
        |range: SourceRange| crate::util::overlaps(source_frames(range), source_frames(window));
    transcript
        .segments
        .iter()
        .any(|segment| overlaps(segment.range) && is_asr_reading(&segment.text, project_config))
        || transcript.unaligned.iter().any(|text| {
            window.contains(text.window).unwrap_or(false)
                && is_asr_reading(&text.text, project_config)
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pass::line_coverage::measure;
    use crate::pass::test_support::{spans, DialogueFixture};
    use otohane_plan::observation::AsrPositionEvidence::ProviderVerified;

    #[test]
    fn short_or_long_ctc_readings_are_rejected() {
        assert_eq!(ctc_reading_rejection(10, 2.0, Some(5)), None);
        let five_exact_phones = ["ch", "sh", "ts", "ky", "cl"];
        assert_eq!(
            ctc_reading_rejection(five_exact_phones.len(), 1.0, Some(5)),
            Some(Reason::CtcReadingTooShort)
        );
        let six_exact_phones = ["ch", "sh", "ts", "ky", "cl", "N"];
        assert_eq!(
            ctc_reading_rejection(six_exact_phones.len(), 1.0, Some(5)),
            None
        );
        assert_eq!(
            ctc_reading_rejection(5, 1.0, Some(3)),
            Some(Reason::CtcReadingTooShort)
        );
        assert_eq!(
            ctc_reading_rejection(4, 9.0, Some(2)),
            Some(Reason::CtcReadingTooLong)
        );
        assert_eq!(
            ctc_reading_rejection(10, 1.0, None),
            Some(Reason::CtcReadingLengthUnavailable)
        );
    }

    #[test]
    fn an_unmeasured_window_withholds_the_missing_verdict() {
        let readings = [
            (0, 48_000, "まみむ"),
            (96_000, 144_000, "まみむ"),
            (240_000, 288_000, "めもや"),
        ];
        let mut fixture = DialogueFixture::new(
            288_000,
            &["まみむ", "さしすせそ", "めもや"],
            &readings.map(|(start, end, text)| (start, end, ProviderVerified, text)),
            &readings.map(|(start, end, _)| (start, end)),
            &["-", "a", "s", "*"],
            |_| 0,
            None,
            &[("L1", &[0]), ("L1", &[1]), ("L3", &[2])],
        );
        fixture
            .local
            .line_romanizations
            .insert("L2".into(), "sasasasa".into());
        let mut rows = measure(
            &fixture.track,
            &fixture.asr,
            &fixture.coarse,
            Some(&fixture.local),
            &[],
        )
        .unwrap()
        .rows;
        assert_eq!(
            (rows[1].status, rows[1].reason),
            (Status::Missing, Reason::AsrUnboundCtcNoMatch)
        );
        assert_eq!(
            rows[1].ctc.as_ref().unwrap().window_source_frames,
            [48_000, 96_000]
        );

        let transcript = fixture.asr.asr().unwrap();
        for covered in [
            [(0, 192_000), (240_000, 288_000)],
            [(0, 48_000), (96_000, 288_000)],
        ] {
            let partial = AsrTranscript {
                coverage: spans(transcript.coverage.clock(), &covered),
                ..transcript.clone()
            };
            rows[1].status = Status::Uncertain;
            rows[1].reason = Reason::NoUniqueAsrBinding;
            rows[1].ctc = None;
            check_unbound_readings(&fixture.track, &partial, &fixture.local, &mut rows).unwrap();
            assert_eq!(
                (rows[1].status, rows[1].reason),
                (Status::Uncertain, Reason::NoUniqueAsrBinding)
            );
            assert!(rows[1].ctc.is_none());
        }
    }
}
