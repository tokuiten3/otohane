use std::{
    io,
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command},
};
use windows_sys::Win32::{
    Foundation::{HANDLE, INVALID_HANDLE_VALUE},
    System::{Diagnostics::ToolHelp::*, JobObjects::*, Threading::*},
};

fn owned(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: callers transfer a newly created, valid, CloseHandle-compatible handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle) })
}

const EXIT_WAIT_MS: u32 = 10_000;

pub struct ProcessSupervisor {
    pub child: Child,
    job: OwnedHandle,
}
impl Drop for ProcessSupervisor {
    fn drop(&mut self) {
        // SAFETY: the job handle stays owned until after the call.
        unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
        // SAFETY: the child handle stays owned until after the call.
        unsafe { WaitForSingleObject(self.child.as_raw_handle(), EXIT_WAIT_MS) };
    }
}
impl ProcessSupervisor {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        // SAFETY: null requests a private unnamed job with default security.
        let job = owned(unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) })?;
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: the information class, buffer and size agree; job remains owned.
        if unsafe {
            SetInformationJobObject(
                job.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut child = command.creation_flags(CREATE_SUSPENDED).spawn()?;
        // SAFETY: both handles are live. Suspension prevents escaping children before assignment.
        let result =
            if unsafe { AssignProcessToJobObject(job.as_raw_handle(), child.as_raw_handle()) } == 0
            {
                Err(io::Error::last_os_error())
            } else {
                resume(child.id())
            };
        if let Err(e) = result {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        Ok(Self { child, job })
    }
}
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: the thread snapshot flag ignores the second argument.
    let snapshot = owned(unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) })?;
    let mut entry = THREADENTRY32 {
        dwSize: std::mem::size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    // SAFETY: entry is writable, sized and borrowed only for the call.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32OwnerProcessID == pid {
            // SAFETY: pid belongs to the suspended child and the thread id came from the snapshot.
            let thread =
                owned(unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) })?;
            // SAFETY: thread is owned with THREAD_SUSPEND_RESUME access.
            if unsafe { ResumeThread(thread.as_raw_handle()) } == u32::MAX {
                return Err(io::Error::last_os_error());
            }
            return Ok(());
        }
        // SAFETY: snapshot is open and entry remains live.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    Err(io::Error::last_os_error())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn child_runs_and_drop_stops_it() {
        let mut quick =
            ProcessSupervisor::spawn(Command::new("cmd").args(["/C", "exit 7"])).unwrap();
        assert_eq!(quick.child.wait().unwrap().code(), Some(7));
        let started = std::time::Instant::now();
        let slow = ProcessSupervisor::spawn(
            Command::new("ping")
                .args(["-n", "60", "127.0.0.1"])
                .stdout(std::process::Stdio::null()),
        )
        .unwrap();
        drop(slow);
        assert!(started.elapsed() < std::time::Duration::from_secs(30));
    }
}
