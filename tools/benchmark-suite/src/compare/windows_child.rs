use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command};

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
};
use windows::core::PCWSTR;

pub(super) fn spawn(cmd: &mut Command) -> Result<(Child, OwnedHandle)> {
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    // SAFETY: CreateJobObjectW returns an owned, non-inheritable handle.
    // SetInformationJobObject reads the initialized job limits.
    let job = unsafe {
        let raw = CreateJobObjectW(None, PCWSTR::null())?;
        let job = OwnedHandle::from_raw_handle(raw.0);
        SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )?;
        job
    };

    // Assign the job before the initial thread runs, so a fast child cannot
    // spawn a process between its creation and job assignment.
    let mut child = cmd.creation_flags(CREATE_SUSPENDED.0).spawn()?;
    // SAFETY: both owned handles are live for the duration of this call.
    let assigned = unsafe {
        AssignProcessToJobObject(HANDLE(job.as_raw_handle()), HANDLE(child.as_raw_handle()))
    };
    let started = assigned
        .context("assign suspended command to Windows timeout job")
        .and_then(|()| resume_initial_thread(child.id()));
    if let Err(error) = started {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }

    Ok((child, job))
}

fn resume_initial_thread(pid: u32) -> Result<()> {
    // SAFETY: the Toolhelp calls fill an initialized THREADENTRY32. The
    // handles returned by the snapshot and OpenThread are uniquely owned.
    unsafe {
        let raw = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0)?;
        let _snapshot = OwnedHandle::from_raw_handle(raw.0);
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        Thread32First(raw, &mut entry)?;
        loop {
            if entry.th32OwnerProcessID == pid {
                let raw_thread = OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID)?;
                let _thread = OwnedHandle::from_raw_handle(raw_thread.0);
                if ResumeThread(raw_thread) == u32::MAX {
                    return Err(std::io::Error::last_os_error()).context("resume timed command");
                }
                return Ok(());
            }
            entry.dwSize = size_of::<THREADENTRY32>() as u32;
            if Thread32Next(raw, &mut entry).is_err() {
                bail!("initial thread for suspended process {pid} was not found");
            }
        }
    }
}

#[cfg(test)]
#[test]
fn timeout_terminates_the_native_process_tree() {
    use std::time::{Duration, Instant};
    use windows::Win32::Foundation::{ERROR_INVALID_PARAMETER, WAIT_OBJECT_0};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
    };

    let scratch = tempfile::tempdir().unwrap();
    let pid_path = scratch.path().join("child-pid");
    let script = "$child = Start-Process -FilePath $env:ComSpec -ArgumentList '/d /c ping -n 60 127.0.0.1 >nul' -PassThru -WindowStyle Hidden; $tmp = \"$($env:BENCH_TEST_PID_PATH).tmp\"; Set-Content -LiteralPath $tmp -Value $child.Id; Move-Item -LiteralPath $tmp -Destination $env:BENCH_TEST_PID_PATH -Force; Wait-Process -InputObject $child";
    let mut cmd = Command::new("powershell.exe");
    cmd.args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("BENCH_TEST_PID_PATH", &pid_path);

    let mut observed_pid: Option<u32> = None;
    let failsafe = Instant::now() + Duration::from_secs(30);
    let result = super::run_bounded_until(&mut cmd, || {
        if let Ok(text) = std::fs::read_to_string(&pid_path)
            && let Ok(pid) = text.trim().parse::<u32>()
        {
            observed_pid = Some(pid);
            return true;
        }
        Instant::now() >= failsafe
    });
    assert!(result.unwrap_err().to_string().contains("time limit"));
    let pid = observed_pid.expect("PowerShell test child did not signal readiness PID before failsafe");
    // SAFETY: OpenProcess yields a waitable handle if the grandchild still exists.
    let exited = unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(raw) => {
                let _process = OwnedHandle::from_raw_handle(raw.0);
                WaitForSingleObject(raw, 2000) == WAIT_OBJECT_0
            }
            Err(error) => {
                error.code() == windows::core::HRESULT::from_win32(ERROR_INVALID_PARAMETER.0)
            }
        }
    };
    assert!(exited, "grandchild {pid} survived the comparison deadline");
}
