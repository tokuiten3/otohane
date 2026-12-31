use super::SoundcraftError;
use otohane_foundation::quoted;
use std::io::{self, Read};
use std::path::Path;
use std::process::{Command, Stdio};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const SESSION_TIMEOUT_S: u64 = 3600;

fn drain(mut pipe: impl Read + Send + 'static) -> JoinHandle<io::Result<Vec<u8>>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    })
}

fn text(bytes: Vec<u8>) -> Result<String, SoundcraftError> {
    Ok(String::from_utf8(bytes)
        .map_err(|e| e.to_string())?
        .replace("\r\n", "\n")
        .replace('\r', "\n"))
}

pub(super) fn run_configured(
    args: &[String],
    timeout_s: u64,
    cache: Option<(&Path, &str)>,
) -> Result<String, SoundcraftError> {
    let (program, rest) = args.split_first().ok_or("empty command")?;
    let mut command = Command::new(program);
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
    let stdout = child
        .stdout
        .take()
        .ok_or("missing SoundCraft stdout pipe")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("missing SoundCraft stderr pipe")?;
    let out = drain(stdout);
    let err = drain(stderr);
    let timeout = Duration::from_secs(timeout_s);
    let start = Instant::now();
    let status = loop {
        if out.is_finished() && err.is_finished() {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error.into());
                }
            }
        }
        if start.elapsed() >= timeout {
            #[cfg(unix)]
            #[expect(unsafe_code, reason = "killpg requires libc")]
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
            return Err(
                format!("Command '[{args_repr}]' timed out after {timeout_s} seconds").into(),
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    let out = out.join().map_err(|_| "stdout reader failed")??;
    let err = err.join().map_err(|_| "stderr reader failed")??;
    let out = text(out)?;
    let err = text(err)?;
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

pub(super) fn run(args: &[String]) -> Result<String, SoundcraftError> {
    run_configured(args, SESSION_TIMEOUT_S, None)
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
    run(&args)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn shell(script: &str, timeout_s: u64) -> Result<String, String> {
        run_configured(
            &["/bin/sh".into(), "-c".into(), script.into()],
            timeout_s,
            None,
        )
        .map_err(|error| error.to_string())
    }

    #[test]
    fn output_uses_unix_newlines() {
        assert_eq!(
            shell("printf 'a\\r\\nb\\rc\\n'; printf ignored >&2", 60).unwrap(),
            "a\nb\nc\n"
        );
    }

    #[test]
    fn failure_reports_the_status_and_trimmed_stderr() {
        assert_eq!(
            shell("printf partial; printf ' no plug-in\\r\\n' >&2; exit 3", 60).unwrap_err(),
            "SoundCraft command failed (3): no plug-in"
        );
        assert_eq!(
            shell("kill -TERM $$", 60).unwrap_err(),
            "SoundCraft command failed (-15): "
        );
    }

    #[test]
    fn a_missing_program_is_named() {
        let error = run(&["/missing/soundcraft".into()]).unwrap_err();
        assert!(
            error.to_string().starts_with("/missing/soundcraft: "),
            "{error}"
        );
    }

    #[test]
    fn timeout_stops_the_command_and_quotes_it() {
        assert_eq!(
            shell("sleep 30", 1).unwrap_err(),
            r#"Command '["/bin/sh", "-c", "sleep 30"]' timed out after 1 seconds"#
        );
    }
}
