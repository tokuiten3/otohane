use std::{
    fs,
    io::{self, Write},
    path::Path,
};

use otohane_io::filesystem::publish_file;

use crate::pass::transcript::{TranscriptDocument, FILE};

pub(super) fn publish(out: &Path, document: &TranscriptDocument) -> io::Result<std::path::PathBuf> {
    let bytes = document.to_bytes()?;
    fs::create_dir_all(out)?;
    let path = out.join(FILE);
    match publish_file(&path, |file| file.write_all(&bytes)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            let existing = crate::pass::read(&path)?;
            if existing != bytes {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "published transcript differs from the expected bytes",
                ));
            }
        }
        Err(error) => return Err(error),
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::publish;
    use crate::pass::transcript::{
        AlignmentMode, TranscriptDocument, TranscriptProvenance, TranscriptScript,
        TranscriptSource, UnplacedReason, SCHEMA,
    };

    fn document() -> TranscriptDocument {
        TranscriptDocument {
            schema: SCHEMA.into(),
            source: TranscriptSource {
                role: "finished_audio".into(),
                sha256: "a".repeat(64),
                sample_rate: 48_000,
                channels: 2,
                frames: 48_000,
            },
            script: TranscriptScript {
                sha256: "b".repeat(64),
            },
            provenance: TranscriptProvenance {
                method: "otohane.finished-dialogue.v1".into(),
                snapshot_sha256: "c".repeat(64),
                asr_observation_id: "recorded-asr".into(),
                alignment_mode: AlignmentMode::CoarseOnly,
                asr_method_id: None,
                asr_method_sha256: None,
                g2p_dictionary_sha256: None,
            },
            coverage_frames: vec![[0, 48_000]],
            unplaced_ranges: None,
            rows: vec![],
            script_lines: vec![],
            unplaced: vec![],
            summary: crate::pass::transcript::TranscriptSummary {
                timed_rows: 0,
                matched_rows: 0,
                unbound_rows: 0,
                ambiguous_rows: 0,
                positioned_script_lines: 0,
                unpositioned_script_lines: 0,
            },
        }
    }

    #[test]
    fn publish_is_idempotent_and_protects_existing_content() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("transcript");
        let first = publish(&out, &document()).unwrap();
        assert!(first.is_file());
        let again = publish(&out, &document()).unwrap();
        assert_eq!(first, again);

        let mut changed = document();
        changed.unplaced = vec![crate::pass::transcript::UnplacedText {
            asr_index: None,
            text: "別の内容".into(),
            window_frames: [0, 1],
            reason: UnplacedReason::Unaligned,
        }];
        assert!(publish(&out, &changed).is_err());
    }
}
