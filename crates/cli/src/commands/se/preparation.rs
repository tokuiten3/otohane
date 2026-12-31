use super::{
    expand_track_path, extract_work_se_info, machine_home_candidate, resolve_labels,
    InvalidResultExt, LineKind, LoadedSeLibrary, MachineConfig, Script, SE_LABELS_SCHEMA_VERSION,
};
use crate::commands::audio::{options, required, Clip};
use crate::util::invalid;
use otohane_io::{
    filesystem::{open_source, publish_directory},
    script::CueMode,
    se::{label, Labels},
    snapshot::hash_path,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let [op, input, rest @ ..] = args else {
        return Err(invalid(super::HELP));
    };
    if op == "import" {
        let opts = options(rest, &["--label", "--out"])?;
        return import(
            Path::new(input),
            required(&opts, "--label")?,
            Path::new(required(&opts, "--out")?),
        );
    }
    let opts = options(rest, &["--machine-home"])?;
    let info = extract_work_se_info(Path::new(input), true)?;
    let mut paths = info.se_libraries;
    if paths.is_empty() {
        let home =
            machine_home_candidate(opts.get("--machine-home").map(Path::new)).or_invalid()?;
        if let Some(cfg) = MachineConfig::load_from_home(&home).or_invalid()? {
            paths.extend(cfg.try_resolve_se_library(&home).or_invalid()?);
        }
    }
    let libs = paths
        .iter()
        .map(|p| LoadedSeLibrary::load_for_work(p))
        .collect::<io::Result<Vec<_>>>()?;
    let labels = info
        .se_labels
        .map(|p| Labels::load_with_libraries(&p, &info.root, &libs))
        .transpose()?;
    let mut cues = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for track in &info.tracks {
        let template = track
            .script
            .as_deref()
            .or(info.script_template.as_deref())
            .ok_or_else(|| invalid("台本がありません"))?;
        let script = Script::load_with_cast(
            &info.root.join(expand_track_path(template, &track.id)?),
            (!info.cast.is_empty()).then_some(&info.cast),
        )?;
        for (line, mode, id) in script.se_cues() {
            if *mode == CueMode::Stop {
                continue;
            }
            let LineKind::Se { label: name, .. } = &line.kind else {
                continue;
            };
            let name = label(name);
            let placement = script.events.get(&line.id);
            let bound = labels.as_ref().and_then(|l| l.bindings.get(&name));
            if bound.is_none() {
                names.insert(name.clone());
            }
            cues.push(json!({"track":track.id,"line":line.line_number,"cue_id":id,"label":name,"mode":if *mode==CueMode::Start{"continuous"}else{"one_shot"},
                "script_at":placement.map(|p|&p.at),"edited_time_s":null,"pan":placement.and_then(|p|p.pan),
                "default_length_s":bound.and_then(|b|b.default_length_s.as_ref()).map(|s|s.as_str()),"state":if bound.is_some(){"bound"}else{"unresolved"}}));
        }
    }
    let report = resolve_labels(&names.into_iter().collect::<Vec<_>>(), &libs)?;
    for cue in &mut cues {
        let name = cue["label"]
            .as_str()
            .ok_or_else(|| invalid("SE名がありません"))?;
        if report.labels.contains_key(name) {
            let unheard = report.unheard.iter().any(|u| u.label == name);
            cue["state"] = json!(if unheard {
                "library_candidate_unheard"
            } else {
                "library_candidate"
            });
        }
    }
    Ok(
        json!({"schema":"otohane.se-brief.v1","cues":cues,"candidates":report.labels,"unheard":report.unheard,"unresolved":report.unresolved}),
    )
}

fn import(input: &Path, name: &str, out: &Path) -> io::Result<Value> {
    let name = label(name);
    if name.is_empty() {
        return Err(invalid("SE名が必要です"));
    }
    let hash = hash_path(input)?;
    let draft =
        json!({"schema":SE_LABELS_SCHEMA_VERSION,"labels":{(name.clone()):{"path":"take.wav"}}});
    publish_directory(out, |dir| {
        let wav = dir.join("take.wav");
        io::copy(&mut open_source(input)?, &mut fs::File::create_new(&wav)?)?;
        if hash_path(&wav)? != hash {
            return Err(invalid("コピー中に素材が変更されました"));
        }
        Clip::open(&wav)?;
        let path = dir.join("se_labels.import.yaml");
        fs::write(&path, otohane_io::yaml::format_yaml(&draft)?)?;
        Labels::load_in_work(&path, dir, &[])?;
        Ok(())
    })?;
    Ok(
        json!({"schema":"otohane.se-import.v1","label":name,"wav":out.join("take.wav"),"sha256":hash.to_hex(),"draft":out.join("se_labels.import.yaml"),"path_base":out,"adopted":false,"requires_rebuild_on_adoption":true,"requires_audition":true}),
    )
}
