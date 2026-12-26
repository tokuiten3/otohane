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
        "\u{feff} ━━━━ \n【トラック1：冒頭】\n──\n══\n==\n--\n＝＝\n――\n～～\n━─═\n……\n♡\nっ\n-\nあ～\n",
    )
    .unwrap();
    let script = Script::load(&path).unwrap();
    assert_eq!(script.lines.len(), 6);
    assert_eq!(script.lines[0].line_number, 2);
    assert!(matches!(script.lines[0].kind, LineKind::Other(_)));
    for (index, (line, text)) in script.lines[1..]
        .iter()
        .zip(["……", "♡", "っ", "-", "あ～"])
        .enumerate()
    {
        assert_eq!(line.line_number, 11 + index);
        assert_eq!(line.kind, LineKind::Dialogue(text.to_owned()));
    }
}

pub(super) fn compiled_script_rejects_legacy_schema_and_editing_variant() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("export")).unwrap();
    let valid = "schema: otohane.script.v1\nvariant: recording\nnext_ids: {block: 10003, se: 8}\ncast: {a: {}}\ntimeline:\n  - {id: b10002, kind: utterance, speaker: a, text: 合図です, cues: {q: {codepoint_offset: 2}}, se_events: [{id: se0007, label: bell, at: 'cue:q'}], ruby_spans: [{base_start: 0, base_end: 2, reading: あいず}]}\n";
    let path = root.join("track.yaml");
    fs::write(&path, valid).unwrap();
    let parsed = Script::load(&path).unwrap();
    assert_eq!(parsed.events["se0007"].offset, Some(2));
    assert_eq!(parsed.readings["b10002"].0, "あいずです");
    let archive = Script::archive(&path, valid.as_bytes(), &root.join("export")).unwrap();
    assert_eq!(
        parsed,
        Script::load(&root.join("export").join(archive)).unwrap()
    );
    for invalid in [
        valid.replace("otohane.script.v1", "voice.script.v1"),
        valid.replace("variant: recording", "variant: editing"),
        valid.replace(
            "variant: recording",
            "variant: recording\nbase_compiled_sha256: '00'",
        ),
        valid.replace("speaker: a", "speaker: b"),
        valid.replace("se: 8", "se: 7"),
        valid.replace("id: b10002", "id: b10003"),
    ] {
        fs::write(&path, invalid).unwrap();
        assert!(Script::load(&path).is_err());
    }
}
