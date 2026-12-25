use ort::{session::Session, value::TensorRef};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::VecDeque,
    env,
    ffi::OsString,
    fs::{self, File},
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

mod audio;
mod store;
#[cfg(test)]
mod tests;

const CORE: usize = 480000;
const CONTEXT: usize = 80000;
const STRIDE: usize = 320;
const CLASSES: usize = 48;
const VOCAB: &str = "PAD UNK SOS EOS a i u e o I U k g s z t d n h b p m y r w f j v N cl sh ch ts ky gy hy by py my ny ry fy ty dy kw gw pau sil";

fn invalid(reason: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.to_string())
}

fn digest(path: &Path) -> io::Result<String> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(format!("{:x}", hash.finalize()))
}

pub struct Model {
    root: PathBuf,
    library: PathBuf,
    pub identity: Value,
}

impl Model {
    pub fn load(root: PathBuf) -> io::Result<Self> {
        let manifest: Value = serde_json::from_slice(&fs::read(root.join("model-manifest.json"))?)?;
        let sha = digest(&root.join("model.onnx"))?;
        let library = PathBuf::from(
            env::var_os("ORT_DYLIB_PATH")
                .unwrap_or_else(|| root.join(crate::setup::ORT_LIBRARY).into_os_string()),
        )
        .canonicalize()?;
        let runtime = digest(&library)?;
        if manifest["revision"] != crate::setup::CTC_MODEL_REVISION
            || manifest["precision"] != "fp32"
            || manifest["output"] != "logits"
            || manifest["stride"] != STRIDE
            || manifest["sha256"] != sha
            || manifest["vocab"].as_object().map(|v| v.len()) != Some(CLASSES)
            || VOCAB
                .split_whitespace()
                .enumerate()
                .any(|(i, k)| manifest["vocab"][k] != i)
        {
            return Err(invalid("invalid Beatrice v4 ONNX manifest or digest"));
        }
        let identity = json!({
            "name":"prj-beatrice/japanese-hubert-base-phoneme-ctc-v4","model_file_digest":sha,
            "runtime_os_build":format!("ort/{runtime};{};{}",env::consts::OS,env::consts::ARCH),
            "device":"cpu","precision":"fp32","dtype":"float32","batch_size":1,"deterministic_algorithms":true,"threads":4,
            "attention_backend":"ort-cpu","execution_version":format!("beatrice-ort-v1/{runtime}"),
            "batch_policy":"single-window","normalization_dtype":"float32","log_softmax_dtype":"float32","emission_dtype":"float32",
            "core_frames_16k":CORE,"context_frames_16k":CONTEXT,"stride_frames_16k":STRIDE,"receptive_field_frames_16k":400,
            "chunk_ownership":"global-frame-start-half-open-core-v1","resampler":"polyphase-3:kaiser(5.0):constant",
            "star_emission":false,"framewise_gap_evidence":false
        });
        Ok(Self {
            root,
            library,
            identity,
        })
    }
}

// PyTorch CPU's four-lane reduction order matters for ties between near-silent blanks.
fn log_softmax(row: &[f32; CLASSES]) -> [f32; CLASSES] {
    let max = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let mut lanes = [0.0; 4];
    for (i, value) in row.iter().enumerate() {
        lanes[i % 4] += (value - max).exp();
    }
    let [a, b, c, d] = lanes;
    let log_sum = ((a + c) + (b + d)).ln();
    row.map(|value| (value - max) - log_sum)
}

fn frames(samples: usize) -> usize {
    samples.saturating_sub(400 - STRIDE) / STRIDE
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> io::Result<()> {
    let (Some(root), Some(source), Some(out), None) =
        (args.next(), args.next(), args.next(), args.next())
    else {
        return Err(invalid("expected model directory, source WAV and output"));
    };
    let parent = std::thread::spawn(|| io::copy(&mut io::stdin(), &mut io::sink()));
    let model = Model::load(root.into())?;
    let mut input = audio::Audio::open(Path::new(&source))?;
    let total = frames(input.samples);
    if total == 0 {
        return Err(invalid("audio shorter than CTC receptive field"));
    }
    let environment = ort::init_from(&model.library)
        .map_err(invalid)?
        .with_telemetry(false)
        .build()
        .map_err(invalid)?;
    let mut session = Session::builder(&environment)
        .map_err(invalid)?
        .with_auto_device(ort::session::builder::AutoDevicePolicy::PreferCPU)
        .map_err(invalid)?
        .with_optimization_level(ort::session::builder::GraphOptimizationLevel::Level2)
        .map_err(invalid)?
        .with_memory_pattern(false)
        .map_err(invalid)?
        .with_intra_threads(4)
        .map_err(invalid)?
        .with_deterministic_compute(true)
        .map_err(invalid)?
        .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(false).build()])
        .map_err(invalid)?
        .commit_from_file(model.root.join("model.onnx"))
        .map_err(invalid)?;
    let mut output = BufWriter::new(File::create_new(out)?);
    let mut labels: Vec<_> = VOCAB.split_whitespace().collect();
    labels[0] = "-";
    let width = labels.len();
    writeln!(
        output,
        "{}",
        json!({"identity":model.identity,"labels":labels,"source_frames":input.frames,"frames":total})
    )?;
    let mut ring = VecDeque::with_capacity(CORE + 2 * CONTEXT);
    let mut base = 0;
    for first in (0..total).step_by(CORE / STRIDE) {
        if parent.is_finished() {
            return Err(invalid("CTC parent exited"));
        }
        let last = total.min(first + CORE / STRIDE);
        let start = (first * STRIDE).saturating_sub(CONTEXT);
        let end = input.samples.min(last * STRIDE + CONTEXT);
        ring.drain(..start - base);
        base = start;
        input.fill(&mut ring, end - start)?;
        let window = audio::normalize(&ring);
        let tensor =
            TensorRef::from_array_view(([1, window.len()], window.as_slice())).map_err(invalid)?;
        let results = session.run(ort::inputs![tensor]).map_err(invalid)?;
        let (shape, values) = results
            .get("logits")
            .ok_or_else(|| invalid("missing logits"))?
            .try_extract_tensor::<f32>()
            .map_err(invalid)?;
        if **shape != [1, frames(window.len()) as i64, width as i64] {
            return Err(invalid("invalid CTC shape"));
        }
        let core = &values[(first - start / STRIDE) * width..(last - start / STRIDE) * width];
        for row in core.as_chunks::<CLASSES>().0 {
            for value in log_softmax(row) {
                if !value.is_finite() || value > 0. {
                    return Err(invalid("invalid log probability"));
                }
                output.write_all(&value.to_le_bytes())?;
            }
        }
    }
    output.flush()
}
