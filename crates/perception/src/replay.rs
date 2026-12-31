use crate::digest::is_sha256_hex;
use crate::{Error, ErrorKind, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{self, Read, Write};
use std::path::Path;
use std::path::PathBuf;

struct VerifiedReplay {
    payload: Vec<u8>,
    provenance: Value,
}

enum Publication {
    Inserted,
    Existing(VerifiedReplay),
}

pub struct ReplayStore {
    root: PathBuf,
}
impl ReplayStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }
    fn path(&self, key: &str) -> Result<PathBuf> {
        if !is_sha256_hex(key) {
            return Err(Error::value("invalid perception cache key"));
        }
        Ok(self.root.join(format!("{key}.json")))
    }
    pub fn restore(&self, key: &str) -> Result<Option<(Vec<u8>, Value)>> {
        Ok(self
            .read_verified(key)?
            .map(|entry| (entry.payload, entry.provenance)))
    }

    fn read_verified(&self, key: &str) -> Result<Option<VerifiedReplay>> {
        let path = self.path(key)?;
        let mut file = match open_replay(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut data = Vec::new();
        file.read_to_end(&mut data)?;
        let corrupt = |reason: &str| {
            Error::new(
                ErrorKind::InvalidPerceptionReplay,
                format!("invalid perception replay {}: {reason}", path.display()),
            )
        };
        let value: Value = serde_json::from_slice(&data).map_err(|_| corrupt("invalid JSON"))?;
        if value["schema"] != "otohane.perception-replay.v1"
            || value["cache_key"] != key
            || !value["provenance"].is_object()
        {
            return Err(corrupt("invalid envelope"));
        }
        let encoded = value["payload_base64"]
            .as_str()
            .ok_or_else(|| corrupt("missing payload"))?;
        let payload = STANDARD
            .decode(encoded)
            .map_err(|_| corrupt("invalid base64 payload"))?;
        if value["payload_sha256"] != format!("{:x}", Sha256::digest(&payload)) {
            return Err(corrupt("payload digest mismatch"));
        }
        Ok(Some(VerifiedReplay {
            payload,
            provenance: value["provenance"].clone(),
        }))
    }
    pub fn publish(&self, key: &str, payload: &[u8], provenance: Value) -> Result<()> {
        if self
            .publish_or_restore(key, payload, provenance)?
            .is_some_and(|first| first != payload)
        {
            return Err(changed_result());
        }
        Ok(())
    }

    pub(crate) fn publish_or_restore(
        &self,
        key: &str,
        payload: &[u8],
        provenance: Value,
    ) -> Result<Option<Vec<u8>>> {
        match self.publish_verified(key, payload, provenance)? {
            Publication::Inserted => Ok(None),
            Publication::Existing(replay) => Ok(Some(replay.payload)),
        }
    }

    fn publish_verified(
        &self,
        key: &str,
        payload: &[u8],
        provenance: Value,
    ) -> Result<Publication> {
        let dest = self.path(key)?;
        if !provenance.is_object() {
            return Err(Error::value("provenance must be an object"));
        }
        if let Some(first) = self.read_verified(key)? {
            return Ok(Publication::Existing(first));
        }
        let envelope = json!({"schema":"otohane.perception-replay.v1", "cache_key":key,
            "payload_sha256":format!("{:x}", Sha256::digest(payload)),
            "payload_base64":STANDARD.encode(payload),"provenance":provenance});
        match publish_replay(&dest, &serde_json::to_vec(&envelope)?) {
            Ok(()) => Ok(Publication::Inserted),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self
                .read_verified(key)?
                .map(Publication::Existing)
                .ok_or_else(|| Error::runtime("perception replay disappeared during publication")),
            Err(error) => Err(error.into()),
        }
    }
}

fn open_replay(path: &Path) -> std::io::Result<std::fs::File> {
    otohane_persistence::open_source(path).map_err(Into::into)
}

fn publish_replay(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    otohane_persistence::durable_mkdirs(parent, 0o700)?;
    otohane_persistence::publish_file(path, |file| Ok(file.write_all(bytes)?), 0o600)
        .map_err(Into::into)
}

pub(crate) fn changed_result() -> Error {
    Error::new(
        ErrorKind::ReplayResultChanged,
        "perception produced a different result under the same cache conditions",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn replay_is_immutable_verified_and_keeps_windows_provenance() {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let store = ReplayStore::new(tmp.path());
        let key = "5bc517610b00cfb104d59c2d58291dbaa09f9c01ee4cf45e8d72db9b443debdf".to_string();
        assert!(store.restore(&key).unwrap().is_none());
        let provenance = json!({"os":"Windows","gpu":"RTX 5090","torch_version":"2.14"});
        store
            .publish(&key, b"observation", provenance.clone())
            .unwrap();
        assert_eq!(
            store.restore(&key).unwrap(),
            Some((b"observation".to_vec(), provenance))
        );
        store
            .publish(&key, b"observation", json!({"os":"Mac"}))
            .unwrap();
        assert_eq!(
            store
                .publish(&key, b"different", json!({"os":"Mac"}))
                .unwrap_err()
                .kind,
            ErrorKind::ReplayResultChanged
        );
        assert_eq!(store.restore(&key).unwrap().unwrap().0, b"observation");
        let path = tmp.path().join(format!("{key}.json"));
        let mut record: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        record["payload_sha256"] = json!("bad");
        std::fs::write(path, serde_json::to_vec(&record).unwrap()).unwrap();
        assert!(store.restore(&key).is_err());
    }

    #[test]
    fn same_key_publishers_keep_one_complete_result() {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        let store = ReplayStore::new(tmp.path());
        let key = "a".repeat(64);
        let start = std::sync::Barrier::new(2);
        let results = std::thread::scope(|scope| {
            ["first", "second"]
                .map(|value| {
                    let (store, key, start) = (&store, &key, &start);
                    scope.spawn(move || {
                        start.wait();
                        store.publish(key, value.as_bytes(), json!({"source":value}))
                    })
                })
                .map(|thread| thread.join().unwrap())
        });
        assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
        assert_eq!(
            results.into_iter().find_map(Result::err).unwrap().kind,
            ErrorKind::ReplayResultChanged
        );
        let (payload, provenance) = store.restore(&key).unwrap().unwrap();
        assert!(payload == b"first" || payload == b"second");
        assert_eq!(provenance["source"].as_str().unwrap().as_bytes(), payload);
    }
}
