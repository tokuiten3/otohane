use super::{
    assertions::JsonFields,
    cli::{os_args, recording_command},
    files::{file_sha, read_json, write_json},
};
use otohane_cli::pass::edit::CheckedEdit;
use otohane_plan::decisions::Id;
use otohane_plan::discovery::{CandidateInput, DiscoveryGroupKindInput};
use otohane_plan::edit_v3::{
    BoundaryCatalog, BoundaryOrigin, BoundaryPoint, DropReasonV3, EditLedgerV3, ReadyEditLedgerV3,
    SeAnchorRole, SeAnchorV3, SegmentKindV3, SegmentV3, VoicePlanInput,
};
use otohane_plan::interval::DisjointSpans;
use otohane_plan::se::GainDb;
use otohane_plan::time::{Clock, Source};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::fs;
use std::path::Path;

pub(crate) fn voice_plan(clock: Clock<Source>) -> VoicePlanInput {
    VoicePlanInput {
        program_clock: Clock::new(8, clock.rate()).unwrap(),
        clean: DisjointSpans::empty(clock),
        split_points: vec![],
        gain: GainDb::unity(),
        seam_requests: vec![],
    }
}

pub(crate) fn gap_drops(
    archive: &otohane_io::analysis::AnalysisArtifact,
    reason: DropReasonV3,
) -> Vec<(i64, i64, DropReasonV3)> {
    archive
        .input
        .candidate_groups
        .iter()
        .filter_map(|question| match &question.kind {
            DiscoveryGroupKindInput::SpanGroup { candidate_ids, .. } => Some(candidate_ids),
            _ => None,
        })
        .flatten()
        .filter(|id| !id.contains("audible"))
        .map(|id| {
            let (start, end) = archive
                .input
                .candidates
                .iter()
                .find_map(|candidate| match candidate {
                    CandidateInput {
                        id: candidate_id,
                        start,
                        end,
                    } if candidate_id == id => Some((*start, *end)),
                    _ => None,
                })
                .unwrap();
            (start, end, reason)
        })
        .collect()
}

pub(crate) fn voice_edit(
    archive: &otohane_io::analysis::AnalysisArtifact,
    drops: &[(i64, i64, DropReasonV3)],
    anchors: &[(&str, i64, SeAnchorRole)],
) -> ReadyEditLedgerV3 {
    let binding = &archive.input.binding;
    let frame_count = binding.frame_count();
    let boundary = |frame| Id::parse(format!("b-{frame}")).unwrap();
    let mut edges = std::collections::BTreeSet::from([0, frame_count]);
    for &(start, end, _) in drops {
        edges.extend([start, end]);
    }
    let segment_edges: Vec<_> = edges.iter().copied().collect();
    edges.extend(anchors.iter().map(|(_, frame, _)| *frame));
    let catalog = BoundaryCatalog::new(
        binding,
        edges
            .into_iter()
            .map(|frame| BoundaryPoint {
                id: boundary(frame),
                frame: binding.clock().at(frame).unwrap(),
                origin: if frame == 0 || frame == frame_count {
                    BoundaryOrigin::SourceEdge
                } else {
                    BoundaryOrigin::CandidateEdge
                },
            })
            .collect(),
    )
    .unwrap();
    let segments = segment_edges
        .windows(2)
        .map(|pair| {
            let [start, end] = [pair[0], pair[1]];
            let kind = if let Some(&(_, _, reason)) =
                drops.iter().find(|&&(lo, hi, _)| lo <= start && end <= hi)
            {
                SegmentKindV3::Drop {
                    reason,
                    content: None,
                    heard: None,
                    replaced_by: None,
                    in_place: false,
                    lines: vec![],
                    performance_lines: vec![],
                    note: None,
                }
            } else {
                SegmentKindV3::Use {
                    order: None,
                    attenuation_db: None,
                    lines: vec![],
                    performance_lines: vec![],
                    note: None,
                }
            };
            SegmentV3 {
                id: Id::parse(format!("s-{start}")).unwrap(),
                start: boundary(start),
                end: boundary(end),
                kind,
            }
        })
        .collect();
    let anchors = anchors
        .iter()
        .map(|&(key, frame, role)| SeAnchorV3 {
            source: None,
            pan: None,
            se_key: Id::parse(key.into()).unwrap(),
            boundary_id: boundary(frame),
            role,
        })
        .collect();
    let ledger = EditLedgerV3::new(
        binding.clone(),
        archive.input.marker.clone(),
        catalog,
        segments,
        anchors,
    )
    .unwrap();
    ReadyEditLedgerV3::try_from(ledger).unwrap()
}

pub(crate) fn load_edit(path: &Path) -> ReadyEditLedgerV3 {
    ReadyEditLedgerV3::try_from(
        otohane_io::edit_v3::decode_edit_v3(&fs::read_to_string(path).unwrap()).unwrap(),
    )
    .unwrap()
}

pub(crate) fn checked_edit(path: &Path) -> CheckedEdit {
    CheckedEdit {
        ready: Some(load_edit(path)),
        reasons: vec![],
        performance_attributions: BTreeMap::new(),
        questions: vec![],
        drop_energy: None,
    }
}

pub(crate) fn keep_edit(map_dir: &Path, map: &serde_json::Value) -> serde_json::Value {
    let mut draft: serde_json::Value =
        serde_json::from_slice(&fs::read(map_dir.join("edit.draft.json")).unwrap()).unwrap();
    let mut edges = map["boundaries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|point| point["origin"] == "source_edge");
    let start = &edges.next().unwrap()["id"];
    let end = &edges.next().unwrap()["id"];
    draft["segments"] = json!([{
        "id": "whole", "kind": "use", "start": start, "end": end,
        "lines": map["dialogue_lines"], "performance_lines": map["performance_lines"],
    }]);
    draft
}

pub(crate) fn candidate_boundary(map: &serde_json::Value, frame: i64) -> serde_json::Value {
    map["boundaries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|point| point["frame"] == frame && point["origin"] == "candidate_edge")
        .unwrap_or_else(|| panic!("missing candidate boundary at {frame}"))["id"]
        .clone()
}

pub(crate) trait LedgerMutator {
    fn segment(&mut self, index: usize, patch: Value) -> &mut Self;
    fn mint(&mut self, frame: i64) -> Value;
}

impl LedgerMutator for Value {
    fn segment(&mut self, index: usize, patch: Value) -> &mut Self {
        let fields = self["segments"][index].fields_mut();
        for (key, value) in patch.as_object().unwrap() {
            if value.is_null() {
                fields.remove(key);
            } else {
                fields.insert(key.clone(), value.clone());
            }
        }
        self
    }
    fn mint(&mut self, frame: i64) -> Value {
        let id = format!("mint:{}:{frame}", self["source"]["sha256"].text());
        self["boundaries"]
            .rows_mut()
            .push(json!({"id":id, "frame":frame,"origin":"minted"}));
        json!(id)
    }
}

pub(crate) fn source_edge(map: &Value, frame: i64) -> Value {
    map["boundaries"]
        .rows()
        .iter()
        .find(|p| p["frame"] == frame && p["origin"] == "source_edge")
        .unwrap()["id"]
        .clone()
}

pub(crate) fn covering_clip(map: &Value, start: i64, end: i64) -> Value {
    ["short_clips", "chapters"]
        .into_iter()
        .flat_map(|kind| map[kind].as_array().unwrap())
        .find(|clip| {
            clip["range"][0].as_i64().unwrap() <= start && end <= clip["range"][1].as_i64().unwrap()
        })
        .unwrap_or_else(|| panic!("no clip covers {start}..{end}"))["id"]
        .clone()
}

pub(crate) fn drop_verdicts<'a>(pack_dir: &Path, class: impl Fn(&Value) -> &'a str) -> Value {
    let path = pack_dir.join("pack.json");
    let pack = read_json(&path);
    let verdicts: Vec<_> = pack["items"]
        .rows()
        .iter()
        .map(|item| {
            json!({
                "item_id":item["item_id"],"segment_id":item["segment_id"],
                "source_range":item["source_range"],"clip_wav_sha256":item["clip_wav_sha256"],
                "class":class(item),
            })
        })
        .collect();
    json!({"pack_sha256":file_sha(&path),"verdicts":verdicts})
}

pub(crate) fn owner_confirm_drops(
    root: &Path,
    track: &str,
    speaker: Option<&str>,
    edit: &Path,
    facts: &Path,
) {
    let run = |args: &[&OsStr]| {
        let out = recording_command(Path::new(env!("CARGO_BIN_EXE_otohane")), root)
            .current_dir(root)
            .env("HOME", root)
            .env("OTOHANE_HOME", root.join(".otohane"))
            .args(args)
            .arg("--json")
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    };
    let scratch = tempfile::tempdir().unwrap();
    let (pack, answers) = (
        scratch.path().join("pack"),
        scratch.path().join("verdicts.json"),
    );
    let mut args =
        os_args!["pack", "drop", ".", "--track", track, "--edit", edit, "--out", pack].to_vec();
    if let Some(speaker) = &speaker {
        args.extend(["--speaker".as_ref(), OsStr::new(*speaker)]);
    }
    run(&args);
    let document = read_json(edit);
    let ledger = speaker.map_or(&document, |speaker| &document["voices"][speaker]["edit"]);
    let verdicts = drop_verdicts(&pack, |item| {
        ledger["segments"].row("id", &item["segment_id"])["content"]
            .as_str()
            .unwrap_or("noise")
    });
    write_json(&answers, &verdicts);
    if facts.exists() {
        fs::remove_file(facts).unwrap();
    }
    let receipts = facts.with_extension("receipts");
    if receipts.exists() {
        fs::remove_dir_all(&receipts).unwrap();
    }
    run(&os_args![
        "attest",
        "--pack",
        pack,
        "--verdicts",
        answers,
        "--owner-confirm",
        "--out",
        facts
    ]);
}
