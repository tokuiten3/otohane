use super::{Cue, Placed, VocabularyEntry};
use crate::{bundle::MediaId, interval::AssetRange, snapshot::ContentHash, Error, Result};
use std::collections::BTreeSet;

pub(super) fn conflicting_resources(left: &Cue, right: &Cue) -> Result<Vec<String>> {
    let mut resources = Vec::new();
    let object = |cue: &Cue| -> Result<Option<String>> {
        if let Some(object) = cue.physical.get("object") {
            return Ok(Some(object.clone()));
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
            resources.push(format!("object={a}"));
        }
    }
    let owner = |cue: &Cue| {
        cue.physical
            .get("target")
            .or_else(|| cue.physical.get("actor"))
            .cloned()
    };
    let (a, b) = (owner(left), owner(right));
    let same_owner = a == b;
    let sites = (left.physical.get("site"), right.physical.get("site"));
    if let (Some(a), Some(b)) = sites {
        if same_owner && a == b {
            resources.push(format!("site={a}"));
        }
    }
    if let (Some(a), Some(b)) = (left.physical.get("target"), right.physical.get("target")) {
        if a == b && (sites.0.is_none() || sites.1.is_none() || sites.0 == sites.1) {
            resources.push(format!("target={a}"));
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
