#![cfg(test)]

mod support;
use otohane_plan::{
    bundle::Channels,
    snapshot::{AudioIdentity, AudioRole, ContentHash, InputSnapshot},
    time::{Clock, SampleRate},
};
use sha2::{Digest, Sha256};
use support::{hash, snapshot_input, source};

#[test]
fn content_hash_of_bytes_matches_the_sha256_vector_and_incremental_hashing() {
    let hash = ContentHash::of(b"abc");
    assert_eq!(
        hash.to_hex(),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
    assert_eq!(
        ContentHash::from(Sha256::new().chain_update(b"a").chain_update(b"bc")),
        hash
    );
}

#[test]
fn content_hash_checks_format_and_normalizes_without_claiming_to_hash_content() {
    let h = ContentHash::parse_hex(&"AB".repeat(32)).unwrap();
    assert_eq!(h.to_hex(), "ab".repeat(32));
    assert_eq!(h.as_bytes(), &[0xab; 32]);
    for value in ["ab".repeat(31), "gg".repeat(32), "声".repeat(32)] {
        assert!(ContentHash::parse_hex(&value).is_err());
    }
}

#[test]
fn snapshot_producer_reaches_source_binding_and_optional_marker_consumers() {
    let raw = snapshot_input(true);
    let snapshot = InputSnapshot::new(raw.clone()).unwrap();
    assert_eq!(snapshot.identity(), raw.identity);
    assert_eq!(snapshot.source_binding().work_id().as_str(), "work");
    assert_eq!(snapshot.source_binding().track_id().as_str(), "Tr1");
    assert_eq!(snapshot.source_binding().source_id().as_str(), "edit");
    assert_eq!(
        snapshot.audio(AudioRole::Edit).unwrap().sha256(),
        snapshot.source_binding().sha256()
    );
    assert_eq!(
        snapshot.audio(AudioRole::Marker).unwrap().clock(),
        snapshot.bundle().clock()
    );
    assert!(InputSnapshot::new(snapshot_input(false))
        .unwrap()
        .audio(AudioRole::Marker)
        .is_none());
    let mut changed = raw;
    changed.audio[0] = AudioIdentity::new(
        AudioRole::Edit,
        snapshot.bundle().edit().clone(),
        hash(9),
        source(),
    )
    .unwrap();
    assert!(InputSnapshot::new(changed).is_err());
}

#[test]
fn snapshot_rejects_missing_duplicate_or_aliased_audio_roles() {
    let raw = snapshot_input(false);
    let mut missing = raw.clone();
    missing.audio.clear();
    assert!(InputSnapshot::new(missing).is_err());
    let mut duplicate = raw.clone();
    duplicate.audio.push(duplicate.audio[0].clone());
    assert!(InputSnapshot::new(duplicate).is_err());
    let mut alias = raw.clone();
    alias.audio.push(
        AudioIdentity::new(
            AudioRole::Marker,
            raw.bundle.edit().clone(),
            hash(9),
            source(),
        )
        .unwrap(),
    );
    assert!(InputSnapshot::new(alias).is_err());
    let mut extra = raw;
    extra.audio.push(
        AudioIdentity::new(
            AudioRole::Delivery,
            support::media("center", source().rate(), 1000, Channels::Mono),
            hash(8),
            source(),
        )
        .unwrap(),
    );
    assert!(InputSnapshot::new(extra).is_err());
}

#[test]
fn declared_marker_must_share_source_rate_extent_and_origin() {
    for (clock, frames) in [
        (Clock::new(2, source().rate()).unwrap(), 1000),
        (source(), 999),
        (
            Clock::new(1, SampleRate::new(96_000).unwrap()).unwrap(),
            1000,
        ),
    ] {
        let mut raw = snapshot_input(false);
        raw.audio.push(
            AudioIdentity::new(
                AudioRole::Marker,
                support::media("marker", clock.rate(), frames, Channels::Mono),
                hash(2),
                clock,
            )
            .unwrap(),
        );
        assert!(InputSnapshot::new(raw).is_err());
    }
}

#[test]
fn snapshot_rejects_a_source_id_that_does_not_identify_edit_media() {
    use otohane_plan::decisions::{BindingInput, SourceBinding};
    let mut raw = snapshot_input(false);
    raw.source = SourceBinding::parse(BindingInput {
        work_id: "work".into(),
        track_id: "Tr1".into(),
        source_id: "NOT-EDIT".into(),
        sha256: hash(1).to_hex(),
        clock: source(),
        frame_count: 1000,
    })
    .unwrap();
    assert!(InputSnapshot::new(raw).is_err());
}

#[test]
fn marker_cannot_alias_voice_media_even_with_identical_metadata_and_hash() {
    let mut raw = snapshot_input(false);
    raw.audio.push(
        AudioIdentity::new(
            AudioRole::Marker,
            raw.bundle.edit().clone(),
            hash(1),
            source(),
        )
        .unwrap(),
    );
    assert!(InputSnapshot::new(raw).is_err());
}

#[test]
fn se_labels_content_is_kept_separate_from_configuration_and_catalog() {
    let mut raw = snapshot_input(false);
    let no_labels = InputSnapshot::new(raw.clone()).unwrap();
    assert_eq!(no_labels.se_labels(), None);
    raw.se_labels = Some(hash(8));
    raw.identity = hash(9);
    let labels = InputSnapshot::new(raw).unwrap();
    assert_eq!(labels.se_labels(), Some(hash(8)));
    assert_eq!(labels.config(), no_labels.config());
    assert_eq!(labels.se_catalog(), no_labels.se_catalog());
    assert_ne!(labels.identity(), no_labels.identity());
}
