use super::{Cue, Placed};
use std::collections::BTreeMap;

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
}
