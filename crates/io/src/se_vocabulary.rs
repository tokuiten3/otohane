use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::Path,
};

use otohane_plan::{
    interval::AssetRange, se::SeAsset, se_plan::VocabularyEntry, snapshot::ContentHash,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::{filesystem::open_source, invalid, se::seconds_to_frame};

#[derive(Debug, Deserialize)]
struct Item {
    mode: String,
    patterns: Option<serde::de::IgnoredAny>,
    asset: Option<String>,
    asset_sha256: Option<String>,
    source_start_s: Option<String>,
    source_end_s: Option<String>,
    thing: String,
    action: String,
}

#[derive(Debug, Default)]
pub struct Vocabulary {
    pub(crate) hash: Option<ContentHash>,
    items: BTreeMap<String, Vec<Item>>,
}

impl Vocabulary {
    pub(crate) fn load(catalog: &Path) -> io::Result<Self> {
        #[derive(Deserialize)]
        struct Document {
            schema: String,
            items: Vec<Item>,
        }
        let path = catalog.with_file_name("vocabulary.yaml");
        let mut file = match open_source(&path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        let doc: Document = serde_yaml::from_slice(&bytes).map_err(invalid)?;
        if doc.schema != "biz.se-vocabulary.v1" {
            return Err(invalid("unsupported vocabulary.yaml schema"));
        }
        let mut items = BTreeMap::<_, Vec<_>>::new();
        for item in doc.items {
            if item.mode == "continuous" && item.patterns.is_none() {
                if let Some(id) = &item.asset {
                    items.entry(id.clone()).or_default().push(item);
                }
            }
        }
        Ok(Self {
            hash: Some(ContentHash::from(<[u8; 32]>::from(Sha256::digest(bytes)))),
            items,
        })
    }

    pub fn entries(&self, asset: &SeAsset, hash: ContentHash) -> io::Result<Vec<VocabularyEntry>> {
        let id = asset.media().id();
        let clock = asset.clock();
        let frame =
            |s: &str| i64::try_from(seconds_to_frame(s, clock.rate().hz())?).map_err(invalid);
        let sha = hash.to_hex();
        let mut entries = Vec::new();
        for item in self.items.get(id.as_str()).into_iter().flatten() {
            if item.asset_sha256.as_ref() != Some(&sha) {
                continue;
            }
            if let (Some(from), Some(to)) = (&item.source_start_s, &item.source_end_s) {
                let range =
                    AssetRange::from_values(clock, frame(from)?, frame(to)?).map_err(invalid)?;
                if range.end().value() > asset.media().frames() {
                    return Err(invalid(format!(
                        "vocabulary range outside asset {}",
                        id.as_str()
                    )));
                }
                entries.push(VocabularyEntry {
                    asset_id: id.clone(),
                    content_hash: hash,
                    range,
                    thing: item.thing.clone(),
                    action: item.action.clone(),
                });
            }
        }
        Ok(entries)
    }
}
