use super::{
    extract_work_se_info, machine_home_candidate, resolve_labels, InvalidResultExt,
    LoadedSeLibrary, MachineConfig, SE_LABELS_SCHEMA_VERSION,
};
use crate::commands::{
    audio::Clip,
    cli_args::{options, required},
};
use crate::util::invalid;
use otohane_io::{
    filesystem::{open_source, publish_directory},
    script::{CueMode, EventAnchor},
    se::{label, Labels},
    snapshot::hash_path,
};
use serde_json::{json, Value};
use std::{fs, io, path::Path};

#[derive(serde::Serialize)]
struct BriefCue {
    track: String,
    line: usize,
    cue_id: String,
    label: String,
    mode: &'static str,
    script_at: Option<EventAnchor>,
    edited_time_s: Option<f64>,
    pan: Option<f64>,
    default_length_s: Option<String>,
    state: CueState,
}

#[derive(serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum CueState {
    Bound,
    Unresolved,
    LibraryCandidate,
    LibraryCandidateUnheard,
}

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
    let mut info = extract_work_se_info(Path::new(input), true)?;
    if info.se_libraries.is_empty() {
        let home =
            machine_home_candidate(opts.get("--machine-home").map(Path::new)).or_invalid()?;
        if let Some(cfg) = MachineConfig::load_from_home(&home).or_invalid()? {
            info.se_libraries
                .extend(cfg.se_library_path(&home).or_invalid()?);
        }
    }
    let libs = LoadedSeLibrary::load_all(&info.se_libraries)?;
    let labels = info
        .se_labels
        .as_deref()
        .map(|p| Labels::load_with_libraries(p, &info.root, &libs))
        .transpose()?;
    let mut cues = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for track in &info.tracks {
        let script = info
            .track_script(track)?
            .ok_or_else(|| invalid("台本がありません"))?;
        for cue in script.se_cues() {
            if *cue.mode == CueMode::Stop {
                continue;
            }
            let name = label(cue.label);
            let placement = script.events.get(&cue.line.id);
            let bound = labels.as_ref().and_then(|l| l.bindings.get(&name));
            if bound.is_none() {
                names.insert(name.clone());
            }
            cues.push(BriefCue {
                track: track.id.clone(),
                line: cue.line.line_number,
                cue_id: cue.key,
                label: name,
                mode: if *cue.mode == CueMode::Start {
                    "continuous"
                } else {
                    "one_shot"
                },
                script_at: placement.map(|p| p.at.clone()),
                edited_time_s: None,
                pan: placement.and_then(|p| p.pan),
                default_length_s: bound
                    .and_then(|b| b.default_length_s.as_ref())
                    .map(|s| s.as_str().to_owned()),
                state: if bound.is_some() {
                    CueState::Bound
                } else {
                    CueState::Unresolved
                },
            });
        }
    }
    let report = resolve_labels(&names.into_iter().collect::<Vec<_>>(), &libs)?;
    for cue in &mut cues {
        if report.labels.contains_key(&cue.label) {
            cue.state = if report.unheard.iter().any(|u| u.label == cue.label) {
                CueState::LibraryCandidateUnheard
            } else {
                CueState::LibraryCandidate
            };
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
