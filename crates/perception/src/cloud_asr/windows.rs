use crate::observation_windows::{prepared_pcm_range, ObservationPreparation, PREPARED_PCM_FMT};
use crate::{Error, Result};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{self, BufReader, Read, Seek, Write};
use std::path::Path;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    prepared_blob_sha256: String,
    preparation: ObservationPreparation,
}

fn window_header(bytes: u64, output: &mut impl Write) -> Result<()> {
    let payload = u32::try_from(bytes).map_err(|_| Error::value("window exceeds RIFF limit"))?;
    let riff = payload
        .checked_add(36)
        .ok_or_else(|| Error::value("window exceeds RIFF limit"))?;
    output.write_all(b"RIFF")?;
    output.write_all(&riff.to_le_bytes())?;
    output.write_all(b"WAVEfmt ")?;
    output.write_all(&16u32.to_le_bytes())?;
    output.write_all(&PREPARED_PCM_FMT)?;
    output.write_all(b"data")?;
    output.write_all(&payload.to_le_bytes())?;
    Ok(())
}

/// The caller keeps the output private until the complete blob and PCM hashes verify.
pub fn write_windows(path: &Path, request: impl Read, mut output: impl Write) -> Result<()> {
    let request: Request = serde_json::from_reader(request)?;
    let prep = request.preparation;
    prep.validate()?;
    let mut file = BufReader::new(File::open(path)?);
    let (offset, size) = prepared_pcm_range(&mut file)?;
    if size / 2 != prep.samples_16k {
        return Err(Error::value("prepared PCM length mismatch"));
    }

    file.rewind()?;
    let mut blob = Sha256::new();
    let mut pcm = Sha256::new();
    let mut buffer = [0; 32 * 1024];
    io::copy(&mut (&mut file).take(offset), &mut blob)?;
    for (start, end) in prep.windows_16k {
        let mut bytes = (end - start) * 2;
        window_header(bytes, &mut output)?;
        while bytes > 0 {
            let count = bytes.min(buffer.len() as u64) as usize;
            let block = &mut buffer[..count];
            file.read_exact(block)?;
            blob.update(&*block);
            pcm.update(&*block);
            output.write_all(block)?;
            bytes -= count as u64;
        }
    }
    io::copy(&mut file, &mut blob)?;
    if format!("{:x}", blob.finalize()) != request.prepared_blob_sha256
        || format!("{:x}", pcm.finalize()) != prep.prepared_pcm_sha256
    {
        return Err(Error::value("prepared audio digest mismatch"));
    }
    output.flush()?;
    Ok(())
}
