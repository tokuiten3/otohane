use super::{Cue, Placed};
use std::collections::BTreeMap;
use unicode_normalization::UnicodeNormalization;

fn non_empty(map: &BTreeMap<String, String>, key: &str) -> Option<String> {
    let trimmed = map.get(key)?.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.nfc().collect())
    }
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

pub(super) fn conflicting_resources(left: &Cue, right: &Cue) -> Vec<String> {
    conflicting_physical_resources(&left.physical, &right.physical)
}

impl Placed<'_> {
    pub(super) fn has_new_evidence(&self) -> bool {
        !self.existing && self.content_hash.is_some()
    }

    pub(super) fn lacks_existing_evidence(&self) -> bool {
        self.existing && self.content_hash.is_none()
    }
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

    #[test]
    fn conflicting_physical_resources_trims_normalizes_nfc_and_handles_missing_owner() {
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("object", "  か\u{3099}  ")]),
                &physical(&[("object", "が")]),
            ),
            vec!["object=が"]
        );
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("site", " rim ")]),
                &physical(&[("target", "cup"), ("site", "rim")]),
            ),
            vec!["site=rim"]
        );
        assert_eq!(
            conflicting_physical_resources(
                &physical(&[("actor", "alice"), ("site", "ear")]),
                &physical(&[("site", "ear")]),
            ),
            vec!["site=ear"]
        );
        assert!(conflicting_physical_resources(
            &physical(&[("actor", "alice"), ("site", "ear")]),
            &physical(&[("actor", "bob"), ("site", "ear")]),
        )
        .is_empty());
    }
}
