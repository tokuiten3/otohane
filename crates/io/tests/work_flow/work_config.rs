use otohane_io::se::Labels;
use otohane_io::work::Work;
use std::fs;

use super::fixtures::{catalog_entry, prepare_options, project, write, SINGLE_TRACK};

pub(super) fn input_errors_are_not_guessed() {
    let dir = project(&[("v.wav", 4800)], &[("script.txt", "[SE: 波]\n")]);
    let root = dir.path();
    let config =
        "schema: otohane.work.v1\nwork_id: W\noutput: out\ntracks: [Tr1]\nscript: script.txt\naudio: {edit: v.wav}\n";
    write(root, "otohane.yaml", config);
    let work = Work::load(root).unwrap();
    let opts = || prepare_options(&work, None, &[]);
    assert!(work
        .prepare_track_with_context(
            "Tr1",
            opts(),
            &otohane_io::work::PreparationContext::new(None)
        )
        .is_err());
    for bad in [
        format!("{config}work_id: Z\n"),
        format!("{config}unexpected: value\n"),
        config.replace("[Tr1]", "[Tr1, Tr1]"),
        config.replace("v.wav", "missing.wav"),
        config
            .replace("v.wav", "voice{n}.wav")
            .replace("Tr1", "track"),
    ] {
        write(root, "otohane.yaml", bad);
        assert!(Work::load(root).is_err());
    }
    let labels = root.join("labels.yaml");
    let catalog = [catalog_entry("a", &root.join("v.wav"))];
    for bad in [
        "x: {asset: a, gain_db: .nan}",
        "x: {asset: a, source_start_s: 0}",
        "x: {asset: a}\nx: {asset: a}",
        "x: {asset: a, mystery: 1}",
        "x: {asset: missing}",
    ] {
        fs::write(&labels, bad).unwrap();
        assert!(
            Labels::load_in_work(&labels, root, &catalog).is_err(),
            "accepted {bad}"
        );
    }
}

pub(super) fn track_number_and_existing_output_parent() {
    let dir = project(&[("voice03.wav", 4800)], &[("script3.txt", "hello\n")]);
    let root = dir.path();
    fs::create_dir(root.join("ガ")).unwrap();
    write(
        root,
        "otohane.yaml",
        "schema: otohane.work.v1\nwork_id: W\noutput: 'ガ/output'\ntracks: ['Tr03']\nscript: 'script{n}.txt'\naudio: {edit: 'voice{nn}.wav'}\n",
    );
    let work = Work::load(root).unwrap();
    assert_eq!(work.tracks[0].audio.edit, root.join("voice03.wav"));
    assert!(fs::metadata(work.output.parent().unwrap())
        .unwrap()
        .is_dir());
}

pub(super) fn rejects_legacy_audio_sequences_and_tuple_tracks() {
    let dir = project(
        &[("voice01.wav", 4800), ("center01.wav", 4800)],
        &[("Tr1.txt", "hello")],
    );
    let root = dir.path();
    let common =
        "schema: otohane.work.v1\nwork_id: W\noutput: out\nscript: Tr1.txt\naudio: {edit: voice01.wav}\n";
    for tracks in [
        "tracks: [{id: Tr1, audio: [voice01.wav, center01.wav]}]\n",
        "tracks: [[Tr1, Tr1.txt, [voice01.wav, center01.wav]]]\n",
    ] {
        write(root, "otohane.yaml", format!("{common}{tracks}"));
        assert!(Work::load(root).is_err());
    }
}

pub(super) fn work_text_fields_require_yaml_strings() {
    let dir = project(&[("voice.wav", 4800)], &[("script", "hello")]);
    let root = dir.path();
    let good = SINGLE_TRACK;
    for scalar in ["123", "true", ".nan", "~", "null"] {
        for (original, field) in [
            ("work_id: W", "work_id"),
            ("output: out", "output"),
            ("script: script", "script"),
            ("edit: voice.wav", "edit"),
        ] {
            let bad = good.replace(original, &format!("{field}: {scalar}"));
            write(root, "otohane.yaml", bad);
            assert!(Work::load(root).is_err(), "accepted {field}: {scalar}");
        }
    }
    write(root, "otohane.yaml", good);
    assert!(Work::load(root).is_ok());
}

pub(super) fn identifiers_and_canonically_duplicate_tracks_are_rejected() {
    let dir = project(&[("voice.wav", 4800)], &[("script", "hello")]);
    let root = dir.path();
    let base = SINGLE_TRACK;
    for id in ["..", "a:b", "~", "_bad", "Tr０３"] {
        let bad = base.replace("work_id: W", &format!("work_id: '{id}'"));
        write(root, "otohane.yaml", bad);
        assert!(Work::load(root).is_err(), "accepted {id}");
        let bad = base.replace("tracks: [Tr1]", &format!("tracks: ['{id}']"));
        write(root, "otohane.yaml", bad);
        assert!(Work::load(root).is_err(), "accepted track {id}");
    }
    write(
        root,
        "otohane.yaml",
        base.replace("tracks: [Tr1]", "tracks: ['Trガ', 'Trガ']"),
    );
    assert!(Work::load(root).is_err());
    write(
        root,
        "otohane.yaml",
        base.replace("tracks: [Tr1]", "tracks: [Tr1, Tr1]"),
    );
    assert!(Work::load(root)
        .unwrap_err()
        .to_string()
        .contains("duplicate track"));
}
