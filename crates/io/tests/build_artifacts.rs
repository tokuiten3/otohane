#![cfg(test)]

use std::{fs, io, path::Path, sync::Barrier, thread};

use otohane_io::build_artifacts::{
    inspect_build, publish_build, BuildArtifacts, BuildCheckout, BuildId, BuildInputs,
    BuildPublication, QcReuse,
};
use otohane_plan::snapshot::ContentHash;

fn hash(n: u8) -> ContentHash {
    ContentHash::parse_hex(&format!("{n:02x}").repeat(32)).unwrap()
}

fn inputs() -> BuildInputs {
    BuildInputs {
        snapshot: hash(1),
        timeline: hash(2),
        product_code_sha: hash(3),
        renderer: hash(4),
        check_contract: hash(5),
        analysis: hash(8),
        decisions: hash(9),
    }
}

fn write_artifacts(stage: &Path) -> io::Result<()> {
    let package = stage.join("soundcraft/session");
    fs::create_dir_all(&package)?;
    fs::write(package.join("program.scraft"), b"synthetic session")?;
    fs::write(stage.join("mix.wav"), b"synthetic PCM bytes")?;
    fs::write(
        stage.join("build-report.json"),
        br#"{"status":"incomplete"}"#,
    )
}

#[test]
fn build_ids_keep_their_recorded_digest() {
    assert_eq!(
        BuildId::from_inputs(inputs()).to_hex(),
        "d9d2fc50e103b1422f8155fee1e498fdb6762fb0c206433c550183f41287e854"
    );
}

#[test]
fn matching_artifacts_reuse_bytes_with_checkout_specific_qc_eligibility() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().join("WORK_Tr1");
    let id = BuildId::from_inputs(inputs());
    let clean = BuildCheckout::VerifiedClean;
    let dirty = BuildCheckout::UncommittedOrUnknown;
    assert_eq!(
        inspect_build(&project, id, clean).unwrap(),
        BuildArtifacts::Missing
    );

    let BuildPublication::Published { path } =
        publish_build(&project, id, clean, write_artifacts).unwrap()
    else {
        panic!("expected publication");
    };
    fs::write(path.join("build-report.json"), br#"{"status":"complete"}"#).unwrap();
    let mix_sha = otohane_io::snapshot::hash_path(&path.join("mix.wav"))
        .unwrap()
        .to_hex();
    for (checkout, expected) in [(clean, QcReuse::Eligible), (dirty, QcReuse::Recompute)] {
        let BuildPublication::Reused(existing) = publish_build(&project, id, checkout, |_| {
            panic!("matching artifacts should be kept")
        })
        .unwrap() else {
            panic!("expected reuse")
        };
        assert_eq!(existing.path, path);
        assert_eq!(existing.qc_reuse, expected);
        assert_eq!(
            existing.file_sha256(Path::new("mix.wav")),
            Some(mix_sha.as_str())
        );
    }
    assert_eq!(fs::read_dir(&project).unwrap().count(), 1);

    let changed = BuildId::from_inputs(BuildInputs {
        snapshot: hash(6),
        ..inputs()
    });
    assert_ne!(id, changed);
    assert_eq!(
        inspect_build(&project, changed, clean).unwrap(),
        BuildArtifacts::Missing
    );
    let BuildPublication::Published { path: dirty_path } =
        publish_build(&project, changed, dirty, write_artifacts).unwrap()
    else {
        panic!("expected initial dirty publication")
    };
    let BuildArtifacts::Verified(existing) = inspect_build(&project, changed, clean).unwrap()
    else {
        panic!("expected matching artifacts")
    };
    assert_eq!(existing.path, dirty_path);
    assert_eq!(existing.qc_reuse, QcReuse::Recompute);

    fs::write(
        path.join("soundcraft/session/program.scraft"),
        b"owner-edited",
    )
    .unwrap();
    assert!(matches!(
        inspect_build(&project, id, clean).unwrap(),
        BuildArtifacts::Conflict(_)
    ));
    let failure = publish_build(&project, id, clean, |_| {
        panic!("refuse overwriting edited files")
    })
    .unwrap_err();
    assert_eq!(failure.kind(), io::ErrorKind::AlreadyExists);
    assert_eq!(
        fs::read(path.join("soundcraft/session/program.scraft")).unwrap(),
        b"owner-edited"
    );
}

#[test]
fn concurrent_builds_publish_one_tree_with_the_winners_qc_eligibility() {
    for other in [
        BuildCheckout::VerifiedClean,
        BuildCheckout::UncommittedOrUnknown,
    ] {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path();
        let id = BuildId::from_inputs(inputs());
        let barrier = Barrier::new(2);
        let publish = |checkout| {
            publish_build(project, id, checkout, |stage| {
                barrier.wait();
                write_artifacts(stage)
            })
            .unwrap()
        };
        let (first, second) = thread::scope(|scope| {
            let a = scope.spawn(|| publish(BuildCheckout::VerifiedClean));
            let b = scope.spawn(|| publish(other));
            (a.join().unwrap(), b.join().unwrap())
        });
        assert!(matches!(
            (&first, &second),
            (
                BuildPublication::Published { .. },
                BuildPublication::Reused(_)
            ) | (
                BuildPublication::Reused(_),
                BuildPublication::Published { .. }
            )
        ));
        assert_eq!(fs::read_dir(project).unwrap().count(), 1);
        let manifest: serde_json::Value = serde_json::from_slice(
            &fs::read(project.join(id.to_hex()).join("render-manifest.json")).unwrap(),
        )
        .unwrap();
        let expected = if manifest["clean_build_checkout"] == true {
            QcReuse::Eligible
        } else {
            QcReuse::Recompute
        };
        for (checkout, reuse) in [
            (BuildCheckout::VerifiedClean, expected),
            (BuildCheckout::UncommittedOrUnknown, QcReuse::Recompute),
        ] {
            let BuildArtifacts::Verified(existing) = inspect_build(project, id, checkout).unwrap()
            else {
                panic!("winning tree must be verified")
            };
            assert_eq!(existing.qc_reuse, reuse);
        }
    }
}
