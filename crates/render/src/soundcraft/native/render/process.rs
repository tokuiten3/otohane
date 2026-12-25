use super::SoundcraftError;
use otohane_foundation::quoted;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const SESSION_TIMEOUT: Duration = Duration::from_secs(3600);

pub fn run_with_timeout(args: &[String], timeout: Duration) -> Result<String, String> {
    run_with_timeout_typed(args, timeout).map_err(|e| e.to_string())
}
fn run_with_timeout_typed(args: &[String], timeout: Duration) -> Result<String, SoundcraftError> {
    run_configured(args, timeout, None)
}
pub(super) fn run_configured(
    args: &[String],
    timeout: Duration,
    cache: Option<(&Path, &str)>,
) -> Result<String, SoundcraftError> {
    let (program, rest) = args.split_first().ok_or("empty command")?;
    let mut command = Command::new(program);
    // A shell's experimental cache must not affect sealed builds or QC.
    command
        .env_remove("SOUNDCRAFT_INSERT_CACHE")
        .env_remove("SOUNDCRAFT_INSERT_EPOCH");
    if let Some((dir, epoch)) = cache {
        command
            .env("SOUNDCRAFT_INSERT_CACHE", dir)
            .env("SOUNDCRAFT_INSERT_EPOCH", epoch)
            .env("SOUNDCRAFT_CACHE_PLUGINS", "external");
    }
    command
        .args(rest)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }
    #[cfg(windows)]
    let mut process =
        otohane_foundation::windows::supervisor::ProcessSupervisor::spawn(&mut command)
            .map_err(|e| SoundcraftError::io_path(e, Path::new(program)))?;
    #[cfg(windows)]
    let child = &mut process.child;
    #[cfg(unix)]
    let mut child = command
        .spawn()
        .map_err(|e| SoundcraftError::io_path(e, Path::new(program)))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or("missing SoundCraft stdout pipe")?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or("missing SoundCraft stderr pipe")?;
    let out = std::thread::spawn(move || {
        let mut v = Vec::new();
        stdout.read_to_end(&mut v).map(|_| v)
    });
    let err = std::thread::spawn(move || {
        let mut v = Vec::new();
        stderr.read_to_end(&mut v).map(|_| v)
    });
    let start = Instant::now();
    let status = loop {
        if out.is_finished() && err.is_finished() {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(SoundcraftError::io(error));
                }
            }
        }
        if start.elapsed() >= timeout {
            #[cfg(unix)]
            #[expect(unsafe_code, reason = "killpg は libc 経由でしか呼べない")]
            // SAFETY: The child still owns the process group ID. If try_wait had reaped
            // the leader, the loop would already have returned its status.
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGKILL);
            }
            let _ = child.kill();
            let _ = child.wait();
            if out.is_finished() {
                let _ = out.join();
            }
            if err.is_finished() {
                let _ = err.join();
            }
            let args_repr = args
                .iter()
                .map(|s| quoted(s))
                .collect::<Vec<_>>()
                .join(", ");
            let seconds = if timeout.subsec_nanos() == 0 {
                timeout.as_secs().to_string()
            } else {
                timeout.as_secs_f64().to_string()
            };
            return Err(
                format!("Command '[{args_repr}]' timed out after {seconds} seconds").into(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = out
        .join()
        .map_err(|_| "stdout reader failed")?
        .map_err(SoundcraftError::io)?;
    let err = err
        .join()
        .map_err(|_| "stderr reader failed")?
        .map_err(SoundcraftError::io)?;
    let out = String::from_utf8(out)
        .map_err(|e| e.to_string())?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    let err = String::from_utf8(err)
        .map_err(|e| e.to_string())?
        .replace("\r\n", "\n")
        .replace('\r', "\n");
    if !status.success() {
        #[cfg(unix)]
        let code = {
            use std::os::unix::process::ExitStatusExt;
            status
                .code()
                .unwrap_or_else(|| -status.signal().unwrap_or(0))
        };
        #[cfg(not(unix))]
        let code = status.code().unwrap_or(-1);
        return Err(SoundcraftError::Command {
            code,
            stderr: err
                .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
                .to_string(),
        });
    }
    Ok(out)
}
pub fn run(args: &[String]) -> Result<String, String> {
    run_with_timeout(args, SESSION_TIMEOUT)
}

pub(super) fn run_session(
    binary: &Path,
    session: &Path,
    command: impl IntoIterator<Item = String>,
) -> Result<String, SoundcraftError> {
    let args: Vec<_> = [
        binary.to_string_lossy().into_owned(),
        "run".into(),
        "--in".into(),
        session.to_string_lossy().into_owned(),
    ]
    .into_iter()
    .chain(command)
    .collect();
    run_with_timeout_typed(&args, SESSION_TIMEOUT)
}
