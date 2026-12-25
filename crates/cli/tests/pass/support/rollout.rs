use std::{fs, path::Path};

use base64::{engine::general_purpose::STANDARD, Engine};
use otohane_io::audio::AudioReader;
use serde_json::{json, Value};

const RETURN_RATE: u32 = 24_000;
const KEPT: usize = 400;

/// A synthetic session in the two-layer shape agents record: the tool result keeps an
/// abbreviated copy of the audio and the enclosing call output carries the delivered WAV.
pub(crate) struct Rollout {
    lines: Vec<Value>,
    calls: usize,
}

pub(crate) struct View<'a> {
    pub name: &'a str,
    pub window: [f64; 2],
    pub wav: Vec<u8>,
}

pub(crate) fn returned_wav(media: &Path, [start, end]: [f64; 2]) -> Vec<u8> {
    let mut reader = AudioReader::open(media).unwrap();
    let info = reader.info();
    let channels = info.channels as usize;
    let step = (info.sample_rate / RETURN_RATE) as usize;
    let at = |seconds: f64| (seconds * f64::from(info.sample_rate)).round() as u64;
    let (first, last) = (at(start), at(end).min(info.frames));
    reader.seek_frame(first).unwrap();
    let mut samples = vec![0.0; (last - first) as usize * channels];
    let mut filled = 0;
    while filled < samples.len() {
        let frames = reader.read_frames(&mut samples[filled..]).unwrap();
        assert!(frames > 0);
        filled += frames * channels;
    }
    let mono: Vec<i16> = samples
        .chunks_exact(channels * step)
        .map(|frame| {
            let level = frame[..channels].iter().sum::<f64>() / channels as f64;
            (level * 32_767.0).round() as i16
        })
        .collect();
    pcm16(&mono)
}

pub(crate) fn pcm16(samples: &[i16]) -> Vec<u8> {
    let size = samples.len() as u32 * 2;
    let mut wav = b"RIFF".to_vec();
    wav.extend((36 + size).to_le_bytes());
    wav.extend(b"WAVEfmt \x10\0\0\0\x01\0\x01\0");
    wav.extend(RETURN_RATE.to_le_bytes());
    wav.extend((RETURN_RATE * 2).to_le_bytes());
    wav.extend(b"\x02\0\x10\0data");
    wav.extend(size.to_le_bytes());
    wav.extend(samples.iter().flat_map(|sample| sample.to_le_bytes()));
    wav
}

fn abbreviated(data: &str) -> String {
    let omitted = data.len() - 2 * KEPT;
    let (prefix, rest) = data.split_at(KEPT);
    let (_, suffix) = rest.split_at(omitted);
    format!("{prefix}…{omitted} chars truncated…{suffix}")
}

impl Rollout {
    pub(crate) fn new(session: &str, model: &str) -> Self {
        Self {
            lines: vec![
                json!({"type":"session_meta","payload":{"id":session}}),
                json!({"type":"turn_context","payload":{"model":model}}),
            ],
            calls: 0,
        }
    }

    fn event(&mut self, item: Value) {
        self.lines
            .push(json!({"type":"event_msg","payload":{"type":"item_completed","item":item}}));
    }

    fn tool(&mut self, tool: &str, arguments: Value, result: Value) {
        let failed = result["isError"] == true;
        self.calls += 1;
        self.event(json!({
            "type":"McpToolCall","id":format!("item-{}", self.calls),"server":"codex_apps",
            "tool":format!("video_understanding.{tool}"),"arguments":arguments,"result":result,
            "status":if failed { "failed" } else { "completed" },
        }));
    }

    fn script(&mut self, body: impl FnOnce(&mut Self) -> Vec<Value>) {
        let call = format!("call-{}", self.calls);
        self.lines.push(json!({"type":"response_item","payload":{
            "type":"custom_tool_call","call_id":call,"name":"exec","input":"view"}}));
        let mut output = vec![json!({"type":"input_text","text":"Script completed"})];
        output.extend(body(self));
        self.lines.push(json!({"type":"response_item","payload":{
            "type":"custom_tool_call_output","call_id":call,"output":output}}));
    }

    pub(crate) fn metadata(&mut self, name: &str, duration_seconds: f64) {
        self.script(|log| {
            let info = json!({"has_audio":true,"source_ref":format!("ref:{name}"),
                "duration_seconds":duration_seconds});
            log.tool(
                "get_metadata",
                json!({"path":name}),
                json!({"content":[{"type":"text","text":info.to_string()}],
                    "structuredContent":info,"isError":false}),
            );
            vec![]
        });
    }

    pub(crate) fn rate_limited(&mut self, name: &str, [start, end]: [f64; 2]) {
        self.script(|log| {
            log.tool(
                "video_view",
                json!({"source_ref":format!("ref:{name}"),"start":start,"end":end}),
                json!({"content":[{"type":"text","text":"rate limited"}],
                    "structuredContent":{"error":{"code":"rate_limited"}},"isError":true}),
            );
            vec![]
        });
    }

    pub(crate) fn views(&mut self, views: &[View<'_>]) {
        self.script(|log| {
            for view in views {
                let [start, end] = view.window;
                let inner = json!({"content":[
                    {"type":"text","text":format!("Audio [{start:.3}s, {end:.3}s]")},
                    {"type":"audio","mimeType":"audio/wav",
                     "data":abbreviated(&STANDARD.encode(&view.wav))}
                ]});
                let nested = format!("{{\"content\":{}}}", inner["content"]);
                log.tool(
                    "video_view",
                    json!({"source_ref":format!("ref:{}", view.name),"start":start,"end":end,
                        "modalities":["audio"]}),
                    json!({"content":[{"type":"text","text":nested}],"isError":false}),
                );
            }
            views.iter().map(|view| delivered(&view.wav)).collect()
        });
    }

    pub(crate) fn listen(&mut self, name: &str, media: &Path, windows: &[[f64; 2]]) {
        for &window in windows {
            self.views(&[View {
                name,
                window,
                wav: returned_wav(media, window),
            }]);
        }
    }

    pub(crate) fn compacted(&mut self) {
        self.lines
            .push(json!({"type":"event_msg","payload":{"type":"context_compacted"}}));
    }

    pub(crate) fn answer(&mut self, body: &str) {
        self.event(json!({"type":"AgentMessage","phase":"final_answer",
            "content":[{"type":"Text","text":body}]}));
    }

    pub(crate) fn edit_outputs(&mut self, mut edit: impl FnMut(&mut Vec<Value>)) {
        for line in &mut self.lines {
            if line["payload"]["type"] == "custom_tool_call_output" {
                edit(line["payload"]["output"].as_array_mut().unwrap());
            }
        }
    }

    pub(crate) fn save(&self, path: impl AsRef<Path>) {
        let lines: Vec<_> = self.lines.iter().map(Value::to_string).collect();
        fs::write(path, lines.join("\n")).unwrap();
    }
}

pub(crate) fn delivered(wav: &[u8]) -> Value {
    json!({"type":"input_audio",
        "audio_url":format!("data:audio/wav;base64,{}", STANDARD.encode(wav))})
}
