use super::{
    bounce::Bounce,
    process::{run, run_configured},
    session,
    wav::verify_soundcraft_wav,
    SoundcraftError,
};
use otohane_audio::{
    media::audio_io::sound_info, output::wav::pcm24_wave_header,
    program::wav_readback::inspect_riff_wave,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, SoundcraftError>;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct MixConfig {
    #[serde(default)]
    voice: Strip,
    #[serde(default)]
    se: Strip,
    #[serde(default)]
    master: Strip,
    #[serde(default)]
    buses: Vec<String>,
    #[serde(default)]
    tracks: Vec<Track>,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Track {
    name: String,
    source: Option<std::path::PathBuf>,
    input: Option<String>,
    #[serde(default)]
    strip: Strip,
    #[serde(default)]
    se: bool,
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Send {
    bus: String,
    level_db: f64,
    #[serde(default)]
    pre_fader: bool,
}
pub struct Options {
    pub cache: Option<std::path::PathBuf>,
    pub epoch: String,
    pub timeout: u64,
    pub tail: f64,
    pub max_tp: Option<f64>,
    pub max_lufs: Option<f64>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct Strip {
    gain_db: f64,
    inserts: Vec<Insert>,
    output: Option<String>,
    sends: Vec<Send>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Insert {
    plugin: String,
    state: Option<String>,
    sidechain: Option<Value>,
    #[serde(default)]
    params: BTreeMap<String, f32>,
    #[serde(default)]
    bypass: bool,
}

fn path_str(path: &Path) -> Result<&str> {
    path.to_str()
        .ok_or_else(|| "SoundCraft requires UTF-8 paths".into())
}

fn response(line: &str, command: &str) -> Result<Value> {
    let value = line
        .strip_prefix(command)
        .and_then(|v| v.strip_prefix(": "))
        .ok_or_else(|| format!("missing SoundCraft response for {command}"))?;
    serde_json::from_str(value).map_err(|e| format!("{command}: {e}").into())
}

fn require_feature(binary: &Path, command: &str, parameter: &str) -> Result<()> {
    let description = run(&[path_str(binary)?.into(), "describe".into(), command.into()])
        .and_then(|raw| Ok(serde_json::from_str::<Value>(&raw)?));
    if description.as_ref().is_ok_and(|doc| {
        doc["id"] == command
            && (parameter.is_empty()
                || doc["params"]
                    .as_str()
                    .is_some_and(|v| v.contains(parameter)))
    }) {
        return Ok(());
    }
    Err(format!("SoundCraft lacks {command} {parameter}. Remove the option or set OTOHANE_SOUNDCRAFT_BINARY to a compatible build. {}",description.err().map(|e| e.to_string()).unwrap_or_default()).into())
}

fn verify_bounce(result: &Value, cache: bool, hosted: bool) -> Result<()> {
    if cache && !result["insert_cache"].is_object() {
        return Err("SoundCraft insert cache unavailable. Remove --cache-dir or set OTOHANE_SOUNDCRAFT_BINARY to a cache-enabled build.".into());
    }
    for key in ["failed_plugins", "refused_state"] {
        match result.get(key) {
            None if !hosted=>(),
            Some(count) if count==0=>(),
            _=>return Err(format!("unverified SoundCraft bounce ({key}): {result}. For hosted inserts set OTOHANE_SOUNDCRAFT_BINARY to a build with plug-in diagnostics.").into())
        }
    }
    Ok(())
}

pub fn plugins(binary: &Path, kind: &str) -> Result<Value> {
    let command = match kind {
        "builtin" => "engine.plugins",
        "au" => "engine.au_plugins",
        "clap" => "engine.clap_plugins",
        "vst3" => "engine.vst3_plugins",
        _ => return Err("--plugins は builtin / au / clap / vst3 のいずれかです".into()),
    };
    if kind == "au" {
        require_feature(binary, command, "")?;
    }
    let output = run(&[
        path_str(binary)?.into(),
        "run".into(),
        "--cmd".into(),
        command.into(),
    ])?;
    response(&output, command)
}

pub fn describe(binary: &Path, plugin: &str) -> Result<Value> {
    require_feature(binary, "engine.plugin_info", "")?;
    let query = json!({"plugin":plugin});
    let out = run(&[
        path_str(binary)?.into(),
        "run".into(),
        "--cmd".into(),
        format!("engine.plugin_info={query}"),
    ])?;
    let mut info = response(out.trim(), "engine.plugin_info")?;
    let mut defaults = json!({});
    for param in info["params"].as_array().ok_or("missing plugin params")? {
        defaults[param["id"].as_str().ok_or("missing parameter ID")?] = param["default"].clone();
    }
    info["plugin"] = json!(plugin);
    info["controls"] = info["params"].take();
    info["params"] = defaults;
    Ok(info)
}

struct MixInput {
    name: String,
    path: PathBuf,
    sha256: String,
    extra: bool,
}
impl MixConfig {
    fn inserts(&self) -> impl Iterator<Item = &Insert> {
        self.strips()
            .into_iter()
            .flat_map(|(_, strip)| &strip.inserts)
    }
    fn strips(&self) -> Vec<(&str, &Strip)> {
        let mut all = vec![
            ("voice", &self.voice),
            ("se", &self.se),
            ("master", &self.master),
        ];
        all.extend(self.tracks.iter().map(|x| (x.name.as_str(), &x.strip)));
        all
    }
    fn commands(&self, path: &Path, inputs: &[MixInput]) -> Result<String> {
        let mut script = String::new();
        let mut cmd = |id: &str, p: Value| script.push_str(&format!("{id} {p}\n"));
        for bus in &self.buses {
            cmd("mix.new_bus", json!({"name":bus,"format":"stereo"}));
        }
        let mut names = std::collections::HashSet::new();
        for (name, _) in self.strips() {
            if name.trim().is_empty() || !names.insert(name.to_lowercase()) {
                return Err("empty or duplicate track name".into());
            }
            let kind = if name == "master" {
                "master"
            } else if inputs.iter().any(|input| input.name == name) {
                "audio"
            } else {
                "aux"
            };
            cmd(
                "track.new",
                json!({"name":name,"kind":kind,"format":"stereo"}),
            );
        }
        for t in &self.tracks {
            if t.input.is_some() == t.source.is_some() {
                return Err("each track needs exactly one of source or input".into());
            }
            if let Some(input) = &t.input {
                cmd("track.input", json!({"tracks":[t.name],"input":input}));
            }
        }
        for (track, strip) in self.strips() {
            if let Some(output) = &strip.output {
                cmd("track.output", json!({"tracks":[track],"output":output}));
            }
            for (slot, send) in strip.sends.iter().enumerate() {
                cmd(
                    "mix.send",
                    json!({"track":track,"slot":slot,"bus":send.bus,"level_db":send.level_db,"pre_fader":send.pre_fader}),
                );
            }
            session::gain(strip.gain_db, track, session::TRACK_GAIN_DB)?;
            if strip.inserts.len() > 10 {
                return Err(format!("{track}: SoundCraft supports 10 inserts per track").into());
            }
            cmd("mix.volume", json!({"track":track,"db":strip.gain_db}));
            for (slot, insert) in strip.inserts.iter().enumerate() {
                if insert.plugin.trim().is_empty() || !insert.params.values().all(|v| v.is_finite())
                {
                    return Err(
                        format!("{track} insert {slot}: invalid plug-in or parameters").into(),
                    );
                }
                let mut params = json!({"track":track,"slot":slot,"plugin":insert.plugin,"params":insert.params});
                if let Some(state) = &insert.state {
                    params["state"] = json!(state);
                }
                if let Some(sidechain) = &insert.sidechain {
                    params["sidechain"] = sidechain.clone();
                }
                cmd("mix.insert", params);
                if insert.bypass {
                    cmd(
                        "mix.insert_bypass",
                        json!({"track":track,"slot":slot,"value":true}),
                    );
                }
            }
        }
        cmd("session.save", json!({"path":path}));
        for MixInput {
            name, path: source, ..
        } in inputs
        {
            cmd(
                "file.import_audio",
                json!({"track":name,"path":source,"at":0,"link":true}),
            );
        }
        Ok(script)
    }
    fn verify(&self, path: &Path) -> Result<Value> {
        let doc = otohane_persistence::read_json(path).map_err(|e| e.to_string())?;
        if doc["sample_rate"] != 48000
            || doc["tracks"].as_array().map(Vec::len) != Some(self.strips().len())
        {
            return Err("unexpected SoundCraft mixer layout".into());
        }
        for (name, strip) in self.strips() {
            let track = doc["tracks"]
                .as_array()
                .and_then(|a| a.iter().find(|t| t["name"] == name))
                .ok_or("track missing")?;
            let mixer = &track["mixer"];
            if (name == "master" && track["kind"] != "Master")
                || track["format"] != "Stereo"
                || mixer["volume_db"].as_f64().map(|v| v as f32) != Some(strip.gain_db as f32)
            {
                return Err(format!("{name}: unexpected SoundCraft fader or format").into());
            }
            for (slot, insert) in strip.inserts.iter().enumerate() {
                let actual = &mixer["inserts"][slot];
                if actual["plugin"] != insert.plugin
                    || actual["bypass"] != insert.bypass
                    || actual["active"] != true
                    || insert.state.as_ref().is_some_and(|v| actual["state"] != *v)
                    || (insert.sidechain.is_some()
                        && !doc["edit"]["flags"].as_array().is_some_and(|flags| {
                            flags.iter().filter_map(Value::as_str).any(|f| {
                                f.starts_with(&format!("sidechain.{}.{slot}=", track["id"]))
                            })
                        }))
                {
                    return Err(format!("{name}: insert {slot} was not applied").into());
                }
                // SoundCraft silently clamps out-of-range parameters.
                for (key, value) in &insert.params {
                    if actual["params"][key].as_f64().is_none_or(|v| {
                        (v - *value as f64).abs() > 1e-5 * f64::from(value.abs().max(1.))
                    }) {
                        return Err(format!(
                            "{name}: {} {key}={value} outside the supported range",
                            insert.plugin
                        )
                        .into());
                    }
                }
            }
        }
        Ok(doc)
    }
}

fn attach_stems(doc: &mut Value, inputs: &[MixInput], frames: i64) -> Result<()> {
    let mut next = doc["next_id"]
        .as_u64()
        .ok_or("missing SoundCraft next_id")?;
    let mut sources = Vec::new();
    for MixInput {
        name, path: source, ..
    } in inputs
    {
        let i = doc["tracks"]
            .as_array()
            .and_then(|a| a.iter().position(|x| x["name"] == *name))
            .ok_or("missing track")?;
        let id = next;
        next = next.checked_add(2).ok_or("SoundCraft ID overflow")?;
        sources.push(json!({"id":id,"name":name,"path":source,
            "channels":2,"frames":frames,"sample_rate":48000,"format":"Wav"}));
        doc["tracks"][i]["playlists"][0]["clips"] = json!([{
            "id":id+1,"name":name,"start":0,"length":frames,
            "content":{"Audio":{"source":id,"offset":0}},"gain_db":0.0,
            "fade_in":{"len":0,"shape":"EqualPower","curvature":0.0},
            "fade_out":{"len":0,"shape":"EqualPower","curvature":0.0}
        }]);
    }
    doc["sources"] = Value::Array(sources);
    doc["next_id"] = json!(next);
    Ok(())
}

const PREROLL: i64 = 48_000;

mod meters;

fn trim_preroll(path: &Path, frames: i64, skip: i64) -> io::Result<()> {
    let mut input = fs::File::open(path)?;
    let wave = inspect_riff_wave(&mut input).map_err(|e| io::Error::other(e.message))?;
    input.seek(SeekFrom::Start(wave.data_offset + skip as u64 * 6))?;
    let mut trimmed = tempfile::NamedTempFile::new_in(
        path.parent()
            .ok_or_else(|| io::Error::other("missing preview directory"))?,
    )?;
    trimmed.write_all(&pcm24_wave_header(frames as u64, 48_000, 2)?)?;
    let mut pcm = std::io::Read::take(input, frames as u64 * 6);
    io::copy(&mut pcm, &mut trimmed)?;
    drop(pcm);
    trimmed.persist(path)?;
    Ok(())
}

#[derive(Clone, Copy)]
enum SeExclusion {
    Mute,
    Delete,
}
impl SeExclusion {
    fn for_config(config: &MixConfig) -> Self {
        if config
            .inserts()
            .filter_map(|insert| insert.sidechain.as_ref())
            .any(|key| {
                key.get("track_source").is_some()
                    && key
                        .get("tap")
                        .and_then(Value::as_str)
                        .is_some_and(|tap| tap.trim().to_ascii_lowercase().starts_with("pre"))
            })
        {
            Self::Delete
        } else {
            Self::Mute
        }
    }
    fn command(self) -> &'static str {
        match self {
            Self::Delete => "track.delete",
            Self::Mute => "mix.mute",
        }
    }
    fn params(self, tracks: &[&str]) -> Value {
        match self {
            Self::Delete => json!({"tracks":tracks}),
            Self::Mute => json!({"tracks":tracks,"value":true}),
        }
    }
    fn confirmed(self, reply: &Value, count: usize) -> bool {
        match self {
            Self::Delete => reply["deleted"] == count,
            Self::Mute => reply["value"] == true,
        }
    }
}

fn bounce_script(
    config: &MixConfig,
    session_path: &Path,
    inputs: &[MixInput],
    opts: &Options,
    from: i64,
    end: i64,
    outputs: &[&str],
) -> Result<(String, SeExclusion, usize)> {
    let root = session_path.parent().ok_or("missing session directory")?;
    let mut script = config.commands(session_path, inputs)?;
    script.push_str("session.inspect {}\n");
    let mut remove = vec!["se"];
    remove.extend(
        config
            .tracks
            .iter()
            .filter(|t| t.se)
            .map(|t| t.name.as_str()),
    );
    let exclusion = SeExclusion::for_config(config);
    let action = exclusion.command();
    for &name in outputs {
        if name == "voice" {
            let params = exclusion.params(&remove);
            script.push_str(&format!("{action} {params}\n"));
        }
        let path = root.join(format!("{name}.wav"));
        let mut params = json!(Bounce::new(path_str(&path)?, from, end));
        if opts.tail > 0. {
            params["tail_seconds"] = json!(opts.tail);
        }
        script.push_str(&format!("file.bounce_mix {params}\n"));
    }

    Ok((script, exclusion, remove.len()))
}

fn stem_inputs(stems: &Path, hashes: &[String; 2], frames: i64) -> Result<Vec<MixInput>> {
    let paths = [stems.join("voice.wav"), stems.join("se.wav")];
    let mut inputs = Vec::new();
    for ((name, path), expected) in ["voice", "se"].into_iter().zip(paths).zip(hashes) {
        let info = sound_info(&path).map_err(|e| e.detail)?;
        if (info.samplerate, info.channels, info.frames, info.pcm24) != (48000, 2, frames, true)
            || &session::file_sha256(&path)? != expected
        {
            return Err(format!("stem differs from build: {}", path.display()).into());
        }
        inputs.push(MixInput {
            name: name.into(),
            path,
            sha256: expected.clone(),
            extra: false,
        });
    }

    Ok(inputs)
}
fn extra_inputs(config: &MixConfig, frames: i64) -> Result<Vec<MixInput>> {
    let mut inputs = Vec::new();
    for t in &config.tracks {
        if let Some(source) = &t.source {
            let src = source.canonicalize()?;
            let info = sound_info(&src).map_err(|e| e.detail)?;
            if (info.samplerate, info.channels, info.frames) != (48000, 2, frames) {
                return Err("extra tracks require aligned stereo 48k audio".into());
            }
            let sha = session::file_sha256(&src)?;
            inputs.push(MixInput {
                name: t.name.clone(),
                path: src,
                sha256: sha,
                extra: true,
            });
        }
    }

    Ok(inputs)
}
fn ensure_unchanged(inputs: &[MixInput]) -> Result<()> {
    for extra in [true, false] {
        for input in inputs.iter().filter(|input| input.extra == extra) {
            if session::file_sha256(&input.path)? != input.sha256 {
                if extra {
                    return Err("extra track changed during mix".into());
                }
                return Err(format!("stem changed during mix: {}", input.path.display()).into());
            }
        }
    }
    Ok(())
}

fn require_features(binary: &Path, config: &MixConfig, opts: &Options) -> Result<bool> {
    if opts.tail > 0. {
        require_feature(binary, "file.bounce_mix", "tail_seconds")?;
    }
    let mut hosted = false;
    for insert in config.inserts() {
        if insert.state.is_some() {
            require_feature(binary, "mix.insert", "state?")?;
        }
        if insert.sidechain.is_some() {
            require_feature(binary, "mix.insert", "sidechain?")?;
        }
        hosted |=
            insert.plugin.contains(':') || insert.state.is_some() || insert.sidechain.is_some();
    }

    Ok(hosted)
}
fn bounce(
    binary: &Path,
    config: &MixConfig,
    opts: &Options,
    inputs: &[MixInput],
    epoch: &str,
    session_path: &Path,
    bounds: ([i64; 2], bool),
) -> Result<Value> {
    let root = session_path.parent().ok_or("missing session directory")?;
    let ([start, end], preview) = bounds;
    let from = (start - PREROLL).max(0);
    let hosted = require_features(binary, config, opts)?;
    let outputs: &[&str] = if preview { &["mix"] } else { &["mix", "voice"] };
    let (script, exclusion, removed) =
        bounce_script(config, session_path, inputs, opts, from, end, outputs)?;
    let file = root.join("commands.txt");
    fs::write(&file, script)?;
    let output = run_configured(
        &[
            path_str(binary)?.into(),
            "script".into(),
            path_str(&file)?.into(),
        ],
        opts.timeout,
        opts.cache.as_deref().map(|p| (p, epoch)),
    )?;
    fs::remove_file(file)?;
    let mut lines = output
        .lines()
        .skip_while(|s| !s.starts_with("session.inspect: "));
    let inspection = response(lines.next().unwrap_or_default(), "session.inspect")?;
    let end = end + (opts.tail * 48000.).round() as i64;
    let sources = inspection["sources"]
        .as_array()
        .ok_or("missing SoundCraft sources")?;
    if sources.len() != inputs.len() || sources.iter().any(|s| s["loaded"] != true) {
        return Err("SoundCraft could not load all mix stems".into());
    }
    let mut waves = json!({});
    for &name in outputs {
        if name == "voice" {
            let reply = response(lines.next().unwrap_or_default(), exclusion.command())?;
            if !exclusion.confirmed(&reply, removed) {
                return Err("failed to exclude SE".into());
            }
        }
        let result = response(lines.next().unwrap_or_default(), "file.bounce_mix")?;
        let path = root.join(format!("{name}.wav"));
        verify_bounce(&result, opts.cache.is_some(), hosted)?;
        for (key, limit) in [("true_peak_db", opts.max_tp), ("lufs", opts.max_lufs)] {
            if let Some(max) = limit {
                if result[key].as_f64().is_none_or(|v| v > max) {
                    return Err(
                        format!("{name}: {key}={} exceeds {max} or missing", result[key]).into(),
                    );
                }
            }
        }
        let meters::MeteredWav {
            mut wav,
            lra_lu: lra,
            correlation,
        } = meters::read(&path, end - from)?;
        if from < start {
            trim_preroll(&path, end - start, start - from)?;
            wav = verify_soundcraft_wav(&path, end - start)?;
        }
        waves[name] = json!({
            "wav": wav,"insert_cache":result["insert_cache"],"failed_plugins":result["failed_plugins"],"refused_state":result["refused_state"], "meter_range": [from, end], "lufs": result["lufs"],
            "lra_lu": lra, "stereo_correlation": correlation,
            "peak_db": result["peak_db"], "true_peak_db": result["true_peak_db"],
        });
    }
    Ok(waves)
}

pub fn render(
    binary: &Path,
    stems: &Path,
    hashes: &[String; 2],
    config: &MixConfig,
    range: Option<[i64; 2]>,
    stage: &Path,
    options: &Options,
) -> Result<Value> {
    let binary_sha256 = session::file_sha256(binary)?;
    let frames = sound_info(&stems.join("voice.wav"))
        .map_err(|e| e.detail)?
        .frames;
    let [start, end] = range.unwrap_or([0, frames]);
    if start < 0 || start >= end || end > frames {
        return Err(format!("mix range must be within 0..{frames} frames").into());
    }
    let mut inputs = stem_inputs(stems, hashes, frames)?;
    let path = stage.join("mix.scraft");
    if !(0.0..=300.).contains(&options.tail)
        || options.timeout == 0
        || options.epoch.trim().is_empty()
        || [options.max_lufs, options.max_tp]
            .into_iter()
            .flatten()
            .any(|v| !v.is_finite())
    {
        return Err("invalid tail, timeout, epoch or meter limit".into());
    }
    inputs.extend(extra_inputs(config, frames)?);
    let epoch = format!("{binary_sha256}:{}", options.epoch);
    let waves = bounce(
        binary,
        config,
        options,
        &inputs,
        &epoch,
        &path,
        ([start, end], range.is_some()),
    )?;
    let mut doc = config.verify(&path)?;
    attach_stems(&mut doc, &inputs, frames)?;
    fs::write(&path, session::json_bytes(&doc)?)?;
    ensure_unchanged(&inputs)?;
    let extra_sources: BTreeMap<_, _> = inputs
        .iter()
        .filter(|input| input.extra)
        .map(|input| (&input.name, &input.sha256))
        .collect();
    if session::file_sha256(binary)? != binary_sha256 {
        return Err("SoundCraft binary changed during mix".into());
    }
    Ok(
        json!({"binary_sha256":binary_sha256,"session_sha256":session::file_sha256(&path)?,
        "range":[start,end],"wavs":waves,"extra_sources":extra_sources,"tail_seconds":options.tail,"cache_epoch":options.epoch,"max_true_peak_db":options.max_tp,"max_lufs":options.max_lufs}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sidechain_bounce_commands_are_stable() {
        let opts = Options {
            cache: None,
            epoch: "test".into(),
            timeout: 1,
            tail: 0.5,
            max_tp: None,
            max_lufs: None,
        };
        let inputs = ["voice", "se", "bed"].map(|name| MixInput {
            name: name.into(),
            path: format!("{name}.wav").into(),
            sha256: String::new(),
            extra: name == "bed",
        });
        for (tap, action, digest) in [
            (
                "pre-fader",
                "track.delete",
                "d535938ffd847902f3a81f20bf6e9d4b6ed3deb01e51d449ae82e68ba40f5917",
            ),
            (
                "post-fader",
                "mix.mute",
                "edd9646e08f902b66e36fbe609078d159a9eea7a452aaed55490adf346c54d4c",
            ),
        ] {
            let config:MixConfig=serde_json::from_value(json!({"voice":{"inserts":[{"plugin":"test","sidechain":{"track_source":"bed","tap":tap}}]},"tracks":[{"name":"bed","source":"bed.wav","se":true}]})).unwrap();
            let (script, command, count) = bounce_script(
                &config,
                Path::new("mix.scraft"),
                &inputs,
                &opts,
                0,
                48000,
                &["mix", "voice"],
            )
            .unwrap();
            assert_eq!(command.command(), action);
            assert_eq!(count, 2);
            assert_eq!(
                otohane_plan::snapshot::ContentHash::of(script.as_bytes()).to_hex(),
                digest,
                "{script}"
            );
        }
    }
    #[test]
    fn recheck_reports_extra_changes_before_stems() {
        let root = tempfile::tempdir().unwrap();
        let paths = [root.path().join("voice.wav"), root.path().join("se.wav")];
        let extra = root.path().join("bed.wav");
        for path in paths.iter().chain([&extra]) {
            fs::write(path, b"original").unwrap();
        }
        let hash = session::file_sha256(&extra).unwrap();
        let inputs = [
            MixInput {
                name: "voice".into(),
                path: paths[0].clone(),
                sha256: hash.clone(),
                extra: false,
            },
            MixInput {
                name: "bed".into(),
                path: extra.clone(),
                sha256: hash,
                extra: true,
            },
        ];
        fs::write(&paths[0], b"new voice").unwrap();
        fs::write(&extra, b"new bed").unwrap();
        let error = || ensure_unchanged(&inputs).unwrap_err().to_string();
        assert_eq!(error(), "extra track changed during mix");
        fs::write(&extra, b"original").unwrap();
        assert_eq!(
            error(),
            format!("stem changed during mix: {}", paths[0].display())
        );
    }
    #[test]
    fn mix_defaults_to_unity_and_rejects_misspelled_controls() {
        let mix: MixConfig = serde_json::from_value(json!({})).unwrap();
        for (_, strip) in mix.strips() {
            assert_eq!(strip.gain_db, 0.0);
            assert!(strip.inserts.is_empty());
        }
        for invalid in [
            json!({"voices":{}}),
            json!({"se":{"gain":1}}),
            json!({"master":{"inserts":[{"plugin":"gain","parameters":{"gain":-2}}]}}),
            json!({"master":{"inserts":[{"plugin":"gain","params":{"gain":"-2"}}]}}),
        ] {
            assert!(serde_json::from_value::<MixConfig>(invalid).is_err());
        }
    }
}

#[cfg(test)]
mod compatibility {
    use super::*;
    #[test]
    fn basic_upstream_bounce_does_not_claim_diagnostics() {
        let result = json!({"frames":48000});
        assert!(verify_bounce(&result, false, false).is_ok());
        assert!(verify_bounce(&result, false, true).is_err());
        assert!(verify_bounce(&result, true, false).is_err());
        assert!(verify_bounce(&json!({"failed_plugins":1}), false, false).is_err());
    }
}
