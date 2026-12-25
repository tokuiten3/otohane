use super::matching::{kana_reading, morae};
use super::*;
use Confidence::{Candidate, Confirmed};

const RATE: u32 = 48_000;
const SCRIPT: &str = "さあこれがいいね";
const LEFT: &str = "さあこれ";
const RIGHT: &str = "これがいいね";
const CLIPS: [ClipFrames; 2] = [
    clip([0, 96_000], [0, 96_000]),
    clip([144_000, 240_000], [96_000, 192_000]),
];
const LONG: [ClipFrames; 2] = [
    clip([0, 144_000], [0, 144_000]),
    clip([200_000, 344_000], [144_000, 288_000]),
];

const fn clip(source: [i64; 2], program: [i64; 2]) -> ClipFrames {
    ClipFrames { source, program }
}
fn chars(text: &str) -> Vec<char> {
    text.chars().collect()
}
fn lines(script: &str) -> Vec<Line<'_>> {
    script
        .split('|')
        .enumerate()
        .map(|(i, text)| Line {
            id: ["line-1", "line-2"][i],
            text,
            kana: chars(text),
        })
        .collect()
}
fn source(
    script: &str,
    left: &str,
    right: &str,
    clips: &[ClipFrames],
    bound: bool,
    drop_tail: bool,
) -> Vec<ShortDuplicate> {
    let kana = [chars(left), chars(right)];
    let kept = [0, 1].map(|i| {
        let start = [50_000, 97_000][i];
        let n = kana[i].len() as i64;
        (0..n)
            .map(|j| (!(drop_tail && i == 0 && j >= n - 2)).then_some(start + j * 45_000 / n))
            .collect::<Vec<_>>()
    });
    let rows = [0, 1].map(|i| Observation {
        id: ["utt-0", "utt-1"][i],
        kana: &kana[i],
        kept: &kept[i],
        lexical: true,
        source: [[48_000, 91_200], [144_000, 211_200]][i],
        line: bound.then_some(if script.contains('|') { i } else { 0 }),
    });
    detect_from_source(&lines(script), &rows, clips, RATE)
}
fn program(
    script: &str,
    readings: &[(&str, [i64; 2])],
    clips: &[ClipFrames],
    blind: &[[i64; 2]],
) -> Vec<ShortDuplicate> {
    let kana: Vec<_> = readings.iter().map(|(text, _)| chars(text)).collect();
    let rows: Vec<_> = kana
        .iter()
        .zip(readings)
        .map(|(kana, (_, program))| ProgramUtterance {
            kana,
            program: *program,
        })
        .collect();
    detect_from_program(&lines(script), &rows, clips, blind, RATE)
}
#[test]
fn normalized_morae_and_seam_geometry() {
    for (text, expected) in [
        ("これ", "これ"),
        ("これは", "これは"),
        ("きやく", "きやく"),
        ("こ、れ", "これ"),
        ("", ""),
    ] {
        assert_eq!(morae(&chars(text)), chars(expected));
    }
    assert!(kana_reading(&chars("これ")));
    assert!(!kana_reading(&chars("今は")));
    for (right, expected) in [
        ([96_000, 192_000], false),
        ([48_000, 144_000], false),
        (CLIPS[1].source, true),
    ] {
        let after = clip(right, CLIPS[1].program);
        assert_eq!(discontinuous(&CLIPS[0], &after), expected);
    }
    assert!(discontinuous(&CLIPS[1], &CLIPS[0]));
}
#[test]
fn seam_readings_against_local_script() {
    for (script, left, right, expected) in [
        (SCRIPT, LEFT, RIGHT, Some((Confirmed, "これ", 0, 2))),
        (
            "さあこれはたいせつ",
            "さあこれは",
            "これはたいせつ",
            Some((Confirmed, "これは", 0, 2)),
        ),
        ("さあこれこれがいいね", LEFT, RIGHT, None),
        ("さあこれ|これがいいね", LEFT, RIGHT, None),
        (
            "さあこれこれがいいね",
            "さあこれこれ",
            RIGHT,
            Some((Confirmed, "これ", 0, 4)),
        ),
        ("あそうですね", "あ", "あそうですね", None),
        ("ありがとう", "ありがとう", "ありがとう", None),
        ("あこれ", "あこれ", "これ", Some((Candidate, "これ", 0, 1))),
        ("あこれこれ", "あこれ", "これ", None),
        (
            "あこれこれ",
            "あこれこれ",
            "これ",
            Some((Confirmed, "これ", 0, 3)),
        ),
        (
            "あこれこれこれ",
            "あこれこれ",
            "これこれ",
            Some((Confirmed, "これ", 0, 3)),
        ),
        (
            "さあこれこれがいいね",
            "さあこれこれ",
            "これこれがいいね",
            None,
        ),
        (
            "わからない|これはあかいはなでした",
            "わからないこれは",
            "これはあかいはなでした",
            Some((Confirmed, "これは", 1, 0)),
        ),
        (
            "わからないこれは|これはあかいはなでした",
            "わからないこれは",
            "これはあかいはなでした",
            None,
        ),
        (
            "ねえこれこれはなに",
            "ねえこれこれ",
            "これはなに",
            Some((Confirmed, "これ", 0, 4)),
        ),
        ("さあ今日がいいね", "さあ今日", "今日がいいね", None),
    ] {
        for found in [
            source(script, left, right, &CLIPS, true, false),
            program(
                script,
                &[(left, [50_000, 95_000]), (right, [96_500, 150_000])],
                &CLIPS,
                &[],
            ),
        ] {
            assert_eq!(
                found.len(),
                usize::from(expected.is_some()),
                "{script}: {found:?}"
            );
            if let Some((confidence, reading, line, start)) = expected {
                let f = &found[0];
                let n = reading.chars().count();
                assert_eq!(
                    (f.confidence, f.reading.as_str(), f.mora),
                    (confidence, reading, n)
                );
                assert_eq!(f.line.as_deref(), Some(["line-1", "line-2"][line]));
                assert_eq!(f.kana, Some([start, start + n]), "{script}");
                assert_eq!(f.kind().ends_with("candidate"), confidence == Candidate);
            }
        }
    }
}
#[test]
fn seam_evidence_binds_both_paths_and_survives_absorption() {
    let detect = || source(SCRIPT, LEFT, RIGHT, &CLIPS, true, false);
    let mut s = detect().remove(0);
    let p = program(
        SCRIPT,
        &[(LEFT, [50_000, 95_000]), (RIGHT, [96_500, 150_000])],
        &CLIPS,
        &[],
    )
    .remove(0);
    assert_eq!(s.id, "script_short_duplicate.96000.144000.96000");
    assert_eq!(s.id, detect()[0].id);
    assert_eq!(s.id, p.id);
    assert_eq!(s.seam_source, [96_000, 144_000]);
    assert_eq!(s.seam_source, p.seam_source);
    assert_eq!(s.seam_program, [96_000, 96_000]);
    assert_eq!(s.evidence[0].observations, ["utt-0", "utt-1"]);
    assert_eq!(
        s.source_sides(),
        Some(([48_000, 91_200], [144_000, 211_200]))
    );
    assert_eq!(
        p.source_sides(),
        Some(([50_000, 95_000], [144_500, 198_000]))
    );
    assert_eq!(p.right_program, Some([96_500, 150_000]));
    s.confidence = Candidate;
    s.absorb(p);
    assert_eq!(s.confidence, Confirmed);
    assert_eq!(s.left_program, Some([50_000, 95_000]));
    assert_eq!(s.left_source, Some([48_000, 91_200]));
    assert_eq!(
        s.evidence.iter().map(|e| e.kind).collect::<Vec<_>>(),
        [EvidenceKind::SourceReadings, EvidenceKind::ProgramAsr]
    );
    let unbound = source(SCRIPT, LEFT, RIGHT, &CLIPS, false, false);
    assert_eq!(unbound.len(), 1);
    assert_eq!(
        (unbound[0].confidence, unbound[0].kana),
        (Confirmed, Some([2, 4]))
    );
}
#[test]
fn source_repair_and_distant_readings_clear_the_finding() {
    assert!(source(SCRIPT, LEFT, RIGHT, &CLIPS, true, true).is_empty());
    for pair in [
        [
            clip([0, 72_000], [0, 72_000]),
            clip([72_000, 168_000], [72_000, 168_000]),
        ],
        [
            clip(CLIPS[0].source, [0, 300_000]),
            clip(CLIPS[1].source, [300_000, 400_000]),
        ],
    ] {
        assert!(source(SCRIPT, LEFT, RIGHT, &pair, true, false).is_empty());
    }
}
#[test]
fn program_coverage_and_utterance_edges() {
    let spanning = "さあこれこれがいいね";
    let result = program(SCRIPT, &[(spanning, [50_000, 150_000])], &CLIPS, &[]);
    assert_eq!(result.len(), 1);
    let f = &result[0];
    assert_eq!((f.confidence, f.reading.as_str()), (Candidate, "これ"));
    assert_eq!(f.left_program, Some([50_000, 96_000]));
    assert_eq!(f.right_program, Some([96_000, 150_000]));
    assert!(program(spanning, &[(spanning, [50_000, 150_000])], &CLIPS, &[]).is_empty());
    let three = [
        CLIPS[0],
        CLIPS[1],
        clip([300_000, 400_000], [192_000, 292_000]),
    ];
    assert!(program(SCRIPT, &[(spanning, [50_000, 200_000])], &three, &[]).is_empty());
    let near = [(LEFT, [50_000, 140_000]), (RIGHT, [148_000, 200_000])];
    assert_eq!(program(SCRIPT, &near, &LONG, &[]).len(), 1);
    for gap in [[141_000, 146_000], [60_000, 61_000]] {
        assert!(program(SCRIPT, &near, &LONG, &[gap]).is_empty());
    }
    let script = "ねえきいてさあこれがいいねほんとうに";
    for (end, count) in [(143_000, 1), (40_000, 0)] {
        let found = program(
            script,
            &[
                ("ねえきいてさあこれ", [1_000, end]),
                ("これがいいねほんとうに", [145_000, 287_000]),
            ],
            &LONG,
            &[],
        );
        assert_eq!(found.len(), count);
        if let Some(f) = found.first() {
            assert_eq!((f.confidence, f.reading.as_str()), (Confirmed, "これ"));
        }
    }
}

proptest::proptest! {
    #[test]
    fn replayed_source_junctions_keep_distinct_ids(
        replays in 1_usize..6,
        offsets in proptest::collection::vec(0_i64..48_000, 6),
    ) {
        let mut clips = Vec::new();
        let mut readings = Vec::new();
        let mut start = 0;
        for offset in &offsets[..replays] {
            start += offset;
            clips.extend(CLIPS.map(|c| clip(c.source, c.program.map(|p| p + start))));
            readings.extend([(LEFT, [start + 50_000, start + 95_000]), (RIGHT, [start + 96_500, start + 150_000])]);
            start += 192_000;
        }
        let found = program(SCRIPT, &readings, &clips, &[]);
        let ids: std::collections::BTreeSet<_> = found.iter().map(|f| f.id.as_str()).collect();
        proptest::prop_assert_eq!(found.len(), replays);
        proptest::prop_assert_eq!(ids.len(), replays);
    }
}
