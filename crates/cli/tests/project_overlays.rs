#![cfg(test)]

use otohane_foundation::config::vocabulary_for;
use otohane_io::{se::se_track_use_name, work::profile::load_project};
use otohane_perception::dialogue::performed_sound::{
    has_non_lexical_performance, is_performed_sound, looks_nonverbal,
};
use std::fs;

#[test]
fn project_files_are_relative_to_the_work_and_available_in_workers() {
    let dir = tempfile::tempdir().unwrap();
    let work = dir.path();
    fs::write(
        work.join("otohane.yaml"),
        r"work_id: demo
output: out
tracks: [Tr1]
script: script.txt
audio: {edit: Tr1.wav}
profile: demo.json
vocabulary: readings.toml
nonverbal_rules: sounds.toml
se_category_labels: categories.yaml
",
    )
    .unwrap();
    fs::write(
        work.join("readings.toml"),
        "[reading_aliases]\n'市場' = {'しじょう'='いちば'}",
    )
    .unwrap();
    fs::write(
        work.join("categories.yaml"),
        "device.phone_or_notification: 着信",
    )
    .unwrap();
    fs::write(work.join("sounds.toml"), "patterns=['(']").unwrap();
    assert!(load_project(work, None).is_err());
    assert!(!looks_nonverbal(
        "clap",
        100_000,
        48_000,
        &Default::default()
    ));
    assert!(!is_performed_sound("ぱちぱち", &Default::default()));
    fs::write(
        work.join("sounds.toml"),
        "patterns=['(?:ぱち)+']\nlabels=['clap']\ntokens=['拍手']",
    )
    .unwrap();
    fs::write(work.join("demo.json"), "{}").unwrap();
    let config = std::sync::Arc::new(load_project(work, None).unwrap());
    std::thread::spawn(move || {
        let project_config = &*config;
        assert!(looks_nonverbal("[CLAP]", 100_000, 48_000, project_config));
        assert!(is_performed_sound("ぱちぱち", project_config));
        assert!(has_non_lexical_performance(
            "拍手、ありがとう",
            project_config
        ));
        assert_eq!(
            se_track_use_name("device.phone_or_notification", &config),
            "着信"
        );
        assert_eq!(se_track_use_name("unknown", &config), "unknown");
        assert_eq!(
            vocabulary_for(project_config)
                .unwrap()
                .reading_alias("市場", "しじょう"),
            Some("いちば")
        );
    })
    .join()
    .unwrap();
}
