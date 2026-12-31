use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::{script::Script, work::Work};
use otohane_plan::edit_v4::VoiceLedger;
use serde_json::{json, Value};

use super::cli_args::ArgCursor;
use super::{
    cli_args::{extract_json_flag, validate_identifier},
    map,
};
use crate::pass::destinations::{speaker_map_manifest, WorkPaths};
use crate::util::invalid;

pub(super) const HELP: &str = "\
otohane propose <work> --track ID [--analysis DIR] [--map [SPEAKER=]PATH ...] [--cache drop-facts.json]
  [--out FILE] [--json]

propose は台詞全体を読み切った最後のテイクを採用候補とし、先行テイクを replaced_by 付き retake にして、
隣接する同じ操作を連続区間へ統合した編集案を新しいファイルへ書きます。既存の --out は上書きしません。
最後の読みが不完全、台本順に合わない、または冒頭に孤立する台詞は採用せず unadopted_lines に理由を出します。
--cache は受領記録と原音から同じ事実を導き直せた区間だけを使い、他の区間と統合しません。
証明できない記録（attested・受領記録なし・別の音声）は、記録がないものとして扱います。
--analysis 省略時は <output>/tracks/<track>/analysis、--out 省略時は <output>/tracks/<track>/edit.proposed.json を使います。
audio: の作品は otohane.edit.v3 を出力します。voices: の作品で --map DIR（話者接頭辞なしのディレクトリ）を渡すと
<DIR>/<speaker>/map.json を全話者分自動探索し、未採用の台詞が残る場合も未採用箇所を unreviewed 区間として残した
統合 otohane.edit.v4 を出力します。";

#[derive(Default)]
struct Args {
    track: Option<String>,
    analysis: Option<PathBuf>,
    maps: BTreeMap<Option<String>, PathBuf>,
    cache: Option<PathBuf>,
    out: Option<PathBuf>,
}

fn set<T>(slot: &mut Option<T>, flag: &str, value: T) -> io::Result<()> {
    if slot.replace(value).is_some() {
        return Err(invalid(format!("duplicate {flag}")));
    }
    Ok(())
}

fn parse(cursor: &mut ArgCursor<'_>) -> io::Result<Args> {
    let mut args = Args::default();
    while let Some(flag) = cursor.next() {
        if flag == "--json" {
            continue;
        }
        let mut value = || cursor.value().ok_or_else(|| invalid(HELP));
        match flag {
            "--track" => set(&mut args.track, flag, value()?.to_owned())?,
            "--analysis" => set(&mut args.analysis, flag, value()?.into())?,
            "--cache" => set(&mut args.cache, flag, value()?.into())?,
            "--out" => set(&mut args.out, flag, value()?.into())?,
            "--map" => {
                let raw = value()?;
                let (speaker, path) = match raw.split_once('=') {
                    Some((speaker, path)) if validate_identifier(speaker).is_ok() => {
                        if path.is_empty() {
                            return Err(invalid("--map requires a path"));
                        }
                        (Some(speaker.to_owned()), path)
                    }
                    _ => (None, raw),
                };
                if args.maps.insert(speaker, path.into()).is_some() {
                    return Err(invalid("duplicate --map"));
                }
            }
            other => return Err(invalid(format!("unsupported argument {other}\n{HELP}"))),
        }
    }
    Ok(args)
}

fn resolve_lane_maps(
    lanes: &[otohane_io::work::Track],
    has_voices: bool,
    maps: &BTreeMap<Option<String>, PathBuf>,
) -> io::Result<Vec<Option<PathBuf>>> {
    for key in maps.keys().flatten() {
        if !lanes
            .iter()
            .any(|lane| lane.speaker.as_deref() == Some(key.as_str()))
        {
            return Err(invalid(format!("--map の話者を特定できません: {key}")));
        }
    }
    let unprefixed = maps.get(&None);
    if !has_voices {
        return Ok(vec![unprefixed.cloned()]);
    }
    if let Some(base) = unprefixed {
        if !base.is_dir() && lanes.len() != 1 {
            return Err(invalid(
                "--map の話者を特定できません: SPEAKER=PATH または話者別ディレクトリを指定します",
            ));
        }
    }
    let mut resolved = Vec::with_capacity(lanes.len());
    for lane in lanes {
        let speaker = lane
            .speaker
            .as_deref()
            .ok_or_else(|| invalid("voices: の話者がありません"))?;
        if let Some(explicit) = maps.get(&Some(speaker.to_owned())) {
            resolved.push(Some(explicit.clone()));
            continue;
        }
        let Some(base) = unprefixed else {
            resolved.push(None);
            continue;
        };
        if base.is_dir() {
            let candidate = speaker_map_manifest(base, speaker)?;
            if candidate.is_file() {
                resolved.push(Some(candidate));
            } else if lanes.len() == 1 && base.join("map.json").is_file() {
                resolved.push(Some(base.join("map.json")));
            } else {
                return Err(invalid(format!(
                    "--map ディレクトリに話者 {speaker} の map.json が見つかりません: {}",
                    candidate.display()
                )));
            }
        } else {
            resolved.push(Some(base.clone()));
        }
    }
    Ok(resolved)
}

fn encode_partial_v4(
    work_id: &str,
    track_id: &str,
    lanes: &[otohane_io::work::Track],
    proposals: &[map::LaneProposal],
) -> io::Result<Vec<u8>> {
    let mut voices = serde_json::Map::new();
    for (lane, proposal) in lanes.iter().zip(proposals) {
        let speaker = lane
            .speaker
            .as_deref()
            .ok_or_else(|| invalid("voices: の話者がありません"))?;
        let edit_text = otohane_io::edit_v3::encode_edit_v3(&proposal.ledger)?;
        otohane_io::edit_v3::decode_edit_v3(&edit_text)?;
        let edit: Value = serde_json::from_str(&edit_text).map_err(invalid)?;
        let allocations: Vec<Value> = proposal
            .allocations
            .iter()
            .map(|a| {
                json!({
                    "segment": a.segment.as_str(),
                    "utterance_id": a.utterance_id.as_str(),
                    "src_start": a.source.start().value(),
                    "src_end": a.source.end().value(),
                })
            })
            .collect();
        voices.insert(
            speaker.to_owned(),
            json!({
                "edit": edit,
                "allocations": allocations,
            }),
        );
    }
    serde_json::to_vec_pretty(&json!({
        "schema": otohane_plan::edit_v4::SCHEMA,
        "work_id": work_id,
        "track": track_id,
        "voices": voices,
    }))
    .map_err(invalid)
}

fn publish_new(out: &Path, encoded: &[u8]) -> io::Result<()> {
    otohane_persistence::create_immutable_bytes(out, encoded, Default::default())
        .map(drop)
        .map_err(|error| match io::Error::from(error) {
            error if error.kind() == io::ErrorKind::AlreadyExists => io::Error::new(
                error.kind(),
                format!(
                    "--out が既に存在します。SE の位置や手編集を失わないため、別名へ出力してください: {}",
                    out.display()
                ),
            ),
            error => error,
        })
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    let (_, rest) = extract_json_flag(args)?;
    let mut cursor = ArgCursor::new(&rest);
    let work_dir = cursor.value().ok_or_else(|| invalid(HELP))?;
    let args = parse(&mut cursor)?;
    let track_name = args.track.ok_or_else(|| invalid(HELP))?;
    let work = Work::load(Path::new(work_dir))?;
    let paths = WorkPaths::from_work(&work)?;
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == track_name)
        .ok_or_else(|| invalid(format!("unknown track {track_name}")))?;
    let analysis = paths.resolve_analysis_dir(&track.name, args.analysis.as_deref());
    let out = paths.resolve_proposed_edit(&track.name, args.out.as_deref());
    let has_voices = !track.voices.is_empty();
    let lanes = if has_voices {
        track.lanes()
    } else {
        vec![track.clone()]
    };
    let lane_maps = resolve_lane_maps(&lanes, has_voices, &args.maps)?;

    let mut proposals = Vec::with_capacity(lanes.len());
    for (lane, map_path) in lanes.iter().zip(&lane_maps) {
        proposals.push(map::propose_lane(
            &work,
            lane,
            &analysis,
            map_path.as_deref(),
            args.cache.as_deref(),
        )?);
    }

    let single = !has_voices;
    let has_unadopted = proposals.iter().any(|proposal| proposal.unadopted > 0);
    let summaries: Vec<Value> = lanes
        .iter()
        .zip(&proposals)
        .map(|(lane, proposal)| {
            let mut summary = proposal.summary.clone();
            summary["speaker"] = json!(lane.speaker);
            summary
        })
        .collect();
    let encoded = if single {
        let [proposal] = proposals.as_slice() else {
            return Err(invalid("編集案は一つの音声に対応しなければなりません"));
        };
        let encoded = otohane_io::edit_v3::encode_edit_v3(&proposal.ledger)?;
        otohane_io::edit_v3::decode_edit_v3(&encoded)?;
        encoded.into_bytes()
    } else if has_unadopted {
        encode_partial_v4(&work.work_id, &track.name, &lanes, &proposals)?
    } else {
        let cast = (!work.cast.is_empty()).then_some(&work.cast);
        let slots = Script::load_with_cast(&track.script, cast)?.voice_slots()?;
        let mut voices = BTreeMap::new();
        for (lane, proposal) in lanes.iter().zip(proposals) {
            let speaker = lane
                .speaker
                .clone()
                .ok_or_else(|| invalid("voices: の話者がありません"))?;
            let ledger = VoiceLedger::new(
                proposal.ledger,
                proposal.allocations,
                slots
                    .get(&speaker)
                    .ok_or_else(|| invalid(format!("台本に話者がありません: {speaker}")))?,
                BTreeMap::new(),
                BTreeMap::new(),
            )
            .map_err(invalid)?;
            voices.insert(speaker, ledger);
        }
        let encoded = otohane_io::edit_v4::encode(&voices)?;
        otohane_io::edit_v4::decode(&encoded, &slots)?;
        encoded
    };
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    publish_new(&out, &encoded)?;

    let mut report = json!({
        "schema": "otohane.propose.v1",
        "work_id": work.work_id,
        "track_id": track.name,
        "speaker": Value::Null,
        "out": out,
        "has_unadopted": has_unadopted,
        "output": if has_voices { "edit_v4" } else { "edit_v3" },
    });
    match (single, summaries.as_slice()) {
        (true, [summary]) => {
            for (key, value) in summary.as_object().into_iter().flatten() {
                report[key] = value.clone();
            }
        }
        _ => report["voices"] = json!(summaries),
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commands::arguments::MapArguments;
    use crate::commands::map::tests::multi_speaker_fixture;

    #[test]
    fn propose_auto_discovers_speaker_map_dir_and_uses_work_paths_defaults() {
        let fixture = multi_speaker_fixture(
            &[([48_000, 96_000], "はじめのことばです")],
            &[([48_000, 96_000], "つぎのことばです")],
        )
        .expect("multi_speaker_fixture");
        let maps_dir = fixture.root.path().join("maps");
        map::run(MapArguments {
            speaker: None,
            work: fixture.root.path().to_path_buf(),
            track: "Tr1".into(),
            analysis: fixture.analysis_dir.clone(),
            out: maps_dir.clone(),
        })
        .expect("batch map");

        let report = run(&[
            fixture.root.path().display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--map".into(),
            maps_dir.display().to_string(),
        ])
        .expect("propose with map dir");
        assert_eq!(report["output"], json!("edit_v4"));
        assert_eq!(report["has_unadopted"], json!(false));

        let expected_out = fixture
            .root
            .path()
            .join("build")
            .join("tracks")
            .join("Tr1")
            .join("edit.proposed.json");
        assert!(expected_out.is_file());
        let written: Value =
            serde_json::from_slice(&fs::read(&expected_out).expect("read proposed"))
                .expect("parse proposed");
        assert_eq!(written["schema"], json!("otohane.edit.v4"));
        for speaker in ["a", "b"] {
            assert_eq!(
                written["voices"][speaker]["allocations"]
                    .as_array()
                    .map(Vec::len),
                Some(1)
            );
        }

        let single_file = maps_dir.join("a").join("map.json");
        let alt_out = fixture.root.path().join("ambiguous.json");
        assert!(run(&[
            fixture.root.path().display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--map".into(),
            single_file.display().to_string(),
            "--out".into(),
            alt_out.display().to_string(),
        ])
        .is_err());
    }

    #[test]
    fn propose_writes_integrated_v4_with_unreviewed_segments_when_unadopted_lines_remain() {
        let fixture = multi_speaker_fixture(
            &[([48_000, 96_000], "はじめのことばです")],
            &[([48_000, 96_000], "つぎのこ")],
        )
        .expect("multi_speaker_fixture");
        let out = fixture.root.path().join("edit.proposed.json");
        let report = run(&[
            fixture.root.path().display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--analysis".into(),
            fixture.analysis_dir.display().to_string(),
            "--out".into(),
            out.display().to_string(),
        ])
        .expect("propose with unadopted");
        assert_eq!(report["output"], json!("edit_v4"));
        assert_eq!(report["has_unadopted"], json!(true));
        let voices = report["voices"].as_array().expect("voices summary");
        let speaker_b = voices
            .iter()
            .find(|row| row["speaker"] == json!("b"))
            .expect("speaker b summary");
        assert_eq!(
            speaker_b["unadopted_lines"].as_array().map(Vec::len),
            Some(1)
        );
        assert!(speaker_b["unreviewed_segments"].as_u64().unwrap_or(0) >= 1);

        let written: Value =
            serde_json::from_slice(&fs::read(&out).expect("read proposed")).expect("parse");
        assert_eq!(written["schema"], json!("otohane.edit.v4"));
        assert_eq!(
            written["voices"]["a"]["allocations"]
                .as_array()
                .map(Vec::len),
            Some(1)
        );
        assert_eq!(
            written["voices"]["b"]["allocations"]
                .as_array()
                .map(Vec::len),
            Some(0)
        );
        let b_segments = written["voices"]["b"]["edit"]["segments"]
            .as_array()
            .expect("speaker b segments");
        assert!(b_segments
            .iter()
            .any(|seg| seg["kind"] == json!("unreviewed")));
    }

    #[test]
    fn publishing_never_replaces_whatever_holds_the_name() {
        let root = tempfile::tempdir().expect("tempdir");
        let out = root.path().join("edit.json");
        publish_new(&out, b"first").expect("publish first");
        for next in [&b"second"[..], b"first"] {
            let error = publish_new(&out, next).expect_err("expected AlreadyExists");
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert!(error.to_string().contains("--out"));
        }
        assert_eq!(fs::read(&out).expect("read first"), b"first");

        #[cfg(unix)]
        {
            let (missing, link) = (root.path().join("missing.json"), root.path().join("link"));
            #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
            std::os::unix::fs::symlink(&missing, &link).expect("create symlink");
            assert!(publish_new(&link, b"new").is_err());
            assert!(!missing.exists());
            assert_eq!(fs::read_link(&link).expect("read_link"), missing);
        }
    }

    #[test]
    fn parse_allows_dotted_speaker_ids_in_map_and_json_anywhere() {
        let words: Vec<String> = [
            "--track",
            "Tr1",
            "--map",
            "va.1=/tmp/va1/map.json",
            "--map",
            "./dir/map.json",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        let mut cursor = ArgCursor::new(&words);
        let parsed = parse(&mut cursor).expect("parse dotted speaker");
        assert_eq!(
            parsed.maps.get(&Some("va.1".to_owned())),
            Some(&PathBuf::from("/tmp/va1/map.json"))
        );
        assert_eq!(
            parsed.maps.get(&None),
            Some(&PathBuf::from("./dir/map.json"))
        );

        let empty_path: Vec<String> = ["--track", "Tr1", "--map", "va.1="]
            .into_iter()
            .map(str::to_owned)
            .collect();
        let mut cursor = ArgCursor::new(&empty_path);
        assert!(parse(&mut cursor).is_err());

        // Leading --json before <work> works end-to-end.
        let fixture = multi_speaker_fixture(
            &[([48_000, 96_000], "はじめのことばです")],
            &[([48_000, 96_000], "つぎのことばです")],
        )
        .expect("multi_speaker_fixture");
        let report = run(&[
            "--json".into(),
            fixture.root.path().display().to_string(),
            "--track".into(),
            "Tr1".into(),
        ])
        .expect("propose with leading --json");
        assert_eq!(report["output"], json!("edit_v4"));
    }

    #[test]
    fn propose_supports_multi_speaker_u2m_txt_script_end_to_end() {
        let (root, _) = map::regression_tests::u2m_multi_speaker_fixture().expect("u2m fixture");
        let report = run(&[
            root.path().display().to_string(),
            "--track".into(),
            "Tr1".into(),
        ])
        .expect("propose u2m txt");
        assert_eq!(report["output"], json!("edit_v4"));
        assert_eq!(report["has_unadopted"], json!(false));
    }
}
