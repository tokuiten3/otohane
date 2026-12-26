use super::*;
use otohane_audio::media::audio_io::sound_info;
use otohane_foundation::tempspace::resolve_temp_root;
use otohane_perception::{
    asr_alignment::RawTranscript,
    cloud_asr::TRANSCRIPT_SCHEMA,
    observation_windows::{prepare_observation_input, ObservationInput},
    setup,
};

const AUDIO: &str = "audio_16k.wav";
const RESPONSE: &str = "otohane.asr-response.v1";

pub(crate) struct Response {
    path: PathBuf,
    lane: Value,
}

impl Response {
    pub(crate) fn new(path: PathBuf, work: &Work, track: &Track) -> Self {
        Self {
            path,
            lane: json!({"work_id":work.work_id,"track_id":track.name,"speaker":track.speaker}),
        }
    }

    fn documents(&self, input: &ObservationInput) -> io::Result<(Value, Value)> {
        let prep = &input.preparation;
        let ms = |sample: u64| {
            if sample.is_multiple_of(16) {
                json!(sample / 16)
            } else {
                json!(sample as f64 / 16.0)
            }
        };
        let windows = prep
            .windows_16k
            .iter()
            .enumerate()
            .map(|(i, &(start, end))| {
                json!({
                    "window":i,"start_sample":start,"end_sample":end,
                    "start_ms":ms(start),"end_ms":ms(end)
                })
            })
            .collect::<Vec<_>>();
        let mut pack = self.lane.clone();
        pack["schema"] = json!("otohane.pack.asr.v1");
        pack["source_sha256"] = json!(input.blob_sha256);
        pack["prepared_pcm_sha256"] = json!(prep.prepared_pcm_sha256);
        pack["prepared_blob_sha256"] = json!(input.prepared_blob_sha256);
        pack["preparation"] = json!(prep);
        pack["windows"] = json!(windows);
        pack["audio_16k"] = json!(AUDIO);
        pack["pack_sha256"] = json!(sha256_hex(serde_json::to_vec(&pack)?));
        let mut template = json!({"schema":RESPONSE,"pack_sha256":pack["pack_sha256"],
            "source_sha256":input.blob_sha256,"prepared_pcm_sha256":prep.prepared_pcm_sha256,
            "windows":windows});
        for row in template["windows"].as_array_mut().expect("window array") {
            row["text"] = Value::Null;
        }
        Ok((pack, template))
    }

    pub(crate) fn load(&self, input: &ObservationInput) -> io::Result<(Value, RawTranscript)> {
        let response = otohane_persistence::strict_json_loads(fs::read(&self.path)?)?;
        self.validate(input, response)
    }

    fn validate(
        &self,
        input: &ObservationInput,
        mut response: Value,
    ) -> io::Result<(Value, RawTranscript)> {
        let (_, expected) = self.documents(input)?;
        let mut windows = Vec::new();
        for row in response["windows"]
            .as_array_mut()
            .ok_or_else(|| invalid("missing ASR windows"))?
        {
            if !row["text"].is_string() {
                return Err(invalid("every ASR window requires text"));
            }
            let text = row["text"].take();
            windows.push(json!({"window":row["window"],"start_sample":row["start_sample"],"end_sample":row["end_sample"],"text":text}));
        }
        if response != expected {
            return Err(invalid(
                "ASR response does not match source, preparation or windows",
            ));
        }
        let descriptor = json!({"provider":"external","model":RESPONSE,"language":"ja",
            "transcript_sha256":sha256_hex(serde_json::to_vec(&windows)?)});
        let prep = &input.preparation;
        let raw = RawTranscript::from_document(json!({
            "schema":TRANSCRIPT_SCHEMA,"cloud_asr":descriptor,"preparation":prep,
            "source_sample_rate":prep.source_sample_rate,"source_frames":prep.source_frames,
            "audio_prep":{"input16k_sha256":input.prepared_blob_sha256,"filter":prep.filter,
                "ffmpeg_sha256":prep.ffmpeg_sha256,"prepared_pcm_sha256":prep.prepared_pcm_sha256,
                "samples_16k":prep.samples_16k,"window_policy":prep.window_policy},
            "windows":windows
        }))
        .map_err(invalid)?;
        Ok((descriptor, raw))
    }
}

pub(crate) fn ffmpeg() -> io::Result<PathBuf> {
    if let Some(path) = std::env::var_os("OTOHANE_PERCEPTION_FFMPEG").filter(|p| !p.is_empty()) {
        return Ok(path.into());
    }
    setup::local_ffmpeg().map_err(invalid)
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let base = cursor.value().ok_or_else(|| invalid(HELP))?;
    let (mut track, mut speaker, mut out) = (None, None, None);
    while let Some(flag) = cursor.next() {
        let slot = match flag {
            "--track" => &mut track,
            "--speaker" => &mut speaker,
            "--out" => &mut out,
            "--json" => continue,
            _ => return Err(invalid(HELP)),
        };
        if slot
            .replace(cursor.value().ok_or_else(|| invalid(HELP))?)
            .is_some()
        {
            return Err(invalid(format!("duplicate {flag}")));
        }
    }
    let id = track.ok_or_else(|| invalid(HELP))?;
    let out = Path::new(out.ok_or_else(|| invalid(HELP))?);
    let work = Work::load(&fs::canonicalize(base)?)?;
    let track = work
        .tracks
        .iter()
        .find(|t| t.name == id)
        .ok_or_else(|| invalid("unknown track"))?;
    let lanes = track.lanes();
    let lane = lanes
        .iter()
        .find(|l| match speaker {
            None => lanes.len() == 1,
            Some(s) => l.speaker.as_deref() == Some(s),
        })
        .ok_or_else(|| invalid("missing or unknown --speaker"))?;
    let source = &lane.audio.edit;
    let info = sound_info(source).map_err(invalid)?;
    let prepared = prepare_observation_input(
        source,
        &hash_path(source)?.to_hex(),
        info.samplerate as u64,
        info.frames as u64,
        &ffmpeg()?,
        &resolve_temp_root(None)?,
    )
    .map_err(invalid)?;
    let (pack, template) = Response::new(PathBuf::new(), &work, lane).documents(&prepared.input)?;
    let out = verify_pack::pack_destination(out, None)?;
    let files = [
        ("pack.json", serde_json::to_vec_pretty(&pack)?),
        (
            "response.template.json",
            serde_json::to_vec_pretty(&template)?,
        ),
    ];
    if out.try_exists()? {
        if !out.symlink_metadata()?.is_dir()
            || fs::read_dir(&out)?.count() != 3
            || !out.join(AUDIO).symlink_metadata()?.is_file()
            || hash_path(&out.join(AUDIO))?.to_hex() != prepared.input.prepared_blob_sha256
            || files.iter().any(|(name, bytes)| {
                let path = out.join(name);
                !path.symlink_metadata().is_ok_and(|m| m.is_file())
                    || fs::read(path).as_ref().ok() != Some(bytes)
            })
        {
            return Err(invalid("existing ASR pack differs"));
        }
    } else {
        publish_directory(&out, |stage| {
            otohane_io::filesystem::clone_or_copy(
                &prepared.wav_path,
                &stage.join(AUDIO),
                otohane_persistence::CopyStrategy::Auto,
            )?;
            for (name, bytes) in files {
                fs::write(stage.join(name), bytes)?;
            }
            Ok(())
        })?;
    }
    Ok(
        json!({"schema":pack["schema"],"pack":out,"pack_sha256":pack["pack_sha256"],"windows":prepared.input.preparation.windows_16k.len()}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use otohane_perception::observation_windows::{
        ObservationPreparation, FILTER_MONO, PREPARATION_SCHEMA, WINDOW_POLICY,
    };

    #[test]
    fn asr_pack_is_repeatable_and_rejects_changed_files() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let audio = dir.join("edit.wav");
        let mut bytes = otohane_audio::output::wav::float_wave_header(1, 48000, 48000).unwrap();
        bytes.resize(bytes.len() + 4 * 48000, 0);
        fs::write(&audio, bytes).unwrap();
        fs::write(dir.join("script.txt"), "あ。").unwrap();
        let yaml = dir.join("otohane.yaml");
        fs::write(&yaml,"work_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav}\n").unwrap();
        let out = dir.join("pack");
        let mut args = vec![
            dir.display().to_string(),
            "--track".into(),
            "Tr1".into(),
            "--out".into(),
            out.display().to_string(),
        ];
        let first = run(&args).unwrap();
        assert_eq!(first, run(&args).unwrap());
        let manifest: Value =
            serde_json::from_slice(&fs::read(out.join("pack.json")).unwrap()).unwrap();
        assert_eq!(manifest["windows"][0]["end_sample"], 16000);
        assert_eq!(
            manifest["prepared_blob_sha256"],
            hash_path(&out.join(AUDIO)).unwrap().to_hex()
        );
        fs::write(out.join(AUDIO), b"changed").unwrap();
        assert!(run(&args).is_err());
        assert_eq!(fs::read(out.join(AUDIO)).unwrap(), b"changed");
        fs::write(dir.join("script.yaml"), "lines: []").unwrap();
        fs::write(dir.join("other.wav"), fs::read(audio).unwrap()).unwrap();
        fs::write(yaml,"work_id: synthetic\noutput: build\nspeakers: [a,b]\nscript: script.yaml\ntracks:\n  - track: Tr1\n    voices:\n      a: {edit: edit.wav, reference_lufs: -24}\n      b: {edit: other.wav, reference_lufs: -24}\n").unwrap();
        args[4] = dir.join("voice").display().to_string();
        assert!(run(&args).is_err());
        args.extend(["--speaker".into(), "a".into()]);
        assert_ne!(first["pack_sha256"], run(&args).unwrap()["pack_sha256"]);
    }

    #[test]
    fn external_windows_bind_audio_lane_and_replay() {
        let input = ObservationInput {
            blob_sha256: "a".repeat(64),
            prepared_blob_sha256: "b".repeat(64),
            preparation: ObservationPreparation {
                schema: PREPARATION_SCHEMA.into(),
                source_frames: 384001,
                source_sample_rate: 16000,
                samples_16k: 384001,
                prepared_pcm_sha256: "c".repeat(64),
                ffmpeg_sha256: "d".repeat(64),
                filter: FILTER_MONO.into(),
                windows_16k: vec![(0, 192000), (192000, 384001)],
                windows_source: vec![(0, 192000), (192000, 384001)],
                window_policy: WINDOW_POLICY,
            },
        };
        let mut response = Response {
            path: PathBuf::new(),
            lane: json!({"work_id":"sample","track_id":"Tr1","speaker":"A"}),
        };
        let (_, mut answer) = response.documents(&input).unwrap();
        assert!(response.validate(&input, answer.clone()).is_err());
        answer["windows"][0]["text"] = json!("あ、あ。");
        answer["windows"][1]["text"] = json!("");
        let answer =
            otohane_persistence::strict_json_loads(serde_json::to_vec(&answer).unwrap()).unwrap();
        let (first, _) = response.validate(&input, answer.clone()).unwrap();
        for pointer in [
            "/source_sha256",
            "/prepared_pcm_sha256",
            "/pack_sha256",
            "/windows/0/end_sample",
            "/windows/1/start_ms",
            "/windows/1/window",
        ] {
            let mut bad = answer.clone();
            *bad.pointer_mut(pointer).unwrap() = json!(7);
            assert!(response.validate(&input, bad).is_err());
        }
        let mut missing = answer.clone();
        missing["windows"].as_array_mut().unwrap().pop();
        assert!(response.validate(&input, missing).is_err());
        let mut changed = answer.clone();
        changed["windows"][0]["text"] = json!("あ。");
        assert_ne!(first, response.validate(&input, changed).unwrap().0);
        response.lane["speaker"] = json!("B");
        assert!(response.validate(&input, answer).is_err());
    }
}
