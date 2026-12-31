use super::cli_args::{ArgCursor, FlagError};
use crate::util::invalid;
use otohane_audio::output::wav::{append_pcm24, pcm24_wave_header, riff_padding};
use otohane_dsp::{fade, loop_seam, loudness, spectrum, true_peak};
use otohane_io::{audio::AudioReader, filesystem::publish_file, se::seconds_to_frame};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io::{self, Write},
    path::Path,
};

pub(super) const HELP: &str = "audio: WAVの帯域・音量計測、候補との差分、区間抽出、ループ境界の検査。秒指定は終了位置を含まず、最寄りのフレームに丸めます。出力は新規PCM24。
  otohane audio inspect WAV [--json]
  otohane audio compare --reference WAV --candidate WAV [--json]
  otohane audio trim WAV --start SEC --end SEC --out WAV [--fade-in SEC] [--fade-out SEC] [--json]
  otohane audio loop-check WAV [--json]";

pub(super) fn options<'a>(
    args: &'a [String],
    allowed: &[&str],
) -> io::Result<BTreeMap<&'a str, &'a str>> {
    ArgCursor::new(args)
        .options(allowed)
        .map_err(|err| match err {
            FlagError::Unknown(k) => invalid(format!("未対応の引数 {k}")),
            FlagError::Duplicate(k) => invalid(format!("引数の重複 {k}")),
            FlagError::MissingValue(k) => invalid(format!("値が必要です {k}")),
        })
}
pub(super) fn required<'a>(opts: &BTreeMap<&str, &'a str>, key: &str) -> io::Result<&'a str> {
    opts.get(key)
        .copied()
        .ok_or_else(|| invalid(format!("{key} が必要です")))
}
pub(super) struct Clip {
    samples: Vec<f64>,
    channels: usize,
    rate: u32,
}
impl Clip {
    pub(super) fn open(path: &Path) -> io::Result<Self> {
        let mut reader = AudioReader::open(path)?;
        let info = reader.info();
        if !matches!(info.channels, 1 | 2)
            || !(8000..=384000).contains(&info.sample_rate)
            || info.frames == 0
            || info.frames > 32_000_000 / u64::from(info.channels)
        {
            return Err(invalid(
                "8–384 kHz、モノまたはステレオ、1フレーム以上3200万サンプル以下のWAVが必要です",
            ));
        }
        let channels = info.channels as usize;
        let mut samples = vec![0.0; info.frames as usize * channels];
        if reader.read_frames(&mut samples)? != info.frames as usize
            || samples.iter().any(|v| v.abs() > f64::from(f32::MAX))
        {
            return Err(invalid("WAVデータが不正です"));
        }
        Ok(Self {
            samples,
            channels,
            rate: info.sample_rate,
        })
    }
    fn frames(&self) -> usize {
        self.samples.len() / self.channels
    }
    fn inspect(&self) -> io::Result<Value> {
        let x = &self.samples;
        let ch = self.channels;
        let rate = self.rate;
        let mut power = [0.0; 2];
        let mut cross = 0.0;
        let mut peak = 0.0_f64;
        for frame in x.chunks_exact(ch) {
            for (i, v) in frame.iter().enumerate() {
                power[i] += v * v;
                peak = peak.max(v.abs());
            }
            if ch == 2 {
                cross += frame[0] * frame[1];
            }
        }
        let rms = ((power[0] + power[1]) / x.len() as f64).sqrt();
        let stereo = power[0] > 0.0 && power[1] > 0.0;
        let db = |v: f64| (v > 0.0 && v.is_finite()).then(|| 20.0 * v.log10());
        let tp = true_peak::true_peak_8x_with(x, ch, f64::MAX, |_, _, _| {})
            .map_err(invalid)?
            .into_iter()
            .fold(0.0, f64::max);
        let lufs = loudness::measure_blocks([x.as_slice()], &[1.0; 2][..ch], rate)
            .map_err(invalid)?
            .integrated_lufs;
        let mut metrics = json!({"peak_dbfs":db(peak),"rms_dbfs":db(rms),"crest_db":db(peak/rms),"true_peak_dbtp":db(tp),"integrated_lufs":lufs,
            "right_minus_left_db":stereo.then(||10.0*(power[1]/power[0]).log10()),
            "lr_correlation":stereo.then(||cross/(power[0]*power[1]).sqrt())});
        for (bounds, value) in spectrum::EDGES
            .windows(2)
            .zip(spectrum::relative_bands(x, ch, rate))
        {
            metrics[format!("band_{}_{}_relative_db", bounds[0], bounds[1])] = json!(value);
        }
        Ok(
            json!({"schema":"otohane.audio-inspect.v1","frames":self.frames(),"duration_s":self.frames() as f64/f64::from(rate),"sample_rate":rate,"channels":ch,"reference_hz":[300,1000],"metrics":metrics}),
        )
    }
    fn trim(&self, args: &[String]) -> io::Result<Value> {
        let opts = options(
            args,
            &["--start", "--end", "--fade-in", "--fade-out", "--out"],
        )?;
        let frame = |v: &str| usize::try_from(seconds_to_frame(v, self.rate)?).map_err(invalid);
        let start = frame(required(&opts, "--start")?)?;
        let end = frame(required(&opts, "--end")?)?;
        let out = Path::new(required(&opts, "--out")?);
        if start >= end || end > self.frames() {
            return Err(invalid("切り出し範囲が不正です"));
        }
        let n = end - start;
        let gains = fade::envelope(
            n,
            frame(opts.get("--fade-in").unwrap_or(&"0"))?,
            frame(opts.get("--fade-out").unwrap_or(&"0"))?,
            0,
            n,
            fade::FadeLaw::Linear,
        )
        .map_err(invalid)?;
        let ch = self.channels;
        let data = &self.samples[start * ch..end * ch];
        if data.iter().any(|v| v.abs() > 1.0) {
            return Err(invalid("PCM24の範囲を超えています"));
        }
        publish_file(out, |f| {
            f.write_all(&pcm24_wave_header(n as u64, self.rate, ch as u16)?)?;
            let mut bytes = Vec::new();
            for (chunk, env) in data.chunks(4096 * ch).zip(gains.chunks(4096)) {
                bytes.clear();
                for (row, g) in chunk.chunks_exact(ch).zip(env) {
                    let pair = [row[0] * g, row[ch - 1] * g];
                    append_pcm24(&pair[..ch], &mut bytes);
                }
                f.write_all(&bytes)?;
            }
            f.write_all(riff_padding(data.len() as u64 * 3))
        })?;
        Ok(
            json!({"schema":"otohane.audio-trim.v1","out":out,"start_frame":start,"end_frame":end,"frames":n,"sample_rate":self.rate,"channels":ch}),
        )
    }
    fn seam(&self) -> io::Result<Value> {
        let r =
            loop_seam::inspect_samples(&self.samples, self.channels, self.rate, 0, self.frames())
                .map_err(invalid)?;
        let findings = r
            .findings
            .iter()
            .map(|f| json!({"code":f.code,"message":f.message}))
            .collect::<Vec<_>>();
        let (proposal, note) = match r.proposal {
            Some(Ok(proposal)) => (Some(proposal), None),
            Some(Err(note)) => (None, Some(note)),
            None => (None, None),
        };
        Ok(
            json!({"schema":"otohane.audio-loop-check.v1","findings":findings,"clean":findings.is_empty(),"proposal_note":note,"proposal":proposal.map(|p|json!({"start_frame":p.source_start_frame,"end_frame":p.source_end_frame,"start_s":p.source_start_s,"end_s":p.source_end_s,"method":p.method.as_str(),"length_ratio":p.length_ratio}))}),
        )
    }
}
pub(super) fn run(args: &[String]) -> io::Result<Value> {
    match args {
        [op, path] if op == "inspect" => Clip::open(Path::new(path))?.inspect(),
        [op, path] if op == "loop-check" => Clip::open(Path::new(path))?.seam(),
        [op, path, rest @ ..] if op == "trim" => Clip::open(Path::new(path))?.trim(rest),
        [op, rest @ ..] if op == "compare" => {
            let opts = options(rest, &["--reference", "--candidate"])?;
            let inspect = |key| Clip::open(Path::new(required(&opts, key)?))?.inspect();
            let a = inspect("--reference")?;
            let b = inspect("--candidate")?;
            let mut delta = json!({});
            for (k, v) in a["metrics"]
                .as_object()
                .ok_or_else(|| invalid("計測値なし"))?
            {
                delta[k] = json!(v.as_f64().zip(b["metrics"][k].as_f64()).map(|(x, y)| y - x));
            }
            Ok(json!({
                "schema":"otohane.audio-compare.v1",
                "reference":a, "candidate":b,
                "same_sample_rate":a["sample_rate"]==b["sample_rate"],
                "same_channels":a["channels"]==b["channels"],
                "candidate_minus_reference":delta
            }))
        }
        _ => Err(invalid(HELP)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_silent_mono_has_no_loudness_or_seam_verdict() {
        let clip = Clip {
            samples: vec![0.0; 7],
            rate: 8000,
            channels: 1,
        };
        let report = clip.inspect().unwrap();
        for key in [
            "lr_correlation",
            "integrated_lufs",
            "peak_dbfs",
            "band_300_1000_relative_db",
        ] {
            assert!(report["metrics"][key].is_null());
        }
        assert!(clip.seam().is_err());
    }

    #[test]
    fn loop_check_reports_either_a_proposal_or_the_reason_for_none() {
        let tone = |frames: usize| Clip {
            samples: (0..frames)
                .map(|i| 0.3 * (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin())
                .collect(),
            rate: 48_000,
            channels: 1,
        };
        let check = |clip: Clip| {
            let mut report = clip.seam().unwrap();
            assert!(report["findings"].take().is_array());
            report
        };
        let schema = "otohane.audio-loop-check.v1";
        assert_eq!(
            check(tone(96_000)).to_string(),
            json!({"schema":schema,"findings":null,"clean":true,"proposal_note":null,"proposal":null})
                .to_string()
        );
        assert_eq!(
            check(tone(96_027)).to_string(),
            json!({"schema":schema,"findings":null,"clean":false,"proposal_note":null,"proposal":{"start_frame":8972,"end_frame":92755,"start_s":0.186917,"end_s":1.932396,"method":"sustained","length_ratio":0.872}})
                .to_string()
        );
        assert_eq!(
            check(Clip {
                samples: vec![0.0; 96_000],
                rate: 48_000,
                channels: 1,
            })
            .to_string(),
            json!({"schema":schema,"findings":null,"clean":false,"proposal_note":"直す案なし: 打音が 0 個で打音の周期では決められず、音量の連なりでも、完全な無音を除いた範囲が短すぎて案が無い","proposal":null})
                .to_string()
        );
    }

    #[test]
    fn invalid_fades_and_over_range_pcm_leave_no_output() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("out.wav");
        let mut clip = Clip {
            samples: vec![0.25; 9],
            rate: 8000,
            channels: 1,
        };
        let trim = |c: &Clip, fade_in: &str| {
            c.trim(
                &[
                    "--start",
                    "0",
                    "--end",
                    "0.001125",
                    "--out",
                    path.to_str().unwrap(),
                    "--fade-in",
                    fade_in,
                    "--fade-out",
                    "0.0005",
                ]
                .map(String::from),
            )
        };
        assert!(trim(&clip, "0.000125").is_err());
        assert!(trim(&clip, "0.001").is_err());
        clip.samples[3] = 1.1;
        assert!(trim(&clip, "0").is_err());
        assert!(!path.exists());
        clip.samples[3] = 0.25;
        trim(&clip, "0.00025").unwrap();
        let result = Clip::open(&path).unwrap();
        assert_eq!(result.frames(), 9);
        assert_eq!(result.samples[0], 0.0);
        assert_eq!(result.samples[3], 0.25);
        assert_eq!(result.samples[8], 0.0);
    }
}
