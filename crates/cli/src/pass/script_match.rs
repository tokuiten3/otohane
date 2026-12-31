use crate::util::{invalid, InvalidResultExt};
use std::{collections::BTreeMap, io};

use otohane_io::{
    analysis::AnalysisArtifact,
    script::{LineKind, Script},
    work::PreparedTrack,
};
use otohane_plan::{edit_v3::ReadyEditLedgerV3, interval::SourceRange};
use otohane_render::{
    cutcheck::script::{
        CloudScriptMatch, RecordedScriptMatch, ScriptMatchEvidence, ScriptMatchInputs,
    },
    TakeBaseline,
};

use super::{edit::dialogue_lines, VoicePassOptions};
use crate::commands::map::v3_dialogue_positions;

pub enum ScriptMatchSource<'a> {
    Recorded(&'a RecordedScriptMatch),
    Live(CloudScriptMatch),
}

impl ScriptMatchSource<'_> {
    pub(crate) fn input_sha256(&self) -> io::Result<String> {
        let hash = match self {
            Self::Recorded(recorded) => recorded.sha256(),
            Self::Live(runtime) => super::digest(&serde_json::to_vec(&runtime.provider)?)?,
        };
        Ok(hash.to_hex())
    }
}

pub(super) fn script_match_takes(
    options: &VoicePassOptions<'_>,
    track: &PreparedTrack,
    ready: &ReadyEditLedgerV3,
    analysis: &AnalysisArtifact,
) -> io::Result<BTreeMap<usize, TakeBaseline>> {
    if options.script_match.is_none() {
        return Ok(BTreeMap::new());
    }
    let positions = v3_dialogue_positions(
        &track.script,
        track.snapshot.source_binding(),
        &analysis.input,
        &analysis.dialogue_positions,
        analysis.source_asr.as_deref().unwrap_or_default(),
        &track.project,
    )?;
    take_baselines(&track.script, ready, &positions)
}

pub(super) fn script_match_inputs<'a>(
    options: &'a VoicePassOptions<'_>,
    script: &'a Script,
    takes: &'a BTreeMap<usize, TakeBaseline>,
    analysis: &'a AnalysisArtifact,
) -> Option<ScriptMatchInputs<'a>> {
    let evidence = match options.script_match.as_ref()? {
        ScriptMatchSource::Recorded(recorded) => ScriptMatchEvidence::Recorded(recorded),
        ScriptMatchSource::Live(runtime) => ScriptMatchEvidence::Cloud(runtime, None),
    };
    Some(ScriptMatchInputs {
        script,
        evidence,
        takes,
        source: analysis.source_asr.as_deref(),
    })
}

fn take_baselines(
    script: &Script,
    ready: &ReadyEditLedgerV3,
    dialogue_positions: &BTreeMap<String, Vec<SourceRange>>,
) -> io::Result<BTreeMap<usize, TakeBaseline>> {
    let mut baselines = BTreeMap::new();
    let mut lines = BTreeMap::new();
    for line in &script.lines {
        if matches!(line.kind, LineKind::Dialogue(_)) {
            lines.entry(line.id.as_str()).or_insert(line);
        }
    }
    for (dialogue, answer, adopted) in dialogue_lines(ready.ledger()) {
        let line = *lines.get(dialogue.as_str()).ok_or_else(|| {
            invalid(format!(
                "adopted take has no script line: {}",
                dialogue.as_str()
            ))
        })?;
        let mut overlap = Vec::new();
        if let Some(readings) = dialogue_positions.get(dialogue.as_str()) {
            for &reading in readings {
                overlap.extend(adopted.intersection(reading).or_invalid()?);
            }
        }
        if overlap.is_empty() {
            continue;
        }
        let spans = overlap
            .into_iter()
            .map(|range| {
                let hz = f64::from(range.clock().rate().hz());
                [
                    range.start().value() as f64 / hz,
                    range.end().value() as f64 / hz,
                ]
            })
            .collect();
        baselines.insert(
            line.line_number,
            TakeBaseline {
                answer_id: answer.as_str().into(),
                spans,
            },
        );
    }
    Ok(baselines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::edit_v3::decode_edit_v3;
    use otohane_render::{
        postreview::cut_defects::line_match_with_takes, NormalizedTranscript, ScriptLine,
    };
    use serde_json::json;

    #[test]
    fn v3_takes_outside_verified_readings_leave_cal14_full_source_baseline() {
        let text = "あいうえおかきくけこ";
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("script.txt");
        std::fs::write(&path, text).unwrap();
        let script = Script::load(&path).unwrap();
        let line_id = &script.lines[0].id;
        let sha = "ab".repeat(32);
        let ledger = decode_edit_v3(&json!({
            "schema":"otohane.edit.v3", "work_id":"test", "track_id":"Tr1",
            "source":{"source_id":"voice","sha256":sha,"clock_id":7,"sample_rate":48000,"frame_count":2_496_000},
            "boundaries":[
                {"id":"head","frame":0,"origin":"source_edge"},
                {"id":"breath","frame":2_400_000,"origin":"candidate_edge"},
                {"id":"tail","frame":2_496_000,"origin":"source_edge"},
            ],
            "segments":[
                {"id":"drop","kind":"drop","start":"head","end":"breath","reason":"noise"},
                {"id":"use-breath","kind":"use","start":"breath","end":"tail","lines":[line_id]},
            ]
        }).to_string()).unwrap();
        let clock = ledger.binding().clock();
        let reading = |start, end| SourceRange::from_values(clock, start, end).unwrap();
        let ready = ReadyEditLedgerV3::try_from(ledger).unwrap();
        let edit = &ready;
        let takes = take_baselines(
            &script,
            edit,
            &[(line_id.clone(), vec![reading(480_000, 528_000)])]
                .into_iter()
                .collect(),
        )
        .unwrap();
        assert!(takes.is_empty());
        let transcript = |text: &str, start| NormalizedTranscript {
            text: text.into(),
            times: (0..text.chars().count())
                .map(|i| start + i as f64 * 0.1)
                .collect(),
        };
        let lines = [ScriptLine {
            line: 1,
            text: text.into(),
            kana: text.into(),
        }];
        let (findings, _) = line_match_with_takes(
            &lines,
            &transcript("はあ", 0.0),
            &transcript(text, 10.0),
            &takes,
        )
        .unwrap();
        assert_eq!(findings.len(), 1);
        let partial = [(line_id.clone(), vec![reading(2_376_000, 2_448_000)])]
            .into_iter()
            .collect();
        assert_eq!(
            take_baselines(&script, edit, &partial).unwrap()[&1].spans,
            [[50.0, 51.0]]
        );
    }
}
