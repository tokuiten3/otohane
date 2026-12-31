use crate::{
    measurement::required_context,
    physical_qc::{finding, method_identity},
};
use otohane_plan::{
    decisions::Severity,
    interval::SourceRange,
    measurement::{MeasurementResult, MeasurementState, MeasurementTarget},
    observation::CtcEmissions,
    snapshot::ContentHash,
    Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const ID: &str = "voice.cutcheck.source-ctc-boundary";

#[derive(Debug, Serialize, Deserialize)]
pub struct Peak {
    start: i64,
    end: i64,
    phone: String,
}

const MAX_TAIL_FRAMES: i64 = 2;

fn covers(ctc: &CtcEmissions, extent: SourceRange) -> bool {
    let (Some(first), Some(last)) = (ctc.frames.first(), ctc.frames.last()) else {
        return false;
    };
    let width = first.range.end().value() - first.range.start().value();
    first.range.start() == extent.start()
        && extent.end().value() - last.range.end().value() < MAX_TAIL_FRAMES * width
        && ctc
            .frames
            .windows(2)
            .all(|pair| pair[0].range.end() == pair[1].range.start())
}

pub fn peaks(ctc: &CtcEmissions, extent: SourceRange) -> Option<Vec<Peak>> {
    if !covers(ctc, extent) {
        return None;
    }
    let mut peaks: Vec<Peak> = vec![];
    for frame in &ctc.frames {
        let Some((i, &log_p)) = frame
            .log_probs
            .iter()
            .enumerate()
            .max_by(|a, b| a.1.total_cmp(b.1))
        else {
            continue;
        };
        let phone = &ctc.labels[i];
        if i == ctc.blank_index
            || matches!(phone.as_str(), "*" | "pau" | "sil")
            || log_p < -std::f64::consts::LN_2
        {
            continue;
        }
        let start = frame.range.start().value();
        let end = frame.range.end().value();
        if let Some(last) = peaks
            .last_mut()
            .filter(|p| p.end == start && p.phone == *phone)
        {
            last.end = end;
        } else {
            peaks.push(Peak {
                start,
                end,
                phone: phone.clone(),
            });
        }
    }
    Some(peaks)
}

fn crossing(peaks: &[Peak], frame: i64) -> Option<&Peak> {
    peaks
        .get(peaks.partition_point(|p| p.end <= frame))
        .filter(|p| p.start < frame)
}

pub fn measure(
    target: &MeasurementTarget,
    analysis: ContentHash,
    extent: SourceRange,
    clips: impl IntoIterator<Item = Option<SourceRange>>,
    peaks: Option<&[Peak]>,
) -> Result<MeasurementResult<Value>> {
    let context = required_context(
        ID,
        target.clone(),
        method_identity("source-ctc-boundary")?,
        [("analysis_sha256".into(), analysis.to_hex())].into(),
    )?;
    let mut edges = vec![];
    let mut findings = vec![];
    let mut cuts = std::collections::BTreeSet::new();
    let mut previous = None;
    for clip in clips.into_iter().chain([None]) {
        let start = clip.map(|r| r.start().value());
        if previous != start {
            cuts.extend(previous);
            cuts.extend(start);
        }
        previous = clip.map(|r| r.end().value());
    }
    for frame in cuts
        .into_iter()
        .filter(|&x| extent.start().value() < x && x < extent.end().value())
    {
        let Some(peaks) = peaks else {
            return MeasurementResult::new(
                context,
                MeasurementState::Unmeasured {
                    reason: "source CTC peaks unavailable; re-analyze with phoneme CTC".into(),
                },
                vec![],
            );
        };
        let peak = crossing(peaks, frame);
        if let Some(p) = peak {
            findings.push(finding(
                &context,
                &format!("frame-{frame}"),
                Severity::Review,
                format!(
                    "source edge {frame} cuts {} peak [{}, {})",
                    p.phone, p.start, p.end
                ),
            )?);
        }
        edges.push(json!({"source_frame":frame,"crossing":peak}));
    }
    MeasurementResult::new(
        context,
        MeasurementState::Measured(json!({"edges":edges})),
        findings,
    )
}

#[cfg(test)]
mod tests;
