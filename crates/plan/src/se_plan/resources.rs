use super::{Cue, Placed, VocabularyEntry};
use crate::{bundle::MediaId, interval::AssetRange, snapshot::ContentHash, Error, Result};
use std::collections::{BTreeMap, BTreeSet};

fn non_empty<'a>(map: &'a BTreeMap<String, String>, key: &str) -> Option<&'a str> {
    map.get(key)
        .map(String::as_str)
        .filter(|v| !v.trim().is_empty())
}

pub(super) fn conflicting_physical_resources(
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut resources = Vec::new();
    if let (Some(a), Some(b)) = (non_empty(left, "object"), non_empty(right, "object")) {
        if a == b {
            resources.push(format!("object={a}"));
        }
    }
    fn owner(physical: &BTreeMap<String, String>) -> Option<&str> {
        non_empty(physical, "target").or_else(|| non_empty(physical, "actor"))
    }
    let same_owner = owner(left) == owner(right);
    let sites = (non_empty(left, "site"), non_empty(right, "site"));
    if let (Some(a), Some(b)) = sites {
        if same_owner && a == b {
            resources.push(format!("site={a}"));
        }
    }
    if let (Some(a), Some(b)) = (non_empty(left, "target"), non_empty(right, "target")) {
        if a == b && (sites.0.is_none() || sites.1.is_none() || sites.0 == sites.1) {
            resources.push(format!("target={a}"));
        }
    }
    resources
}

pub(super) fn conflicting_resources(left: &Cue, right: &Cue) -> Result<Vec<String>> {
    let mut resources = conflicting_physical_resources(&left.physical, &right.physical);
    if !resources.iter().any(|item| item.starts_with("object=")) {
        let object = |cue: &Cue| -> Result<Option<String>> {
            if let Some(object) = non_empty(&cue.physical, "object") {
                return Ok(Some(object.to_owned()));
            }
            let [layer] = cue.layers.as_slice() else {
                return Ok(None);
            };
            if layer.content_hash.is_none() {
                return Ok(None);
            }
            Ok(vocabulary_kind(
                layer.asset.media().id(),
                layer.source,
                layer.content_hash,
                &layer.vocabulary,
            )?
            .map(|(thing, _)| thing))
        };
        if let (Some(a), Some(b)) = (object(left)?, object(right)?) {
            if a == b {
                resources.insert(0, format!("object={a}"));
            }
        }
    }
    Ok(resources)
}
impl Placed<'_> {
    pub(super) fn has_new_evidence(&self) -> Result<bool> {
        Ok(!self.existing && (self.content_hash.is_some() || kind(self, false)?.is_some()))
    }

    pub(super) fn lacks_existing_evidence(&self) -> bool {
        self.existing && self.content_hash.is_none() && self.vocabulary.is_empty()
    }
}

pub(super) fn kind(
    layer: &Placed<'_>,
    require_hash: bool,
) -> Result<Option<(String, Vec<String>)>> {
    if require_hash && layer.content_hash.is_none() {
        return Ok(None);
    }
    vocabulary_kind(
        layer.placement.asset().media().id(),
        layer.placement.source(),
        layer.content_hash,
        layer.vocabulary,
    )
}

fn vocabulary_kind(
    asset: &MediaId,
    source: AssetRange,
    hash: Option<ContentHash>,
    vocabulary: &[VocabularyEntry],
) -> Result<Option<(String, Vec<String>)>> {
    let mut things = BTreeSet::new();
    let mut actions = BTreeSet::new();
    for entry in vocabulary {
        if entry.asset_id != *asset
            || hash.is_some_and(|hash| hash != entry.content_hash)
            || entry.thing.trim().is_empty()
            || entry.action.trim().is_empty()
        {
            continue;
        }
        if entry.range.clock() != source.clock() {
            return Err(Error::ClockMismatch);
        }
        if entry.range.contains(source)? {
            things.insert(entry.thing.clone());
            actions.insert(entry.action.clone());
        }
    }
    Ok(if things.len() == 1 {
        Some((
            things.into_iter().next().expect("one thing"),
            actions.into_iter().collect(),
        ))
    } else {
        None
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn physical(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn conflicting_physical_resources_detects_object_site_and_target() {
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("object", "door")]),
                &physical(&[("object", "door")]),
            ),
            vec!["object=door"]
        );
        assert!(conflicting_physical_resources(
            &physical(&[("object", "door")]),
            &physical(&[("object", "window")]),
        )
        .is_empty());
        assert!(conflicting_physical_resources(
            &physical(&[("object", "   ")]),
            &physical(&[("object", "   ")]),
        )
        .is_empty());
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("target", "door"), ("site", "knob")]),
                &physical(&[("target", "door"), ("site", "knob")]),
            ),
            vec!["site=knob", "target=door"]
        );
        assert!(conflicting_physical_resources(
            &physical(&[("target", "door"), ("site", "knob")]),
            &physical(&[("target", "door"), ("site", "hinge")]),
        )
        .is_empty());
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("target", "door")]),
                &physical(&[("target", "door"), ("site", "knob")]),
            ),
            vec!["target=door"]
        );
    }
}
