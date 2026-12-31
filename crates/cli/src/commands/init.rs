use super::cli_args::{flag_error, positional_path, validate_identifier};
use crate::util::args::{switch, ArgCursor, FlagError};
use crate::util::{invalid, InvalidResultExt};
use otohane_audio::media::wave::write_pcm24;
use otohane_foundation::config::{Preset, WORK_SCHEMA_VERSION};
use otohane_io::se::library::SE_LABELS_SCHEMA_VERSION;
use otohane_io::work::is_identifier;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};
use yaml::quote_yaml_scalar;

pub(super) const HELP: &str = "init: 作品ディレクトリに最小構成の otohane.yaml を生成します。\n  otohane init [DIR] [--work-id ID] [--preset default|narration|dialogue|asmr] [--example] [--json]";

const EXAMPLE_RATE: u32 = 48_000;
const EXAMPLE_CHANNELS: u16 = 2;

#[derive(Clone, Debug, PartialEq, Eq)]
struct InitArgs {
    dir: PathBuf,
    work_id: Option<String>,
    preset: Preset,
    example: bool,
}

impl InitArgs {
    fn parse(args: &[String]) -> io::Result<Self> {
        let mut cursor = ArgCursor::new(args);
        let mut dir: Option<PathBuf> = None;
        let mut work_id: Option<String> = None;
        let mut preset = None;
        let mut example = false;

        while let Some(word) = cursor.next() {
            let bare = !cursor.has_inline_value();
            match word {
                "--example" if bare => {
                    switch(word, &mut example).map_err(flag_error)?;
                }
                "--work-id" => {
                    let value = cursor.single(word, &work_id).map_err(flag_error)?;
                    validate_identifier(value)?;
                    work_id = Some(value.to_owned());
                }
                "--preset" => {
                    let value = cursor.single(word, &preset).map_err(flag_error)?;
                    preset = Some(Preset::parse(value).or_invalid()?);
                }
                flag if flag.starts_with('-') => return Err(flag_error(FlagError::Unknown(flag))),
                positional => {
                    positional_path(&mut dir, positional)?;
                }
            }
        }

        Ok(Self {
            dir: dir.unwrap_or_else(|| PathBuf::from(".")),
            work_id,
            preset: preset.unwrap_or_default(),
            example,
        })
    }
}

mod yaml {
    fn looks_like_number(text: &str) -> bool {
        let s = text.strip_prefix(['+', '-']).unwrap_or(text);
        if s.is_empty() {
            return false;
        }
        let mut chars = s.chars();
        let Some(first) = chars.next() else {
            return false;
        };
        if !first.is_ascii_digit() && first != '.' {
            return false;
        }
        s.bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'.' | b'e' | b'E' | b'+' | b'-'))
    }

    pub(super) fn quote_yaml_scalar(text: &str) -> String {
        let needs_quote = text.is_empty()
            || text.trim() != text
            || matches!(
                text,
                "null"
                    | "Null"
                    | "NULL"
                    | "~"
                    | "true"
                    | "True"
                    | "TRUE"
                    | "false"
                    | "False"
                    | "FALSE"
                    | "y"
                    | "Y"
                    | "n"
                    | "N"
                    | "yes"
                    | "Yes"
                    | "YES"
                    | "no"
                    | "No"
                    | "NO"
                    | "on"
                    | "On"
                    | "ON"
                    | "off"
                    | "Off"
                    | "OFF"
            )
            || looks_like_number(text)
            || text.starts_with([
                '-', '?', ':', ',', '[', ']', '{', '}', '#', '&', '*', '!', '|', '>', '\'', '"',
                '%', '@', '`',
            ])
            || text.contains(": ")
            || text.contains(" #")
            || text.chars().any(|c| {
                c.is_control() || matches!(c, '\n' | '\r' | '\t' | '{' | '}' | '[' | ']' | ',')
            });
        if needs_quote {
            serde_json::to_string(text).unwrap_or_else(|_| format!("\"{text}\""))
        } else {
            text.to_owned()
        }
    }
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let parsed = InitArgs::parse(args)?;
    let dir = ensure_work_dir(&parsed.dir)?;
    let yaml_path = dir.join("otohane.yaml");
    ensure_not_exists(&yaml_path, "otohane.yaml already exists")?;

    let work_id = parsed
        .work_id
        .unwrap_or_else(|| derive_work_id(&dir, parsed.example));

    if parsed.example {
        run_example(&dir, &work_id, parsed.preset)
    } else {
        run_detect(&dir, &work_id, parsed.preset)
    }
}

fn ensure_work_dir(dir: &Path) -> io::Result<PathBuf> {
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(invalid(format!(
                    "work directory must not be a symlink: {}",
                    dir.display()
                )));
            }
            if !meta.is_dir() {
                return Err(invalid(format!(
                    "work path is not a directory: {}",
                    dir.display()
                )));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
        }
        Err(err) => return Err(err),
    }
    fs::canonicalize(dir)
}

fn ensure_not_exists(path: &Path, message: &str) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(_) => Err(invalid(format!("{message}: {}", path.display()))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn derive_work_id(dir: &Path, example: bool) -> String {
    let fallback = if example { "example" } else { "work" };
    dir.file_name()
        .and_then(|name| name.to_str())
        .and_then(sanitize_identifier)
        .unwrap_or_else(|| fallback.to_owned())
}

fn sanitize_identifier(raw: &str) -> Option<String> {
    let sanitized: String = raw
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-') {
                ch
            } else {
                '_'
            }
        })
        .collect();
    let trimmed = sanitized.trim_matches(['_', '.', '-']);
    is_identifier(trimmed).then(|| trimmed.to_owned())
}

fn create_new_text(path: &Path, content: &str) -> io::Result<()> {
    let mut file = OpenOptions::new().create_new(true).write(true).open(path)?;
    file.write_all(content.as_bytes())?;
    file.sync_all()
}

fn run_example(dir: &Path, work_id: &str, preset: Preset) -> io::Result<Value> {
    let preset = preset.as_str();
    let script_path = dir.join("script.txt");
    let wav_path = dir.join("recording").join("Tr1.wav");
    let click_path = dir.join("se").join("click.wav");
    let se_labels_path = dir.join("se_labels.yaml");
    let yaml_path = dir.join("otohane.yaml");

    for (path, label) in [
        (&script_path, "script.txt already exists"),
        (&wav_path, "recording/Tr1.wav already exists"),
        (&click_path, "se/click.wav already exists"),
        (&se_labels_path, "se_labels.yaml already exists"),
    ] {
        ensure_not_exists(path, label)?;
    }

    fs::create_dir_all(dir.join("recording"))?;
    fs::create_dir_all(dir.join("se"))?;

    let script_content = "\
トラック1：サンプル
おはようございます。
[SE: クリック]
よろしくお願いします。
";
    create_new_text(&script_path, script_content)?;

    let voice_samples = synthesize_example_voice();
    write_pcm24(&wav_path, &voice_samples, EXAMPLE_RATE, EXAMPLE_CHANNELS)?;

    let click_samples = synthesize_example_click();
    write_pcm24(&click_path, &click_samples, EXAMPLE_RATE, EXAMPLE_CHANNELS)?;

    let se_labels_content = format!(
        "\
schema: {SE_LABELS_SCHEMA_VERSION}
labels:
  クリック:
    path: se/click.wav
    gain_db: -6.0
"
    );
    create_new_text(&se_labels_path, &se_labels_content)?;

    let work_yaml = format!(
        "\
schema: {WORK_SCHEMA_VERSION}
work_id: {}
output: build
preset: {preset}
script: script.txt
se:
  labels: se_labels.yaml
tracks:
  - id: Tr1
    audio:
      edit: recording/Tr1.wav
",
        quote_yaml_scalar(work_id)
    );
    create_new_text(&yaml_path, &work_yaml)?;

    Ok(json!({
        "schema": "otohane.init.v1",
        "work_dir": dir,
        "work_id": work_id,
        "preset": preset,
        "example": true,
        "created": [
            "otohane.yaml",
            "script.txt",
            "recording/Tr1.wav",
            "se/click.wav",
            "se_labels.yaml"
        ],
        "tracks": [{
            "id": "Tr1",
            "script": "script.txt",
            "audio": "recording/Tr1.wav"
        }]
    }))
}

fn synthesize_example_voice() -> Vec<i32> {
    let total_frames = (EXAMPLE_RATE as usize) * 2;
    let mut samples = vec![0i32; total_frames * (EXAMPLE_CHANNELS as usize)];
    let rate = f64::from(EXAMPLE_RATE);
    let scale = 0.1 * f64::from(i32::MAX);
    let bursts = [
        (9_600usize, 38_400usize, 220.0_f64),
        (57_600, 86_400, 262.0),
    ];

    for (start, end, freq) in bursts {
        let len = end - start;
        let fade = (EXAMPLE_RATE as usize / 20).min(len / 4);
        for offset in 0..len {
            let env = if offset < fade {
                0.5 * (1.0 - (std::f64::consts::PI * offset as f64 / fade as f64).cos())
            } else if offset >= len - fade {
                let rem = len - 1 - offset;
                0.5 * (1.0 - (std::f64::consts::PI * rem as f64 / fade as f64).cos())
            } else {
                1.0
            };
            let t = offset as f64 / rate;
            let wave = (2.0 * std::f64::consts::PI * freq * t).sin() * 0.7
                + (2.0 * std::f64::consts::PI * (freq * 1.5) * t).sin() * 0.3;
            let sample = (wave * env * scale).round() as i32;
            let frame = start + offset;
            samples[frame * 2] = sample;
            samples[frame * 2 + 1] = sample;
        }
    }
    samples
}

fn synthesize_example_click() -> Vec<i32> {
    let total_frames = (EXAMPLE_RATE as usize * 15) / 100;
    let mut samples = vec![0i32; total_frames * (EXAMPLE_CHANNELS as usize)];
    let rate = f64::from(EXAMPLE_RATE);
    let scale = 0.25 * f64::from(i32::MAX);
    for frame in 0..total_frames {
        let t = frame as f64 / rate;
        let env = (-t * 45.0).exp();
        let wave = (2.0 * std::f64::consts::PI * 1_000.0 * t).sin();
        let sample = (wave * env * scale).round() as i32;
        samples[frame * 2] = sample;
        samples[frame * 2 + 1] = sample;
    }
    samples
}

#[derive(serde::Serialize)]
struct DetectedTrack {
    id: String,
    script: String,
    audio: String,
}

fn run_detect(dir: &Path, work_id: &str, preset: Preset) -> io::Result<Value> {
    let preset = preset.as_str();
    let scripts = detect_files(dir, "script", "txt")?;
    let recordings = detect_files(dir, "recording", "wav")?;
    let tracks = pair_tracks(&scripts, &recordings)?;
    let has_se_labels = fs::symlink_metadata(dir.join("se_labels.yaml"))
        .is_ok_and(|meta| meta.is_file() && !meta.file_type().is_symlink());

    let mut yaml = format!(
        "schema: {WORK_SCHEMA_VERSION}\nwork_id: {}\noutput: build\npreset: {preset}\n",
        quote_yaml_scalar(work_id)
    );
    if has_se_labels {
        yaml.push_str("se:\n  labels: se_labels.yaml\n");
    }
    yaml.push_str("tracks:\n");
    for track in &tracks {
        yaml.push_str(&format!(
            "  - id: {}\n    script: {}\n    audio:\n      edit: {}\n",
            quote_yaml_scalar(&track.id),
            quote_yaml_scalar(&track.script),
            quote_yaml_scalar(&track.audio),
        ));
    }

    let yaml_path = dir.join("otohane.yaml");
    create_new_text(&yaml_path, &yaml)?;

    Ok(json!({
        "schema": "otohane.init.v1",
        "work_dir": dir,
        "work_id": work_id,
        "preset": preset,
        "example": false,
        "created": ["otohane.yaml"],
        "detected_scripts": scripts,
        "detected_recordings": recordings,
        "tracks": tracks,
    }))
}

fn detect_files(dir: &Path, subdir: &str, extension: &str) -> io::Result<Vec<String>> {
    let preferred = scan_dir_files(&dir.join(subdir), Some(subdir), extension)?;
    if !preferred.is_empty() {
        return Ok(preferred);
    }
    scan_dir_files(dir, None, extension)
}

fn scan_dir_files(target: &Path, prefix: Option<&str>, extension: &str) -> io::Result<Vec<String>> {
    let entries = match fs::read_dir(target) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        if !meta.is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if name.starts_with('.') {
            continue;
        }
        let matches_ext = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(extension));
        if !matches_ext {
            continue;
        }
        let rel = match prefix {
            Some(sub) => format!("{sub}/{name}"),
            None => name,
        };
        found.push(rel);
    }
    found.sort();
    Ok(found)
}

fn file_stem(path: &str) -> &str {
    Path::new(path)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("Tr1")
}

const TRACK_LABELS: [&str; 4] = ["track", "tr", "t", "トラック"];
fn parse_track_number_token(token: &str) -> Option<u32> {
    for prefix in TRACK_LABELS {
        if let Some(rest) = token.strip_prefix(prefix) {
            if !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()) {
                return rest.parse::<u32>().ok();
            }
        }
    }
    None
}

fn extract_explicit_track_number(stem: &str) -> Option<u32> {
    let lower = stem.to_lowercase();
    if !lower.is_empty() && lower.bytes().all(|b| b.is_ascii_digit()) {
        return lower.parse::<u32>().ok();
    }
    let tokens: Vec<&str> = lower
        .split(['_', '-', '.', ' '])
        .filter(|part| !part.is_empty())
        .collect();
    for pair in tokens.windows(2).rev() {
        if let [label, digits] = pair {
            if TRACK_LABELS.contains(label)
                && !digits.is_empty()
                && digits.bytes().all(|b| b.is_ascii_digit())
            {
                return digits.parse::<u32>().ok();
            }
        }
    }
    for token in tokens.iter().rev() {
        if let Some(number) = parse_track_number_token(token) {
            return Some(number);
        }
    }
    None
}

fn pair_tracks(scripts: &[String], recordings: &[String]) -> io::Result<Vec<DetectedTrack>> {
    if scripts.is_empty() && recordings.is_empty() {
        return Ok(vec![DetectedTrack {
            id: "Tr1".to_owned(),
            script: "script/Tr1.txt".to_owned(),
            audio: "recording/Tr1.wav".to_owned(),
        }]);
    }
    if scripts.len() == 1 && recordings.len() == 1 {
        let script_stem = file_stem(&scripts[0]);
        let rec_stem = file_stem(&recordings[0]);
        if let (Some(script_num), Some(rec_num)) = (
            extract_explicit_track_number(script_stem),
            extract_explicit_track_number(rec_stem),
        ) {
            if script_num != rec_num {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "cannot pair script '{}' (track {}) with recording '{}' (track {}): explicit track numbers disagree",
                        scripts[0], script_num, recordings[0], rec_num
                    ),
                ));
            }
        }
        return Ok(vec![DetectedTrack {
            id: sanitize_identifier(rec_stem).unwrap_or_else(|| "Tr1".into()),
            script: scripts[0].clone(),
            audio: recordings[0].clone(),
        }]);
    }

    #[derive(Default)]
    struct StemGroup {
        stem: String,
        script: Option<String>,
        audio: Option<String>,
    }
    let mut by_key = BTreeMap::new();
    for recording in recordings {
        let stem = file_stem(recording);
        let group = by_key
            .entry(stem.to_ascii_lowercase())
            .or_insert_with(|| StemGroup {
                stem: stem.into(),
                ..Default::default()
            });
        group.audio.get_or_insert_with(|| recording.clone());
    }
    for script in scripts {
        let stem = file_stem(script);
        let group = by_key
            .entry(stem.to_ascii_lowercase())
            .or_insert_with(|| StemGroup {
                stem: stem.into(),
                ..Default::default()
            });
        group.script.get_or_insert_with(|| script.clone());
    }
    let mut tracks = Vec::with_capacity(by_key.len());
    let mut used_ids = std::collections::BTreeSet::new();
    for (
        idx,
        StemGroup {
            stem,
            script,
            audio,
        },
    ) in by_key.into_values().enumerate()
    {
        let base_id = sanitize_identifier(&stem).unwrap_or_else(|| format!("Tr{}", idx + 1));
        let mut id = base_id.clone();
        let mut suffix = 2usize;
        while !used_ids.insert(id.clone()) {
            id = format!("{base_id}_{suffix}");
            suffix += 1;
        }
        let script = script.unwrap_or_else(|| format!("script/{id}.txt"));
        let audio = audio.unwrap_or_else(|| format!("recording/{id}.wav"));
        tracks.push(DetectedTrack { id, script, audio });
    }
    Ok(tracks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_io::{audio::open_audio, script::Script, se::Labels};
    #[test]
    fn parse_init_options() {
        let init = InitArgs::parse(&words(&[
            "my_work",
            "--work-id",
            "demo_01",
            "--preset=asmr",
            "--example",
        ]))
        .expect("init parse");
        assert_eq!(
            init,
            InitArgs {
                dir: PathBuf::from("my_work"),
                work_id: Some("demo_01".to_owned()),
                preset: Preset::Asmr,
                example: true,
            }
        );
        let default_init = InitArgs::parse(&[]).expect("default init");
        assert_eq!(default_init.dir, PathBuf::from("."));
        assert_eq!(default_init.preset, Preset::Default);
        assert!(!default_init.example);
        assert!(InitArgs::parse(&words(&["--preset", "unknown"])).is_err());
        assert!(InitArgs::parse(&words(&["a", "b"])).is_err());
    }
    #[test]
    fn quote_yaml_scalar_quotes_ambiguous_values() {
        assert_eq!(yaml::quote_yaml_scalar("demo"), "demo");
        assert_eq!(yaml::quote_yaml_scalar("yes"), "\"yes\"");
        assert_eq!(yaml::quote_yaml_scalar("123"), "\"123\"");
        assert_eq!(
            yaml::quote_yaml_scalar("script/{track}.txt"),
            "\"script/{track}.txt\""
        );
    }

    use crate::util::args::words;

    #[test]
    fn init_example_creates_verifiable_work_and_refuses_overwrite() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("demo_work");
        let work_str = work.to_string_lossy().into_owned();

        let report = run(&words(&[
            &work_str,
            "--work-id",
            "sample_01",
            "--preset",
            "asmr",
            "--example",
        ]))
        .expect("init example");
        assert_eq!(report["work_id"], "sample_01");
        assert_eq!(report["preset"], "asmr");
        assert_eq!(report["example"], true);

        let voice_info = open_audio(&work.join("recording/Tr1.wav"))
            .expect("open voice wav")
            .info();
        assert_eq!(voice_info.sample_rate, 48_000);
        assert_eq!(voice_info.channels, 2);
        assert_eq!(voice_info.frames, 96_000);

        let click_info = open_audio(&work.join("se/click.wav"))
            .expect("open click wav")
            .info();
        assert_eq!(click_info.sample_rate, 48_000);
        assert_eq!(click_info.channels, 2);
        assert!(click_info.frames > 0);

        let script = Script::load(&work.join("script.txt")).expect("load script");
        assert_eq!(script.se_cues().count(), 1);
        let inspected =
            Script::inspect_json(&work.join("script.txt"), &Default::default()).expect("inspect");
        assert_eq!(inspected["mode"], "u2");

        let labels = Labels::load_in_work(&work.join("se_labels.yaml"), &work, &[])
            .expect("load level 1 se_labels");
        assert!(labels.bindings.contains_key("クリック"));

        let loaded = super::super::config::load_work_v1(&work).expect("load generated v1 work");
        assert_eq!(loaded.work_id, "sample_01");
        assert_eq!(loaded.preset, otohane_foundation::config::Preset::Asmr);
        let resolved = super::super::config::resolve_work_v1(&loaded).expect("resolve v1 work");
        assert_eq!(
            resolved.settings.editing.fade.nondialogue_crossfade_ms,
            200.0
        );

        let original_yaml = fs::read_to_string(work.join("otohane.yaml")).expect("read yaml");
        assert!(run(&words(&[&work_str, "--example"])).is_err());
        assert_eq!(
            fs::read_to_string(work.join("otohane.yaml")).expect("reread yaml"),
            original_yaml
        );
    }

    #[test]
    fn init_sanitizes_names_after_case_insensitive_pairing() {
        let dir = tempfile::tempdir().unwrap();
        let work = dir.path().join("作品");
        fs::create_dir(&work).unwrap();
        assert_eq!(derive_work_id(&work, true), "example");
        for stem in ["A a", "A!a", "声"] {
            fs::write(work.join(format!("{stem}.wav")), []).unwrap();
            fs::write(work.join(format!("{}.txt", stem.to_lowercase())), []).unwrap();
        }
        let report = run(&words(&[work.to_str().unwrap()])).unwrap();
        assert_eq!(report["work_id"], "work");
        assert_eq!(
            report["tracks"],
            json!([
                {"id":"A_a","script":"a a.txt","audio":"A a.wav"},
                {"id":"A_a_2","script":"a!a.txt","audio":"A!a.wav"},
                {"id":"Tr3","script":"声.txt","audio":"声.wav"}
            ])
        );
        assert_eq!(
            fs::read_to_string(work.join("otohane.yaml")).unwrap(),
            "schema: otohane.work.v1
work_id: work
output: build
preset: default
tracks:
  - id: A_a
    script: a a.txt
    audio:
      edit: A a.wav
  - id: A_a_2
    script: a!a.txt
    audio:
      edit: A!a.wav
  - id: Tr3
    script: 声.txt
    audio:
      edit: 声.wav
"
        );
    }

    #[test]
    fn init_detects_scripts_and_recordings() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("project_a");
        fs::create_dir_all(work.join("script")).expect("mkdir script");
        fs::create_dir_all(work.join("recording")).expect("mkdir recording");

        fs::write(work.join("script/Tr1.txt"), "こんにちは。\n").expect("write Tr1 txt");
        fs::write(work.join("script/Tr2.txt"), "こんばんは。\n").expect("write Tr2 txt");
        write_pcm24(
            &work.join("recording/Tr1.wav"),
            &vec![0i32; 4_800 * 2],
            48_000,
            2,
        )
        .expect("write Tr1 wav");
        write_pcm24(
            &work.join("recording/Tr2.wav"),
            &vec![0i32; 4_800 * 2],
            48_000,
            2,
        )
        .expect("write Tr2 wav");

        let work_str = work.to_string_lossy().into_owned();
        let report = run(&words(&[&work_str, "--preset", "narration"])).expect("init detect");
        assert_eq!(report["tracks"].as_array().expect("tracks").len(), 2);
        assert_eq!(report["tracks"][0]["id"], "Tr1");
        assert_eq!(report["tracks"][1]["id"], "Tr2");

        let loaded = super::super::config::load_work_v1(&work).expect("load detected work");
        assert_eq!(loaded.tracks.len(), 2);
        assert_eq!(loaded.preset, otohane_foundation::config::Preset::Narration);
    }

    #[test]
    fn init_detects_root_level_txt_and_wav_when_subdirs_absent() {
        let dir = tempfile::tempdir().expect("tempdir");
        let work = dir.path().join("flat");
        fs::create_dir_all(&work).expect("mkdir flat");
        fs::write(work.join("scene.txt"), "テスト。\n").expect("write txt");
        write_pcm24(&work.join("take.wav"), &vec![0i32; 2_400 * 2], 48_000, 2).expect("write wav");

        let work_str = work.to_string_lossy().into_owned();
        let report = run(&words(&[&work_str])).expect("init flat");
        assert_eq!(report["tracks"][0]["id"], "take");
        assert_eq!(report["tracks"][0]["script"], "scene.txt");
        assert_eq!(report["tracks"][0]["audio"], "take.wav");
    }

    #[test]
    fn init_rejects_mismatched_explicit_track_numbers_and_allows_matching_or_arbitrary_pairs() {
        assert_eq!(extract_explicit_track_number("Tr1"), Some(1));
        assert_eq!(extract_explicit_track_number("Tr01"), Some(1));
        assert_eq!(extract_explicit_track_number("track02"), Some(2));
        assert_eq!(extract_explicit_track_number("01"), Some(1));
        assert_eq!(extract_explicit_track_number("t2"), Some(2));
        assert_eq!(extract_explicit_track_number("story"), None);
        assert_eq!(extract_explicit_track_number("take1"), None);
        assert_eq!(extract_explicit_track_number("voice"), None);

        for (script_name, rec_name) in [
            ("Tr1.txt", "Tr2.wav"),
            ("track01.txt", "track02.wav"),
            ("01.txt", "02.wav"),
            ("t1.txt", "t2.wav"),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let work = dir.path().join("mismatch");
            fs::create_dir_all(work.join("script")).expect("mkdir script");
            fs::create_dir_all(work.join("recording")).expect("mkdir recording");
            fs::write(work.join("script").join(script_name), "テスト。\n").expect("write script");
            write_pcm24(
                &work.join("recording").join(rec_name),
                &vec![0i32; 2_400 * 2],
                48_000,
                2,
            )
            .expect("write wav");

            let work_str = work.to_string_lossy().into_owned();
            let Err(err) = run(&words(&[&work_str])) else {
                panic!("expected rejection for {script_name} + {rec_name}");
            };
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
            assert!(err.to_string().contains(script_name), "{err}");
            assert!(err.to_string().contains(rec_name), "{err}");
            assert!(!work.join("otohane.yaml").exists());
        }

        for (script_name, rec_name, expected_id) in [
            ("Tr1.txt", "Tr01.wav", "Tr01"),
            ("story.txt", "voice.wav", "voice"),
            ("story.txt", "take1.wav", "take1"),
            ("Tr1.txt", "voice.wav", "voice"),
        ] {
            let dir = tempfile::tempdir().expect("tempdir");
            let work = dir.path().join("valid_pair");
            fs::create_dir_all(work.join("script")).expect("mkdir script");
            fs::create_dir_all(work.join("recording")).expect("mkdir recording");
            fs::write(work.join("script").join(script_name), "テスト。\n").expect("write script");
            write_pcm24(
                &work.join("recording").join(rec_name),
                &vec![0i32; 2_400 * 2],
                48_000,
                2,
            )
            .expect("write wav");

            let work_str = work.to_string_lossy().into_owned();
            let report = run(&words(&[&work_str])).unwrap_or_else(|err| {
                panic!("expected acceptance for {script_name} + {rec_name}: {err}")
            });
            assert_eq!(report["tracks"][0]["id"], expected_id);
            assert_eq!(
                report["tracks"][0]["script"],
                format!("script/{script_name}")
            );
            assert_eq!(
                report["tracks"][0]["audio"],
                format!("recording/{rec_name}")
            );
        }
    }
}
