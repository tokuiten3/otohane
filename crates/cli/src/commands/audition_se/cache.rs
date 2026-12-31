use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::commands::state;
use crate::util::invalid;

const CACHE_SCHEMA: &str = "otohane.se-audition-cache.v1";
const VERDICTS_SCHEMA: &str = "otohane.se-audition-verdicts.v1";

#[derive(Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Authority {
    Owner,
    Ai,
}

#[derive(Serialize, Deserialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Verdict {
    Verified,
    Rejected,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Opinion {
    verdict: Verdict,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Submitted {
    cache_key: String,
    authority: Authority,
    verdict: Verdict,
    note: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Submission {
    schema: String,
    verdicts: Vec<Submitted>,
}

pub(super) fn read_verdicts(path: &Path, keys: &BTreeSet<&str>) -> io::Result<Vec<Submitted>> {
    let input: Submission = crate::util::read_json(path)?;
    if input.schema != VERDICTS_SCHEMA || input.verdicts.is_empty() {
        return Err(invalid(format!(
            "判定 JSON は {VERDICTS_SCHEMA} と 1 件以上の verdicts が必要です"
        )));
    }
    let mut seen = BTreeSet::new();
    for item in &input.verdicts {
        if !keys.contains(item.cache_key.as_str()) {
            return Err(invalid(format!(
                "現在の作品にない cache_key: {}",
                item.cache_key
            )));
        }
        if !seen.insert((&item.cache_key, item.authority)) {
            return Err(invalid(format!(
                "同じ cache_key の判定が重複しています: {}",
                item.cache_key
            )));
        }
    }
    Ok(input.verdicts)
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::commands) struct Cache {
    schema: String,
    entries: BTreeMap<String, BTreeMap<Authority, Opinion>>,
}

impl Cache {
    pub(in crate::commands) fn load(path: Option<&Path>) -> io::Result<Self> {
        if let Some(path) = path {
            if let Some(cache) = state::maybe_read::<Self>(path)? {
                if cache.schema != CACHE_SCHEMA {
                    return Err(invalid(format!(
                        "適合キャッシュは {CACHE_SCHEMA} が必要です"
                    )));
                }
                return Ok(cache);
            }
        }
        Ok(Self {
            schema: CACHE_SCHEMA.into(),
            entries: BTreeMap::new(),
        })
    }

    pub(super) fn save(&self, path: &Path) -> io::Result<()> {
        crate::util::write_json(path, self)
    }

    pub(super) fn record(&mut self, submitted: Vec<Submitted>) {
        for item in submitted {
            self.entries.entry(item.cache_key).or_default().insert(
                item.authority,
                Opinion {
                    verdict: item.verdict,
                    note: item.note,
                },
            );
        }
    }

    pub(super) fn fit(&self, key: &str) -> Value {
        let entry = self.entries.get(key);
        let owner = entry.and_then(|by_authority| by_authority.get(&Authority::Owner));
        let ai = entry.and_then(|by_authority| by_authority.get(&Authority::Ai));
        let status = owner.map(|opinion| opinion.verdict);
        json!({
            "status": status.map_or_else(|| json!("unheard"), |verdict| json!(verdict)),
            "owner": owner,
            "ai": ai.map(|opinion| json!({
                "verdict": opinion.verdict,
                "note": opinion.note,
                "warning": opinion.verdict == Verdict::Rejected,
            })),
        })
    }

    pub(super) fn has_owner_verdict(&self, key: &str) -> bool {
        self.entries
            .get(key)
            .is_some_and(|opinions| opinions.contains_key(&Authority::Owner))
    }
}

pub(super) struct Session {
    pub(super) cache: Cache,
    commit: Option<(File, PathBuf)>,
}

impl Session {
    pub(super) fn read(path: Option<&Path>) -> io::Result<Self> {
        Ok(Self {
            cache: Cache::load(path)?,
            commit: None,
        })
    }
    pub(super) fn record(path: &Path, submitted: Vec<Submitted>) -> io::Result<Self> {
        let parent = path
            .parent()
            .ok_or_else(|| invalid("--cache の親ディレクトリがありません"))?;
        fs::create_dir_all(parent)?;
        let file = otohane_persistence::lock_directory(parent)?;
        let mut cache = Cache::load(Some(path))?;
        cache.record(submitted);
        Ok(Self {
            cache,
            commit: Some((file, path.to_owned())),
        })
    }
    pub(super) fn save(self) -> io::Result<()> {
        if let Some((_lock, path)) = self.commit {
            self.cache.save(&path)?;
        }
        Ok(())
    }
}
