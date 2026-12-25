use otohane_io::script::LineKind;
use otohane_io::script::Script;
use std::fs;

pub(super) fn script_ids_survive_distant_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    let first = Script::load(&path).unwrap();
    fs::write(&path, "one\ntwo\nthree\nfour\nfive\nnew distant line\n").unwrap();
    let later = Script::load(&path).unwrap();
    assert_eq!(first.lines[1].id, later.lines[1].id);
    assert_eq!(first.lines[2].id, later.lines[2].id);
}

pub(super) fn script_ignores_decorative_rules_but_keeps_performable_lines() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Tr1.txt");
    fs::write(
        &path,
        "\u{feff} ━━━━ \n[トラック1/区間: 冒頭]\n──\n══\n==\n--\n＝＝\n――\n～～\n━─═\n……\n♡\nっ\n-\nあ～\n",
    )
    .unwrap();
    let script = Script::load(&path).unwrap();
    assert_eq!(script.lines.len(), 6);
    assert_eq!(script.lines[0].line_number, 2);
    assert!(matches!(script.lines[0].kind, LineKind::Section { .. }));
    for (index, (line, text)) in script.lines[1..]
        .iter()
        .zip(["……", "♡", "っ", "-", "あ～"])
        .enumerate()
    {
        assert_eq!(line.line_number, 11 + index);
        assert_eq!(line.kind, LineKind::Dialogue(text.to_owned()));
    }
}

pub(super) fn editing_script_binds_the_recording_and_archives_both_inputs() {
    use sha2::{Digest, Sha256};
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    for dir in ["compiled", "editing", "export"] {
        fs::create_dir(root.join(dir)).unwrap();
    }
    let base="schema: voice.script.v1\nvariant: recording\nnext_ids: {block: 10003, se: 7}\ncast: {a: {}}\ntimeline:\n  - {id: b10002, kind: utterance, speaker: a, text: 合図です, cues: {q: {codepoint_offset: 2}}, ruby_spans: [{base_start: 0, base_end: 2, reading: あいず}]}\n";
    fs::write(root.join("compiled/track.yaml"), base).unwrap();
    let editing = base
        .replace("se: 7", "se: 8")
        .replace(
            "variant: recording",
            &format!(
                "variant: editing\nbase_compiled_sha256: '{:x}'",
                Sha256::digest(base)
            ),
        )
        .replace(
            "ruby_spans:",
            "transition: tight, gap_override_s: 0.1, se_events: [{id: se0007, label: bell, at: 'cue:q'}], ruby_spans:",
        );
    let editing = editing.replace(
        "q: {codepoint_offset: 2}",
        "q: {codepoint_offset: 2}, extra: {codepoint_offset: 4}",
    );
    let path = root.join("editing/track.yaml");
    fs::write(&path, &editing).unwrap();
    let parsed = Script::load(&path).unwrap();
    assert_eq!(parsed.events["se0007"].offset, Some(2));
    assert_eq!(parsed.readings["b10002"].0, "あいずです");
    let archive = Script::archive(&path, editing.as_bytes(), &root.join("export")).unwrap();
    assert_eq!(
        parsed,
        Script::load(&root.join("export").join(archive)).unwrap()
    );
    for invalid in [
        editing.replace("合図です", "合図かな"),
        editing.replace("id: b10002", "id: b0002"),
        editing.replace("se0007", "se0006"),
        editing.replace("se: 8", "se: 6"),
        editing.replace("offset: 2", "offset: 1"),
        editing.replace("offset: 4", "offset: 5"),
        editing.replace("q: {codepoint_offset: 2}, ", ""),
        editing.replace("speaker: a", "speaker: b"),
        editing.replace("se: 8", "se: 7"),
        base.replace("id: b10002", "id: b10003"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(Script::load(&path).is_err());
    }
}
