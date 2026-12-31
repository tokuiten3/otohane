use otohane_foundation::config::CastMember;
use otohane_io::script::inspect::dialogue_fingerprint;
use otohane_io::script::LineKind;
use otohane_io::script::Script;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

fn fixture(name: &str) -> String {
    fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/scripts")
            .join(name),
    )
    .unwrap()
}

fn inspect_rows(document: &Value) -> String {
    let mut rows = String::new();
    for (key, value) in document.as_object().unwrap() {
        match value.as_array() {
            Some(items) => items
                .iter()
                .for_each(|item| rows.push_str(&format!("{key} {item}\n"))),
            None => rows.push_str(&format!("{key} {value}\n")),
        }
    }
    rows
}

fn script_rows(script: &Script) -> String {
    let mut rows = String::new();
    for line in &script.lines {
        rows.push_str(&format!(
            "{} {} {:?}\n",
            line.id, line.line_number, line.kind
        ));
    }
    for (id, reading) in &script.readings {
        rows.push_str(&format!("reading {id} {reading:?}\n"));
    }
    for (id, event) in &script.events {
        rows.push_str(&format!("event {id} {event:?}\n"));
    }
    rows
}

#[test]
fn inspect_output_and_dialogue_fingerprint_are_stable() {
    let dir = tempfile::tempdir().unwrap();
    let cast = [("a", "葵"), ("b", "凛")]
        .map(|(id, name)| {
            let member = CastMember {
                name: name.to_owned(),
                acting: None,
            };
            (id.to_owned(), member)
        })
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    for (source, expected, cast, fingerprint) in [
        (
            "solo.txt",
            "solo.inspect",
            &BTreeMap::new(),
            "60aefb56b450432eccc5358df6d460b65e4d47ae10431e614e894d49450a93d9",
        ),
        (
            "duet.txt",
            "duet.inspect",
            &cast,
            "54609cc18877ca96fccede35c2c27560dc441044f9ae06c865ad4edfa8ddfb57",
        ),
        (
            "compiled.yaml",
            "compiled.inspect",
            &BTreeMap::new(),
            "c5192e95384f33f9e57f7c739db7005e8d635e7a7d8f105105fbe3b85feb0556",
        ),
    ] {
        let path = dir.path().join(source);
        fs::write(&path, format!("\u{feff}{}", fixture(source))).unwrap();
        let rows = inspect_rows(&Script::inspect_json(&path, cast).unwrap());
        assert_eq!(rows, fixture(expected), "{source}");
        let document = Script::inspect(&path, cast).unwrap();
        assert_eq!(dialogue_fingerprint(&document), fingerprint, "{source}");
    }
}

#[test]
fn speaker_turns_report_the_line_that_breaks_them() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("turns.txt");
    let cast = [("a", "葵"), ("b", "凛")]
        .map(|(id, name)| {
            let member = CastMember {
                name: name.to_owned(),
                acting: None,
            };
            (id.to_owned(), member)
        })
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    for (text, expected) in [
        ("二人：\n\nあ\n", "3行: 話者見出しが必要です"),
        (
            "二人：\n\n葵：あ\n",
            "3行: 並走・ユニゾンの発話がありません",
        ),
        ("二人：\n\n", "2行: 並走・ユニゾンの発話がありません"),
        ("二人：あ\n\nい\n", "3行: 話者見出しが必要です"),
        ("二人：【正面・中】あ\n", "1行: 定位の対象は1話者です"),
        (
            "葵：あ\n＋凛：\n[同時]\n",
            "3行: 並走・ユニゾンの発話がありません",
        ),
        ("葵：あ\n＋凛：\n", "2行: 並走・ユニゾンの発話がありません"),
        ("葵：あ\n＋凛：い\nう\n", "3行: 話者見出しが必要です"),
        ("＋凛：い\n", "1行: 並走の先行発話が必要です"),
        (
            "＋(裏・以降)凛：あ\n＋(裏・以降)凛：い\n",
            "2行: 裏レーンが既に開始されています",
        ),
        (
            "＋(裏・以降)凛：あ\n凛：い\n",
            "2行: 裏レーン継続中の自己重ね",
        ),
        (
            "＋(裏・以降)凛：あ\n二人：い\n",
            "2行: 裏レーン継続中の自己重ね",
        ),
        (
            "＋(裏・停止)凛：\n",
            "1行: 対応する裏レーン開始がありません",
        ),
        ("＋(裏・以降)葵＆凛：あ\n", "1行: 裏レーンの対象は1話者です"),
        ("[同時]\n二人：あ\n", "2行: 同時話者が不正です"),
        ("[同時]\n葵：あ\n葵：い\n", "3行: 同時話者が不正です"),
    ] {
        fs::write(&path, text).unwrap();
        let error = Script::inspect(&path, &cast).unwrap_err();
        assert_eq!(error.to_string(), expected, "{text:?}");
    }
}

#[test]
fn single_speaker_line_ids_are_stable() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("solo.txt");
    fs::write(&path, format!("\u{feff}{}", fixture("solo.txt"))).unwrap();
    assert_eq!(
        script_rows(&Script::load(&path).unwrap()),
        fixture("solo.lines")
    );
    assert_eq!(
        script_rows(&Script::load_without_se(&path).unwrap()),
        fixture("solo.lines-without-se")
    );
}

#[test]
fn script_ids_survive_distant_changes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("script.txt");
    fs::write(&path, "one\ntwo\nthree\nfour\nfive\n").unwrap();
    let first = Script::load(&path).unwrap();
    fs::write(&path, "one\ntwo\nthree\nfour\nfive\nnew distant line\n").unwrap();
    let later = Script::load(&path).unwrap();
    assert_eq!(first.lines[1].id, later.lines[1].id);
    assert_eq!(first.lines[2].id, later.lines[2].id);
}

#[test]
fn script_ignores_decorative_rules_but_keeps_performable_lines() {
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

#[test]
fn compiled_script_rejects_legacy_schema_and_editing_variant() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    fs::create_dir(root.join("export")).unwrap();
    let valid = "schema: otohane.script.v1\nvariant: recording\nnext_ids: {block: 10003, se: 8}\ncast: {a: {}}\ntimeline:\n  - {id: b10002, kind: utterance, speaker: a, text: 合図です, cues: {q: {codepoint_offset: 2}}, se_events: [{id: se0007, label: bell, at: 'cue:q'}], ruby_spans: [{base_start: 0, base_end: 2, reading: あいず}]}\n";
    let path = root.join("track.yaml");
    fs::write(&path, valid).unwrap();
    let parsed = Script::load(&path).unwrap();
    assert!(matches!(
        parsed.events["se0007"].at,
        otohane_io::script::EventAt::Cue { offset: 2, .. }
    ));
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
