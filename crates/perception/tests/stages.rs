#![cfg(test)]
#![cfg(unix)]
use otohane_perception::{
    stage::{run, StageCommand},
    ErrorKind,
};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::Duration,
};

fn command(script: &str, dir: &Path) -> StageCommand {
    StageCommand {
        program: "/bin/sh".into(),
        args: vec![
            "-c".into(),
            script.into(),
            "worker".into(),
            dir.as_os_str().into(),
        ],
        environment: BTreeMap::from([(OsString::from("PATH"), OsString::from("/bin:/usr/bin"))]),
        stdout: None,
    }
}

#[test]
fn stage_stdout_goes_to_a_new_file() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("out.txt");
    let mut spec = command("printf 1.5", dir.path());
    spec.stdout = Some(out.clone());
    let once = || {
        run(
            "probe",
            &spec,
            Duration::from_secs(5),
            &AtomicBool::new(false),
        )
    };
    once().unwrap();
    assert_eq!(std::fs::read_to_string(&out).unwrap(), "1.5");
    assert!(once().is_err());
}
fn pid(dir: &Path, name: &str) -> Option<i32> {
    let raw = std::fs::read_to_string(dir.join(name)).ok()?;
    Some(raw.trim().parse().unwrap())
}
fn assert_reaped(pid: i32) {
    // SAFETY: kill takes only integers; signal 0 probes for existence and delivers nothing.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1, "worker {pid} remains");
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
}
fn assert_reaped_if_recorded(dir: &Path, name: &str) {
    if let Some(pid) = pid(dir, name) {
        assert_reaped(pid);
    }
}
fn cancel_during_run() -> (Arc<AtomicBool>, thread::JoinHandle<()>) {
    let cancel = Arc::new(AtomicBool::new(false));
    let signal = cancel.clone();
    let canceller = thread::spawn(move || {
        thread::sleep(Duration::from_millis(120));
        signal.store(true, Ordering::SeqCst);
    });
    (cancel, canceller)
}

#[test]
fn synthetic_stage_success_failure_timeout_cancel_and_reaping() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    run(
        "prepare",
        &command(
            "echo $$ > \"$1/spid.tmp\" && mv \"$1/spid.tmp\" \"$1/spid\"; echo done > \"$1/single-result\"",
            root,
        ),
        Duration::from_secs(3),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("single-result")).unwrap(),
        "done\n"
    );
    assert_reaped(pid(root, "spid").expect("successful worker records its pid"));
    let error = run(
        "prepare",
        &command(
            "echo $$ > \"$1/sfpid.tmp\" && mv \"$1/sfpid.tmp\" \"$1/sfpid\"; echo synthetic-error >&2; exit 7",
            root,
        ),
        Duration::from_secs(3),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert!(error
        .message
        .contains("prepare failed with exit code 7: [stderr redacted]"));
    assert_reaped(pid(root, "sfpid").expect("failed worker records its pid"));
    assert_eq!(
        run(
            "prepare",
            &command("echo $$ > \"$1/stimeout.tmp\" && mv \"$1/stimeout.tmp\" \"$1/stimeout\"; exec /bin/sleep 30", root),
            Duration::from_millis(120),
            &AtomicBool::new(false)
        )
        .unwrap_err()
        .kind,
        ErrorKind::StageTimeout
    );
    assert_reaped_if_recorded(root, "stimeout");
    let (cancel, canceller) = cancel_during_run();
    assert_eq!(
        run(
            "prepare",
            &command("echo $$ > \"$1/scancel.tmp\" && mv \"$1/scancel.tmp\" \"$1/scancel\"; exec /bin/sleep 30", root),
            Duration::from_secs(3),
            &cancel
        )
        .unwrap_err()
        .kind,
        ErrorKind::BatchCancelled
    );
    canceller.join().unwrap();
    assert_reaped_if_recorded(root, "scancel");
}

#[test]
fn timeout_stops_descendant_group() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let worker = command("( /bin/sleep 0.5; touch \"$1/escaped\" ) & wait", root);
    assert_eq!(
        run(
            "stage",
            &worker,
            Duration::from_millis(150),
            &AtomicBool::new(false)
        )
        .unwrap_err()
        .kind,
        ErrorKind::StageTimeout
    );
    thread::sleep(Duration::from_millis(600));
    assert!(
        !root.join("escaped").exists(),
        "descendant survived its owned process group"
    );
}

#[test]
fn debug_output_redacts_the_environment() {
    let dir = tempfile::tempdir().unwrap();
    let mut command = command("exit 0", dir.path());
    command
        .environment
        .insert("API_TOKEN".into(), "synthetic-secret-value".into());
    assert!(!format!("{command:?}").contains("synthetic-secret-value"));
}

#[test]
fn timeout_sends_term_then_kills_after_grace() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let worker = command("trap 'echo term > \"$1/term\"' TERM; echo $$ > \"$1/pid.tmp\" && mv \"$1/pid.tmp\" \"$1/pid\"; while :; do /bin/sleep 1; done",root);
    let started = std::time::Instant::now();
    assert_eq!(
        run(
            "stage",
            &worker,
            Duration::from_millis(200),
            &AtomicBool::new(false)
        )
        .unwrap_err()
        .kind,
        ErrorKind::StageTimeout
    );
    assert!(started.elapsed() >= Duration::from_secs(5));
    assert!(root.join("term").exists());
    assert_reaped_if_recorded(root, "pid");
}

static SEEN: AtomicBool = AtomicBool::new(false);

fn install_handler(signal: i32) {
    extern "C" fn record(_: i32) {
        SEEN.store(true, Ordering::SeqCst);
    }
    // SAFETY: sigaction is a plain C struct; all-zero means default handler, no flags.
    let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
    action.sa_sigaction = record as *const () as usize;
    // SAFETY: `action.sa_mask` is a live sigset_t.
    unsafe {
        libc::sigemptyset(&mut action.sa_mask);
    }
    // SAFETY: `action` is live and `record` matches the one-argument handler ABI selected by
    // sa_flags = 0; it only stores to an atomic, which is async-signal-safe.
    let status = unsafe { libc::sigaction(signal, &action, std::ptr::null_mut()) };
    assert_eq!(status, 0);
}

#[test]
fn signal_handler_is_restored() {
    const MARKER: &str = "OTOHANE_TEST_SIGNAL_CHILD";
    if let Ok(raw_signal) = std::env::var(MARKER) {
        let selected: i32 = raw_signal.parse().unwrap();
        install_handler(selected);
        let dir = tempfile::tempdir().unwrap();
        let plan = command("exec /bin/sleep 30", dir.path());
        let sender = thread::spawn(move || {
            thread::sleep(Duration::from_millis(200));
            // SAFETY: getpid takes no arguments and cannot fail.
            let own = unsafe { libc::getpid() };
            // SAFETY: kill takes only integers; the signal goes to this test process, which
            // has a handler installed for it.
            unsafe {
                libc::kill(own, selected);
            }
        });
        let error = run(
            "stage",
            &plan,
            Duration::from_secs(10),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::Signal);
        assert_eq!(error.message, format!("termination signal {selected}"));
        assert_eq!(error.message, format!("termination signal {selected}"));
        sender.join().unwrap();
        assert!(!SEEN.load(Ordering::SeqCst));
        // SAFETY: raise takes only an integer; `install_handler` set a handler for it.
        unsafe {
            libc::raise(selected);
        }
        assert!(SEEN.load(Ordering::SeqCst));
    } else {
        for selected in [libc::SIGINT, libc::SIGTERM] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "signal_handler_is_restored"])
                .env(MARKER, selected.to_string())
                .status()
                .unwrap();
            assert!(status.success());
        }
    }
}

#[test]
fn concurrent_jobs_keep_cancellation_independent() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let (sender, receiver) = std::sync::mpsc::channel();
    let flag = Arc::new(AtomicBool::new(false));
    let stopped = flag.clone();
    let first_root = root.clone();
    let first = thread::spawn(move || {
        let worker = command(
            "echo started > \"$1/ready\"; exec /bin/sleep 30",
            &first_root,
        );
        sender.send(()).unwrap();
        run("stage", &worker, Duration::from_secs(10), &stopped)
    });
    receiver.recv().unwrap();
    let end = std::time::Instant::now() + Duration::from_secs(2);
    while !root.join("ready").exists() && std::time::Instant::now() < end {
        thread::sleep(Duration::from_millis(5));
    }
    assert!(root.join("ready").exists());
    flag.store(true, Ordering::SeqCst);
    let second = command("echo success > \"$1/second\"", &root);
    run(
        "stage",
        &second,
        Duration::from_secs(2),
        &AtomicBool::new(false),
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(root.join("second")).unwrap(),
        "success\n"
    );
    assert_eq!(
        first.join().unwrap().unwrap_err().kind,
        ErrorKind::BatchCancelled
    );
}

#[test]
fn concurrent_signal_scope_restores_only_after_last_job() {
    const MARKER: &str = "OTOHANE_TEST_MULTI_SIGNAL_CHILD";
    if std::env::var_os(MARKER).is_some() {
        install_handler(libc::SIGTERM);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let long_root = root.clone();
        let long = thread::spawn(move || {
            let plan = command("echo ready > \"$1/ready\"; exec /bin/sleep 30", &long_root);
            run(
                "stage",
                &plan,
                Duration::from_secs(10),
                &AtomicBool::new(false),
            )
        });
        let end = std::time::Instant::now() + Duration::from_secs(2);
        while !root.join("ready").exists() && std::time::Instant::now() < end {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(root.join("ready").exists());
        let short = command("exit 0", &root);
        run(
            "stage",
            &short,
            Duration::from_secs(2),
            &AtomicBool::new(false),
        )
        .unwrap();
        // SAFETY: raise takes only an integer; this child process has a SIGTERM handler.
        unsafe {
            libc::raise(libc::SIGTERM);
        }
        assert_eq!(long.join().unwrap().unwrap_err().kind, ErrorKind::Signal);
        assert!(!SEEN.load(Ordering::SeqCst));
        // SAFETY: raise takes only an integer; this child process has a SIGTERM handler.
        unsafe {
            libc::raise(libc::SIGTERM);
        }
        assert!(SEEN.load(Ordering::SeqCst));
    } else {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "concurrent_signal_scope_restores_only_after_last_job",
            ])
            .env(MARKER, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn terminated_worker_returns_without_full_grace_delay() {
    let dir = tempfile::tempdir().unwrap();
    let plan = command("exec /bin/sleep 30", dir.path());
    let start = std::time::Instant::now();
    assert_eq!(
        run(
            "stage",
            &plan,
            Duration::from_millis(100),
            &AtomicBool::new(false)
        )
        .unwrap_err()
        .kind,
        ErrorKind::StageTimeout
    );
    assert!(start.elapsed() < Duration::from_secs(2));
}

#[test]
fn unreported_signal_during_cleanup_is_reraised() {
    const MARKER: &str = "OTOHANE_TEST_UNREPORTED_SIGNAL_CHILD";
    if std::env::var_os(MARKER).is_some() {
        install_handler(libc::SIGTERM);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let worker = command(
            "trap 'echo trapped > \"$1/trapped\"; /bin/sleep 0.3; exit 0' TERM; while :; do /bin/sleep 0.1; done",
            &root,
        );
        let flag_dir = root.clone();
        let sender = thread::spawn(move || {
            let end = std::time::Instant::now() + Duration::from_secs(3);
            while !flag_dir.join("trapped").exists() && std::time::Instant::now() < end {
                thread::sleep(Duration::from_millis(5));
            }
            assert!(flag_dir.join("trapped").exists());
            // SAFETY: getpid takes no arguments and cannot fail.
            let own = unsafe { libc::getpid() };
            // SAFETY: kill takes only integers; this test process has a SIGTERM handler.
            unsafe {
                libc::kill(own, libc::SIGTERM);
            }
        });
        let error = run(
            "stage",
            &worker,
            Duration::from_millis(150),
            &AtomicBool::new(false),
        )
        .unwrap_err();
        assert_eq!(error.kind, ErrorKind::StageTimeout);
        sender.join().unwrap();
        assert!(SEEN.load(Ordering::SeqCst));
    } else {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "unreported_signal_during_cleanup_is_reraised"])
            .env(MARKER, "1")
            .status()
            .unwrap();
        assert!(status.success());
    }
}

#[test]
fn missing_runtime_is_unavailable() {
    let dir = tempfile::tempdir().unwrap();
    let mut missing = command("exit 0", dir.path());
    missing.program = dir.path().join("missing-runtime").into_os_string();
    let plan = missing;
    let error = run(
        "stage",
        &plan,
        Duration::from_secs(1),
        &AtomicBool::new(false),
    )
    .unwrap_err();
    assert_eq!(error.kind, ErrorKind::RuntimeUnavailable);
}
