use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use otohane_io::{script::Script, work::Work};
use otohane_plan::edit_v4::VoiceLedger;
use serde_json::{json, Value};

use super::{invalid, map, util::ArgCursor};

pub(super) const HELP: &str = "\
otohane propose <work> --track ID --analysis DIR [--map [SPEAKER=]PATH ...] [--cache drop-facts.json]
  [--lane-draft --speaker ID] --out FILE [--json]

propose は台詞全体を読み切った最後のテイクを採用候補とし、先行テイクを replaced_by 付き retake にして、
隣接する同じ操作を連続区間へ統合した編集案を新しいファイルへ書きます。既存の --out は上書きしません。
最後の読みが不完全、台本順に合わない、または冒頭に孤立する台詞は採用せず unadopted_lines に理由を出します。
--cache は受領記録と原音から同じ事実を導き直せた区間だけを使い、他の区間と統合しません。
証明できない記録（attested・受領記録なし・別の音声）は、記録がないものとして扱います。
audio: の作品は otohane.edit.v3 を出力します。voices: の作品は全話者を otohane.edit.v4 へまとめ、
未採用の台詞が残る間は出力しません。話者ごとの途中案は --lane-draft --speaker ID で書き出します
（otohane.edit.v3 の話者別下書きで、check・build へ直接渡す台帳ではありません）。";

#[derive(Default)]
struct Args {
    track: Option<String>,
    speaker: Option<String>,
    lane_draft: bool,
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
        match flag {
            "--json" => continue,
            "--lane-draft" => {
                args.lane_draft = true;
                continue;
            }
            _ => {}
        }
        let mut value = || cursor.value().ok_or_else(|| invalid(HELP));
        match flag {
            "--track" => set(&mut args.track, flag, value()?.to_owned())?,
            "--speaker" => set(&mut args.speaker, flag, value()?.to_owned())?,
            "--analysis" => set(&mut args.analysis, flag, value()?.into())?,
            "--cache" => set(&mut args.cache, flag, value()?.into())?,
            "--out" => set(&mut args.out, flag, value()?.into())?,
            "--map" => {
                let raw = value()?;
                let (speaker, path) = match raw.split_once('=') {
                    Some((speaker, path)) if !speaker.contains(['/', '\\', ':', '.']) => {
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

/// Creates `out` in one step; whatever already holds that name, even since the start, is kept.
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

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let work_dir = cursor.value().ok_or_else(|| invalid(HELP))?;
    let args = parse(&mut cursor)?;
    let track_name = args.track.ok_or_else(|| invalid(HELP))?;
    let analysis = args.analysis.ok_or_else(|| invalid(HELP))?;
    let out = args.out.ok_or_else(|| invalid(HELP))?;
    let work = Work::load(Path::new(work_dir))?;
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == track_name)
        .ok_or_else(|| invalid(format!("unknown track {track_name}")))?;
    let has_voices = !track.voices.is_empty();
    if args.lane_draft != args.speaker.is_some() || (args.lane_draft && !has_voices) {
        return Err(invalid(
            "--lane-draft と --speaker は voices: の話者別下書きを書くときに一緒に指定します",
        ));
    }
    let lanes = if has_voices {
        track.lanes()
    } else {
        vec![track.clone()]
    };
    let lanes: Vec<_> = lanes
        .into_iter()
        .filter(|lane| args.speaker.is_none() || lane.speaker == args.speaker)
        .collect();
    if lanes.is_empty() {
        return Err(invalid("--speaker が voices: にありません"));
    }
    if let Some(unknown) = args.maps.keys().find(|key| match key {
        Some(name) => !lanes.iter().any(|lane| lane.speaker.as_ref() == Some(name)),
        None => lanes.len() != 1,
    }) {
        return Err(invalid(format!(
            "--map の話者を特定できません: {}",
            unknown.as_deref().unwrap_or("SPEAKER=PATH で指定します")
        )));
    }

    let mut proposals = Vec::with_capacity(lanes.len());
    for lane in &lanes {
        let map_path = args
            .maps
            .get(&lane.speaker)
            .or_else(|| args.maps.get(&None));
        proposals.push(map::propose_lane(
            &work,
            lane,
            &analysis,
            map_path.map(PathBuf::as_path),
            args.cache.as_deref(),
        )?);
    }

    let single = !has_voices || args.lane_draft;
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
    } else {
        let incomplete: Vec<_> = summaries
            .iter()
            .zip(&proposals)
            .filter(|(_, proposal)| proposal.unadopted > 0)
            .map(|(summary, _)| {
                json!({"speaker": summary["speaker"], "unadopted_lines": summary["unadopted_lines"]})
                    .to_string()
            })
            .collect();
        if !incomplete.is_empty() {
            return Err(invalid(format!(
                "未採用の台詞があるため otohane.edit.v4 を出力しません。--lane-draft --speaker ID で話者別下書きを書き出してください: {}",
                incomplete.join(" ")
            )));
        }
        let slots = Script::load(&track.script)?.voice_slots()?;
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
        "speaker": args.speaker,
        "out": out,
        "output": match (has_voices, args.lane_draft) {
            (false, _) => "edit_v3",
            (true, true) => "lane_draft",
            (true, false) => "edit_v4",
        },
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

    #[test]
    fn publishing_never_replaces_whatever_holds_the_name() {
        let root = tempfile::tempdir().unwrap();
        let out = root.path().join("edit.json");
        publish_new(&out, b"first").unwrap();
        for next in [&b"second"[..], b"first"] {
            let error = publish_new(&out, next).unwrap_err();
            assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
            assert!(error.to_string().contains("--out"));
        }
        assert_eq!(fs::read(&out).unwrap(), b"first");

        #[cfg(unix)]
        {
            let (missing, link) = (root.path().join("missing.json"), root.path().join("link"));
            #[expect(clippy::disallowed_methods, reason = "検査対象の symlink を作る")]
            std::os::unix::fs::symlink(&missing, &link).unwrap();
            publish_new(&link, b"new").unwrap_err();
            assert!(!missing.exists());
            assert_eq!(fs::read_link(&link).unwrap(), missing);
        }
    }
}
