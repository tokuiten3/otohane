use crate::{Error, ErrorKind, Result};
#[cfg(unix)]
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::{
    collections::BTreeMap,
    ffi::OsString,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};

const POLL_INTERVAL: Duration = Duration::from_millis(10);

#[derive(Clone)]
pub struct StageCommand {
    pub program: OsString,
    pub args: Vec<OsString>,
    pub environment: BTreeMap<OsString, OsString>,
    pub stdout: Option<PathBuf>,
}

impl StageCommand {
    fn stdout(&self) -> std::io::Result<Stdio> {
        self.stdout.as_deref().map_or_else(
            || Ok(Stdio::null()),
            |path| std::fs::File::create_new(path).map(Stdio::from),
        )
    }
}

/// Keeps API keys and `FFREPORT` out of media tools and points their temporary files at `temp`.
pub fn media_environment(temp: &Path) -> BTreeMap<OsString, OsString> {
    const ALLOW: &[&str] = &[
        "PATH",
        "LANG",
        "LC_ALL",
        "LC_CTYPE",
        "LD_LIBRARY_PATH",
        "DYLD_LIBRARY_PATH",
        "DYLD_FALLBACK_LIBRARY_PATH",
        "SYSTEMROOT",
        "WINDIR",
        "COMSPEC",
        "PATHEXT",
    ];
    let mut environment: BTreeMap<_, _> = std::env::vars_os()
        .filter(|(key, _)| {
            key.to_str()
                .is_some_and(|name| ALLOW.iter().any(|allow| name.eq_ignore_ascii_case(allow)))
        })
        .collect();
    for key in ["TMPDIR", "TEMP", "TMP"] {
        environment.insert(key.into(), temp.into());
    }
    environment
}

impl std::fmt::Debug for StageCommand {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StageCommand")
            .field("program", &self.program)
            .field("args", &self.args)
            .field("environment", &"[REDACTED]")
            .finish()
    }
}

#[cfg(unix)]
mod unix {
    use super::*;
    use std::process::Child;
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Leader {
        Owned,
        Reaped,
        ReapedElsewhere,
    }

    enum Exit {
        Running,
        Exited,
        ReapedElsewhere,
    }

    pub(super) struct Running {
        name: &'static str,
        child: Child,
        leader: Leader,
    }

    impl Running {
        pub(super) fn start(name: &'static str, spec: &StageCommand) -> Result<Self> {
            let mut command = Command::new(&spec.program);
            command
                .args(&spec.args)
                .env_clear()
                .envs(&spec.environment)
                .stdin(Stdio::null())
                .stdout(spec.stdout()?)
                .stderr(Stdio::null());
            command.process_group(0);
            let child = command.spawn().map_err(|e| {
                if e.kind() == std::io::ErrorKind::NotFound {
                    Error::new(ErrorKind::RuntimeUnavailable, e.to_string())
                } else {
                    Error::from(e)
                }
            })?;
            Ok(Self {
                name,
                child,
                leader: Leader::Owned,
            })
        }

        pub(super) fn poll(&mut self) -> Result<bool> {
            if self.leader != Leader::Owned {
                return Ok(true);
            }
            match self.exited_unreaped()? {
                Exit::Running => Ok(false),
                Exit::ReapedElsewhere => {
                    self.leader = Leader::ReapedElsewhere;
                    Err(Error::new(
                        ErrorKind::ChildReaped,
                        "stage process was already reaped",
                    ))
                }
                Exit::Exited => {
                    let status = self.kill_group_then_reap_leader()?;
                    if !status.success() {
                        let code = status
                            .code()
                            .unwrap_or_else(|| -status.signal().unwrap_or(1));
                        return Err(Error::runtime(format!(
                            "stage {} failed with exit code {code}: [stderr redacted]",
                            self.name
                        )));
                    }
                    Ok(true)
                }
            }
        }

        fn exited_unreaped(&self) -> std::io::Result<Exit> {
            loop {
                // SAFETY: zero is a valid initial value for the waitid output record.
                let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
                // SAFETY: info is a live out-parameter. WNOWAIT leaves the child available for wait.
                let rc = unsafe {
                    libc::waitid(
                        libc::P_PID,
                        self.child.id(),
                        &mut info,
                        libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
                    )
                };
                if rc == 0 {
                    // SAFETY: waitid returned a SIGCHLD record or a zeroed pid for WNOHANG.
                    return Ok(if unsafe { info.si_pid() } == 0 {
                        Exit::Running
                    } else {
                        Exit::Exited
                    });
                }
                let error = std::io::Error::last_os_error();
                match error.raw_os_error() {
                    Some(libc::EINTR) => continue,
                    Some(libc::ECHILD) => return Ok(Exit::ReapedElsewhere),
                    _ => return Err(error),
                }
            }
        }

        fn stop_group(&mut self, signal: i32) {
            // SAFETY: killpg takes only integers. The pgid still names this worker's group: `start`
            // made the child a group leader and callers hold Leader::Owned before reaping.
            unsafe {
                libc::killpg(self.child.id() as libc::pid_t, signal);
            }
        }

        fn kill_group_then_reap_leader(&mut self) -> std::io::Result<std::process::ExitStatus> {
            self.stop_group(libc::SIGKILL);
            loop {
                match self.child.wait() {
                    Ok(status) => {
                        self.leader = Leader::Reaped;
                        return Ok(status);
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(error) => {
                        if error.raw_os_error() == Some(libc::ECHILD) {
                            self.leader = Leader::ReapedElsewhere;
                        }
                        return Err(error);
                    }
                }
            }
        }
    }
    impl Drop for Running {
        fn drop(&mut self) {
            let mut terminated = false;
            let deadline = Instant::now() + Duration::from_secs(5);
            while self.leader == Leader::Owned {
                let expired = Instant::now() >= deadline;
                match self.exited_unreaped() {
                    Ok(Exit::ReapedElsewhere) => self.leader = Leader::ReapedElsewhere,
                    Ok(Exit::Exited) => {
                        let _ = self.kill_group_then_reap_leader();
                        break;
                    }
                    Ok(Exit::Running) | Err(_) if expired => {
                        let _ = self.kill_group_then_reap_leader();
                        break;
                    }
                    Ok(Exit::Running) | Err(_) => {
                        if !terminated {
                            self.stop_group(libc::SIGTERM);
                            terminated = true;
                        }
                        thread::sleep(POLL_INTERVAL);
                    }
                }
            }
        }
    }

    struct SignalState {
        users: usize,
        int: Option<libc::sigaction>,
        term: Option<libc::sigaction>,
    }
    static SIGNAL_STATE: std::sync::Mutex<SignalState> = std::sync::Mutex::new(SignalState {
        users: 0,
        int: None,
        term: None,
    });
    pub(super) static RECEIVED_SIGNAL: std::sync::atomic::AtomicI32 =
        std::sync::atomic::AtomicI32::new(0);
    pub(super) static UNREPORTED_SIGNAL: std::sync::atomic::AtomicI32 =
        std::sync::atomic::AtomicI32::new(0);
    extern "C" fn capture_signal(signal: libc::c_int) {
        UNREPORTED_SIGNAL.store(signal, Ordering::SeqCst);
        RECEIVED_SIGNAL.store(signal, Ordering::SeqCst);
    }
    pub(super) struct SignalScope;
    impl SignalScope {
        pub(super) fn enter() -> Result<Self> {
            let mut state = SIGNAL_STATE
                .lock()
                .map_err(|_| Error::runtime("signal lock poisoned"))?;
            if state.users == 0 {
                UNREPORTED_SIGNAL.store(0, Ordering::SeqCst);
                RECEIVED_SIGNAL.store(0, Ordering::SeqCst);
                // SAFETY: sigaction is a plain C struct; all-zero means default handler, no flags.
                let [mut action, mut int, mut term] =
                    unsafe { std::mem::zeroed::<[libc::sigaction; 3]>() };
                action.sa_sigaction = capture_signal as *const () as usize;
                // SAFETY: `action.sa_mask` is a live sigset_t.
                unsafe {
                    libc::sigemptyset(&mut action.sa_mask);
                }
                // SAFETY: `action` and `int` are live. `capture_signal` matches the one-argument
                // handler ABI selected by sa_flags = 0 and only stores to an atomic, which is
                // async-signal-safe.
                if unsafe { libc::sigaction(libc::SIGINT, &action, &mut int) } != 0 {
                    return Err(std::io::Error::last_os_error().into());
                }
                // SAFETY: as for SIGINT, with `term` receiving the previous action.
                if unsafe { libc::sigaction(libc::SIGTERM, &action, &mut term) } != 0 {
                    let error = std::io::Error::last_os_error();
                    // SAFETY: `int` is the action the kernel returned for SIGINT just above.
                    unsafe {
                        libc::sigaction(libc::SIGINT, &int, std::ptr::null_mut());
                    }
                    return Err(error.into());
                }
                state.int = Some(int);
                state.term = Some(term);
            }
            state.users += 1;
            Ok(Self)
        }
    }
    impl Drop for SignalScope {
        fn drop(&mut self) {
            let pending = {
                let mut state = SIGNAL_STATE
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                state.users -= 1;
                if state.users == 0 {
                    if let Some(int) = state.int.take() {
                        // SAFETY: `int` is the SIGINT action the kernel returned in `enter`.
                        unsafe {
                            libc::sigaction(libc::SIGINT, &int, std::ptr::null_mut());
                        }
                    }
                    if let Some(term) = state.term.take() {
                        // SAFETY: `term` is the SIGTERM action the kernel returned in `enter`.
                        unsafe {
                            libc::sigaction(libc::SIGTERM, &term, std::ptr::null_mut());
                        }
                    }
                    RECEIVED_SIGNAL.store(0, Ordering::SeqCst);
                    UNREPORTED_SIGNAL.swap(0, Ordering::SeqCst)
                } else {
                    0
                }
            };
            if pending != 0 {
                // SAFETY: `pending` was captured from SIGINT or SIGTERM and the previous
                // signal disposition has already been restored above.
                unsafe {
                    libc::raise(pending);
                }
            }
        }
    }
}
#[cfg(unix)]
use unix::{Running, SignalScope, RECEIVED_SIGNAL, UNREPORTED_SIGNAL};
#[cfg(windows)]
struct Running {
    name: &'static str,
    process: otohane_foundation::windows::supervisor::ProcessSupervisor,
}
#[cfg(windows)]
impl Running {
    fn start(name: &'static str, spec: &StageCommand) -> Result<Self> {
        let mut cmd = Command::new(&spec.program);
        cmd.args(&spec.args)
            .env_clear()
            .envs(&spec.environment)
            .stdin(Stdio::null())
            .stdout(spec.stdout()?)
            .stderr(Stdio::null());
        let process = otohane_foundation::windows::supervisor::ProcessSupervisor::spawn(&mut cmd)
            .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                Error::new(ErrorKind::RuntimeUnavailable, e.to_string())
            } else {
                e.into()
            }
        })?;
        Ok(Self { name, process })
    }
    fn poll(&mut self) -> Result<bool> {
        match self.process.child.try_wait()? {
            None => Ok(false),
            Some(s) if s.success() => Ok(true),
            Some(s) => Err(Error::runtime(format!(
                "stage {} failed with exit code {}: [stderr redacted]",
                self.name,
                s.code().unwrap_or(-1)
            ))),
        }
    }
}
pub fn run(
    name: &'static str,
    command: &StageCommand,
    timeout: Duration,
    cancelled: &AtomicBool,
) -> Result<()> {
    if timeout.is_zero() {
        return Err(Error::value("stage timeout must be positive"));
    }
    #[cfg(unix)]
    let _signals = SignalScope::enter()?;
    let deadline = Instant::now()
        .checked_add(timeout)
        .ok_or_else(|| Error::value("stage timeout is too large"))?;
    let checkpoint = || {
        #[cfg(windows)]
        let signal = 0;
        #[cfg(unix)]
        let signal = RECEIVED_SIGNAL.load(Ordering::SeqCst);
        if signal != 0 {
            #[cfg(unix)]
            UNREPORTED_SIGNAL.store(0, Ordering::SeqCst);
            Err(Error::signal(signal))
        } else if cancelled.load(Ordering::SeqCst) {
            Err(Error::new(ErrorKind::BatchCancelled, "batch cancelled"))
        } else if Instant::now() >= deadline {
            Err(Error::new(ErrorKind::StageTimeout, "stage timed out"))
        } else {
            Ok(())
        }
    };
    checkpoint()?;
    let mut process = match Running::start(name, command) {
        Ok(process) => process,
        Err(error) => {
            checkpoint()?;
            return Err(error);
        }
    };
    loop {
        checkpoint()?;
        match process.poll() {
            Ok(true) => return checkpoint(),
            Ok(false) => {}
            Err(error) => {
                checkpoint()?;
                return Err(error);
            }
        }
        thread::sleep(POLL_INTERVAL);
    }
}
