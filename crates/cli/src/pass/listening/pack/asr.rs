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
    pub(crate) fn standalone(path: PathBuf) -> Self {
        Self {
            path,
            lane: json!({"input_kind":"standalone_audio"}),
        }
    }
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
    setup::local_ffmpeg().map_err(invalid)
}

pub(super) fn run(args: &[String]) -> io::Result<Value> {
    let mut cursor = ArgCursor::new(args);
    let base = cursor.value();
    let mut audio = None;
    let mut mp4 = false;
    let (mut track, mut speaker, mut out) = (None, None, None);
    while let Some(flag) = cursor.next() {
        let slot = match flag {
            "--track" => &mut track,
            "--audio" => &mut audio,
            "--mp4" if !mp4 => {
                mp4 = true;
                continue;
            }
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

    let (source, response, out_path) = match (base, track, audio) {
        (None, None, Some(path)) if speaker.is_none() => {
            let out_dir = PathBuf::from(out.ok_or_else(|| invalid(HELP))?);
            (
                PathBuf::from(path),
                Response::standalone(PathBuf::new()),
                out_dir,
            )
        }
        (Some(base), Some(id), None) => {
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
            let out_dir = WorkPaths::from_work(&work)?.resolve_asr_pack_dir(
                &track.name,
                lane.speaker.as_deref(),
                out.map(Path::new),
            );
            (
                lane.audio.edit.clone(),
                Response::new(PathBuf::new(), &work, lane),
                out_dir,
            )
        }
        _ => return Err(invalid(HELP)),
    };
    let source = source.as_path();
    let encoder = ffmpeg()?;
    let info = sound_info(source).map_err(invalid)?;
    let prepared = prepare_observation_input(
        source,
        &hash_path(source)?.to_hex(),
        info.samplerate as u64,
        info.frames as u64,
        &encoder,
        &resolve_temp_root()?,
    )
    .map_err(invalid)?;
    let (mut pack, template) = response.documents(&prepared.input)?;
    let out = pack_destination_outside(&out_path, &[])?;
    let template = serde_json::to_vec_pretty(&template)?;
    let movie = "audio_16k.mp4";
    let delivery = |pack: &mut Value, path: &Path, seconds: f64| -> io::Result<()> {
        pack["mp4"] = json!(movie);
        pack["mp4_sha256"] = json!(hash_path(path)?.to_hex());
        pack["mp4_duration_seconds"] = json!(seconds);
        Ok(())
    };
    if out.try_exists()? {
        let regular = |name: &str| out.join(name).symlink_metadata().is_ok_and(|m| m.is_file());
        if !out.symlink_metadata()?.is_dir()
            || fs::read_dir(&out)?.count() != 3 + usize::from(mp4)
            || !regular(AUDIO)
            || !regular("pack.json")
            || !regular("response.template.json")
            || (mp4 && !regular(movie))
            || hash_path(&out.join(AUDIO))?.to_hex() != prepared.input.prepared_blob_sha256
            || fs::read(out.join("response.template.json"))? != template
        {
            return Err(invalid("existing ASR pack differs"));
        }
        if mp4 {
            let path = out.join(movie);
            let seconds = super::super::check_duration(
                &encoder,
                &path,
                prepared.input.preparation.samples_16k.div_ceil(16000),
            )?;
            delivery(&mut pack, &path, seconds)?;
        }
        if fs::read(out.join("pack.json"))? != serde_json::to_vec_pretty(&pack)? {
            return Err(invalid("existing ASR pack differs"));
        }
    } else {
        publish_directory(&out, |stage| {
            let wav = stage.join(AUDIO);
            otohane_io::filesystem::clone_or_copy(
                &prepared.wav_path,
                &wav,
                otohane_persistence::CopyStrategy::Auto,
            )?;
            if mp4 {
                let path = stage.join(movie);
                delivery(&mut pack, &path, encode_wav_mp4(&encoder, &wav, &path)?)?;
            }
            fs::write(stage.join("response.template.json"), template)?;
            fs::write(stage.join("pack.json"), serde_json::to_vec_pretty(&pack)?)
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
        fs::write(&yaml,"schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: edit.wav}\n").unwrap();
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
        fs::write(
            dir.join("script.yaml"),
            "schema: otohane.script.v1\nvariant: recording\ncast: {a: {}, b: {}}\ntimeline: []\n",
        )
        .unwrap();
        fs::write(dir.join("other.wav"), fs::read(audio).unwrap()).unwrap();
        fs::write(yaml,"schema: otohane.work.v1\nwork_id: synthetic\noutput: build\ncast: {a: {name: A}, b: {name: B}}\nscript: script.yaml\ntracks:\n  - id: Tr1\n    voices:\n      a: {edit: edit.wav, reference_lufs: -24}\n      b: {edit: other.wav, reference_lufs: -24}\n").unwrap();
        args[4] = dir.join("voice").display().to_string();
        assert!(run(&args).is_err());
        args.extend(["--speaker".into(), "a".into()]);
        assert_ne!(first["pack_sha256"], run(&args).unwrap()["pack_sha256"]);
    }

    #[test]
    fn standalone_delivery_preserves_response_across_second_boundaries() {
        let temp = tempfile::tempdir().unwrap();
        for frames in [15999, 16000, 16001] {
            let dir = temp.path().join(frames.to_string());
            fs::create_dir(&dir).unwrap();
            let audio = dir.join("final.wav");
            let mut bytes =
                otohane_audio::output::wav::float_wave_header(1, 16000, frames).unwrap();
            bytes.resize(bytes.len() + 4 * frames as usize, 0);
            fs::write(&audio, bytes).unwrap();
            let wav = dir.join("wav");
            let out = dir.join("movie");
            let mut args = vec![
                "--audio".into(),
                audio.display().to_string(),
                "--out".into(),
                wav.display().to_string(),
            ];
            let first = run(&args).unwrap();
            args.push("--mp4".into());
            assert!(run(&args).is_err());
            args[3] = out.display().to_string();
            let second = run(&args).unwrap();
            assert_eq!(second, run(&args).unwrap());
            assert_eq!(first["pack_sha256"], second["pack_sha256"]);
            assert_eq!(
                fs::read(wav.join("response.template.json")).unwrap(),
                fs::read(out.join("response.template.json")).unwrap()
            );
            assert!(run(&args[..4]).is_err());
            let manifest = out.join("pack.json");
            let original = fs::read(&manifest).unwrap();
            let mut pack: Value = serde_json::from_slice(&original).unwrap();
            assert_eq!(pack["input_kind"], "standalone_audio");
            assert!(pack.get("track_id").is_none() && pack.get("work_id").is_none());
            assert_eq!(
                pack["mp4_duration_seconds"],
                if frames > 16000 { 2.0 } else { 1.0 }
            );
            pack["mp4_duration_seconds"] = json!(9.0);
            fs::write(&manifest, serde_json::to_vec_pretty(&pack).unwrap()).unwrap();
            assert!(run(&args).is_err());
            fs::write(&manifest, original).unwrap();
            let movie = out.join("audio_16k.mp4");
            let mut bytes = fs::read(&movie).unwrap();
            bytes.extend(b"extra");
            fs::write(&movie, &bytes).unwrap();
            assert!(run(&args).is_err());
            #[cfg(unix)]
            {
                let target = dir.join("copy.mp4");
                fs::write(&target, &bytes[..bytes.len() - 5]).unwrap();
                fs::remove_file(&movie).unwrap();
                #[expect(clippy::disallowed_methods, reason = "Create the symlink under test")]
                std::os::unix::fs::symlink(target, movie).unwrap();
                assert!(run(&args).is_err());
            }
        }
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
        let standalone = Response::standalone(PathBuf::new());
        assert!(standalone.validate(&input, answer.clone()).is_err());
        let (_, mut final_answer) = standalone.documents(&input).unwrap();
        final_answer["windows"] = answer["windows"].clone();
        assert!(standalone.validate(&input, final_answer.clone()).is_ok());
        assert!(response.validate(&input, final_answer).is_err());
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
