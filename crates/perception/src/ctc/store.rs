use super::*;
use crate::{emission::EMISSION_SCHEMA, observation::RawEmissions};
use otohane_plan::snapshot::ContentHash;
use std::{
    io::{BufRead, BufReader, Read},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

const ROW_BYTES: usize = CLASSES * size_of::<f32>();

impl Model {
    pub fn infer(
        &self,
        source: &Path,
        work: &Path,
        sha: ContentHash,
        deadline: Instant,
    ) -> io::Result<RawEmissions> {
        let dir = tempfile::tempdir_in(work)?;
        let output = dir.path().join("ctc.f32");
        let mut child = Command::new(env::current_exe()?)
            .arg("--internal-infer-ctc")
            .arg(&self.root)
            .arg(source)
            .arg(&output)
            .env("ORT_DYLIB_PATH", &self.library)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        loop {
            match child.try_wait() {
                Ok(Some(status)) if status.success() => break,
                Ok(Some(status)) => return Err(invalid(format!("CTC worker: {status}"))),
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(25))
                }
                result => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(result
                        .err()
                        .unwrap_or_else(|| io::Error::from(io::ErrorKind::TimedOut)));
                }
            }
        }
        self.read_store(&output, sha)
    }

    pub(super) fn read_store(
        &self,
        path: &Path,
        source_sha256: ContentHash,
    ) -> io::Result<RawEmissions> {
        let mut file = BufReader::new(File::open(path)?);
        let mut line = String::new();
        file.by_ref().take(65536).read_line(&mut line)?;
        let header: Value = serde_json::from_str(&line)?;
        let labels: Vec<String> = serde_json::from_value(header["labels"].clone())?;
        let source_frames: i64 = serde_json::from_value(header["source_frames"].clone())?;
        let count = frames(usize::try_from(source_frames).map_err(invalid)?.div_ceil(3));
        if header["identity"] != self.identity
            || header["frames"] != count
            || count == 0
            || labels.len() != CLASSES
            || labels[0] != "-"
            || labels[1..]
                .iter()
                .map(String::as_str)
                .ne(VOCAB.split_whitespace().skip(1))
            || file.get_ref().metadata()?.len()
                != line.len() as u64 + count as u64 * ROW_BYTES as u64
        {
            return Err(invalid("CTC worker output mismatch"));
        }
        let mut rows = Vec::with_capacity(count);
        let mut hash = Sha256::new();
        let mut bytes = [0; ROW_BYTES];
        for _ in 0..count {
            file.read_exact(&mut bytes)?;
            hash.update(bytes);
            rows.push(
                bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .copied()
                    .map(f32::from_le_bytes)
                    .collect(),
            );
        }
        Ok(RawEmissions {
            schema: EMISSION_SCHEMA.into(),
            labels,
            blank_index: 0,
            rows,
            matrix_sha256: ContentHash::from(<[u8; 32]>::from(hash.finalize())),
            model_sha256: ContentHash::parse_hex(
                self.identity["model_file_digest"]
                    .as_str()
                    .ok_or_else(|| invalid("missing model hash"))?,
            )
            .map_err(invalid)?,
            source_sha256,
            sample_rate: 48000,
            source_frames,
            stride: STRIDE as u32,
            model_sample_rate: 16000,
            worker_identity: self.identity.clone(),
        })
    }
}
