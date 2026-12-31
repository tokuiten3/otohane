use super::{Cue, Layer, Overlap, OverlapBasis};
use crate::{se::SePlacement, Result};
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

pub(super) struct PlacedLayer<'a> {
    pub(super) cue: &'a Cue,
    pub(super) layer: &'a Layer,
    pub(super) placement: SePlacement,
    pub(super) stop: Option<StreamStop>,
}

#[derive(Clone, Copy)]
pub(super) struct StreamStop {
    pub(super) anchor: i64,
    pub(super) post_roll: i64,
}

pub(super) fn find(layers: &[PlacedLayer<'_>]) -> Result<Vec<Overlap>> {
    let (streams, one_shots): (Vec<_>, Vec<_>) =
        layers.iter().partition(|layer| layer.stop.is_some());
    let mut found = BTreeMap::new();
    for one_shot in one_shots {
        if one_shot.cue.allow_nonverbal_overlap {
            continue;
        }
        for stream in &streams {
            if !one_shot.intersects(stream)? {
                continue;
            }
            let Some(basis) = one_shot_conflict(one_shot, stream) else {
                continue;
            };
            found
                .entry((&one_shot.cue.id, &stream.cue.id))
                .and_modify(|old: &mut OverlapBasis| {
                    if basis < *old {
                        *old = basis.clone();
                    }
                })
                .or_insert(basis);
        }
    }
    for (i, left) in streams.iter().enumerate() {
        for right in &streams[i + 1..] {
            if left.cue.id == right.cue.id
                || !left.intersects(right)?
                || is_switch_crossfade(left, right)
            {
                continue;
            }
            let resources = shared_resources(&left.cue.physical, &right.cue.physical);
            if !resources.is_empty() {
                found.insert(
                    (&left.cue.id, &right.cue.id),
                    OverlapBasis::StreamConflict { resources },
                );
            }
        }
    }
    Ok(found
        .into_iter()
        .map(|((single_cue, continuous_cue), basis)| Overlap {
            single_cue: single_cue.clone(),
            continuous_cue: continuous_cue.clone(),
            basis,
        })
        .collect())
}

impl PlacedLayer<'_> {
    fn intersects(&self, other: &Self) -> Result<bool> {
        self.placement
            .program()
            .intersects(other.placement.program())
    }
}

fn one_shot_conflict(one_shot: &PlacedLayer<'_>, stream: &PlacedLayer<'_>) -> Option<OverlapBasis> {
    let hash = one_shot.layer.content_hash;
    if one_shot.layer.asset.media().id() == stream.layer.asset.media().id()
        || hash.is_some() && hash == stream.layer.content_hash
    {
        return Some(OverlapBasis::SameAsset);
    }
    let resources = shared_resources(&one_shot.cue.physical, &stream.cue.physical);
    (!resources.is_empty()).then_some(OverlapBasis::StreamConflict { resources })
}

fn is_switch_crossfade(left: &PlacedLayer<'_>, right: &PlacedLayer<'_>) -> bool {
    let bounds = |placement: &SePlacement| {
        let range = placement.program();
        [range.start().value(), range.end().value()]
    };
    let switches = |outgoing: &PlacedLayer<'_>, incoming: &PlacedLayer<'_>| {
        let (out, into) = (&outgoing.placement, &incoming.placement);
        let [out_start, out_end] = bounds(out);
        let [in_start, in_end] = bounds(into);
        if out_start >= in_start || out_end >= in_end {
            return false;
        }
        let overlap = out_end - in_start;
        if overlap <= 0 {
            return false;
        }
        let explicit_switch = outgoing.cue.continuous_fades[1] == Some(overlap)
            && incoming.cue.continuous_fades[0] == Some(overlap)
            && out.fade_out_frames() == overlap
            && into.fade_in_frames() == overlap;
        let boundary_switch = outgoing
            .stop
            .is_some_and(|stop| stop.anchor == in_start && stop.post_roll == overlap)
            && overlap <= out.fade_out_frames()
            && overlap <= into.fade_in_frames();
        explicit_switch || boundary_switch
    };
    switches(left, right) || switches(right, left)
}

fn non_empty(map: &BTreeMap<String, String>, key: &str) -> Option<String> {
    let trimmed = map.get(key)?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.nfc().collect())
    }
}

fn shared_resources(
    left: &BTreeMap<String, String>,
    right: &BTreeMap<String, String>,
) -> Vec<String> {
    let mut resources = Vec::new();
    if let (Some(a), Some(b)) = (non_empty(left, "object"), non_empty(right, "object")) {
        if a == b {
            resources.push(format!("object={a}"));
        }
    }
    fn owner(physical: &BTreeMap<String, String>) -> Option<String> {
        non_empty(physical, "target").or_else(|| non_empty(physical, "actor"))
    }
    let compatible_owner = match (owner(left), owner(right)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    };
    let sites = (non_empty(left, "site"), non_empty(right, "site"));
    if let (Some(a), Some(b)) = (&sites.0, &sites.1) {
        if compatible_owner && a == b {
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
    fn shared_resources_detects_object_site_and_target() {
        assert_eq!(
            shared_resources(
                &physical(&[("object", "door")]),
                &physical(&[("object", "door")]),
            ),
            vec!["object=door"]
        );
        assert!(shared_resources(
            &physical(&[("object", "door")]),
            &physical(&[("object", "window")]),
        )
        .is_empty());
        assert!(shared_resources(
            &physical(&[("object", "   ")]),
            &physical(&[("object", "   ")]),
        )
        .is_empty());
        assert_eq!(
            shared_resources(
                &physical(&[("target", "door"), ("site", "knob")]),
                &physical(&[("target", "door"), ("site", "knob")]),
            ),
            vec!["site=knob", "target=door"]
        );
        assert!(shared_resources(
            &physical(&[("target", "door"), ("site", "knob")]),
            &physical(&[("target", "door"), ("site", "hinge")]),
        )
        .is_empty());
        assert_eq!(
            shared_resources(
                &physical(&[("target", "door")]),
                &physical(&[("target", "door"), ("site", "knob")]),
            ),
            vec!["target=door"]
        );
    }

    #[test]
    fn shared_resources_trims_normalizes_nfc_and_handles_missing_owner() {
        assert_eq!(
            shared_resources(
                &physical(&[("object", "  か\u{3099}  ")]),
                &physical(&[("object", "が")]),
            ),
            vec!["object=が"]
        );
        assert_eq!(
            shared_resources(
                &physical(&[("site", " rim ")]),
                &physical(&[("target", "cup"), ("site", "rim")]),
            ),
            vec!["site=rim"]
        );
        assert_eq!(
            shared_resources(
                &physical(&[("actor", "alice"), ("site", "ear")]),
                &physical(&[("site", "ear")]),
            ),
            vec!["site=ear"]
        );
        assert!(shared_resources(
            &physical(&[("actor", "alice"), ("site", "ear")]),
            &physical(&[("actor", "bob"), ("site", "ear")]),
        )
        .is_empty());
    }
}
