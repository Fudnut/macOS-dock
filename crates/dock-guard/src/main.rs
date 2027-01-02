//! Standalone crash-recovery watchdog (`macos-dock-guard.exe`).
//!
//! Spawned out-of-job by `macos-dock.exe` before Explorer's Windows 11 taskbar is hidden.
//! Sleeps with 0% CPU on `WaitForMultipleObjects([host_process, stop_event])`. If `macos-dock.exe`
//! dies without signaling `stop_event`, this guard immediately restores `Shell_TrayWnd`,
//! `Shell_SecondaryTrayWnd`, and the user's original taskbar auto-hide setting.

#![windows_subsystem = "windows"]

use std::path::PathBuf;
use std::time::Duration;

use dock_core::config::DockConfig;
use dock_win::taskbar::emergency_restore_all;
use dock_win::to_wide;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, INFINITE, OpenEventW, OpenProcess, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent, WaitForMultipleObjects,
};
use windows::core::{BOOL, Owned, PCWSTR};

fn job_limits_allow_independent_watch(limit_flags: u32) -> bool {
    (limit_flags & JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE.0) == 0
}

fn can_watch_independently() -> bool {
    let mut in_job = BOOL::default();
    // SAFETY: `GetCurrentProcess` takes no arguments and returns a pseudo handle that needs no
    // close.
    let cur = unsafe { GetCurrentProcess() };
    // SAFETY: `cur` is the pseudo handle of this process, which is always valid, and `in_job` is a
    // live local `BOOL` for the result.
    if unsafe { IsProcessInJob(cur, None, &mut in_job) }.is_err() {
        return false;
    }
    if !in_job.as_bool() {
        return true;
    }
    // Windows 11 places normal desktop processes (including explorer.exe and processes spawned
    // with CREATE_BREAKAWAY_FROM_JOB) inside a benign outer desktop/PCA job without
    // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE. Refuse to arm if the active job terminates processes
    // on close or cannot be queried.
    let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    // SAFETY: `None` selects the job of this process. `info` is the structure that
    // `JobObjectExtendedLimitInformation` requires, and the length passed is its size.
    let queried = unsafe {
        QueryInformationJobObject(
            None,
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            None,
        )
    };
    queried.is_ok() && job_limits_allow_independent_watch(info.BasicLimitInformation.LimitFlags.0)
}

#[test]
fn guard_refuses_to_arm_inside_a_job() {
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, SetInformationJobObject,
    };

    // Only put a disposable test process in the kill-on-close job, never the test runner.
    const CHILD: &str = "MACOS_DOCK_TEST_JOB_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .env(CHILD, "1")
            .args(["--exact", "guard_refuses_to_arm_inside_a_job"])
            .status()
            .unwrap();
        assert!(result.success());
        return;
    }
    // SAFETY: `job` is a new handle that stays open until the child process exits. `limits` is the
    // structure that `JobObjectExtendedLimitInformation` requires, with its true size.
    unsafe {
        let job = CreateJobObjectW(None, None).unwrap();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const limits).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .unwrap();
        AssignProcessToJobObject(job, GetCurrentProcess()).unwrap();
        assert!(!can_watch_independently());
        // Don't close a KILL_ON_JOB_CLOSE job that owns the current test child before exiting.
        let _ = job;
    }
}

#[test]
fn guard_allows_benign_non_kill_job_limits() {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::JobObjects::{CreateJobObjectW, SetInformationJobObject};

    assert!(job_limits_allow_independent_watch(0));
    assert!(job_limits_allow_independent_watch(0x1800)); // Windows 11 desktop/PCA job
    assert!(!job_limits_allow_independent_watch(0x2000));
    assert!(!job_limits_allow_independent_watch(0x2800));

    // SAFETY: `job` is a new handle, used until the one `CloseHandle` at the end. `info` and
    // `queried` are the structure that `JobObjectExtendedLimitInformation` requires, each passed
    // with its true size.
    unsafe {
        let job = CreateJobObjectW(None, None).unwrap();
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        let mut ret_len = 0u32;
        QueryInformationJobObject(
            Some(job),
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            Some(&mut ret_len),
        )
        .unwrap();
        assert!(job_limits_allow_independent_watch(
            info.BasicLimitInformation.LimitFlags.0
        ));

        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        )
        .unwrap();
        let mut queried = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        QueryInformationJobObject(
            Some(job),
            JobObjectExtendedLimitInformation,
            (&raw mut queried).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            Some(&mut ret_len),
        )
        .unwrap();
        assert!(!job_limits_allow_independent_watch(
            queried.BasicLimitInformation.LimitFlags.0
        ));
        CloseHandle(job).unwrap();
    }
}

fn main() {
    let mut host_pid: Option<u32> = None;
    let mut ready_event = None;
    let mut stop_event = None;
    let mut state_dir = DockConfig::config_dir();
    let mut restore_only = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--restore" => restore_only = true,
            "--watch" => host_pid = args.next().and_then(|pid| pid.parse().ok()),
            "--ready-event" => ready_event = args.next(),
            "--stop-event" => stop_event = args.next(),
            "--state-dir" => state_dir = args.next().map_or(state_dir, PathBuf::from),
            _ => {}
        }
    }

    if restore_only {
        emergency_restore_all(&state_dir);
        return;
    }

    let (Some(pid), Some(ready_name), Some(stop_name)) = (host_pid, ready_event, stop_event) else {
        return;
    };
    // A fallback spawn can inherit the host's job. Never signal readiness if
    // job termination could also take the watchdog down, or the check failed.
    if !can_watch_independently() {
        return;
    }

    let ready_w = to_wide(&ready_name);
    let stop_w = to_wide(&stop_name);
    // SAFETY: Each opened handle gets one owner, which closes it at the end of the block.
    // `ready_w` and `stop_w` are NUL-terminated and outlive the `OpenEventW` calls. The two handles
    // in the array stay open during the wait.
    unsafe {
        let Ok(host) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            // Host already exited before we could attach — ensure taskbar is restored.
            emergency_restore_all(&state_dir);
            return;
        };
        let host = Owned::new(host);
        let Ok(ready) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready_w.as_ptr())) else {
            return;
        };
        let ready = Owned::new(ready);
        let Ok(stop) = OpenEventW(
            SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), // SYNCHRONIZE
            false,
            PCWSTR(stop_w.as_ptr()),
        ) else {
            return;
        };
        let stop = Owned::new(stop);

        // Handshake with host: guard is armed!
        let _ = SetEvent(*ready);

        // Index 0 = stop event (clean exit); index 1 = host process (unexpected death!).
        if WaitForMultipleObjects(&[*stop, *host], false, INFINITE) != WAIT_OBJECT_0 {
            // Brief settle pause so Explorer is ready if the host was killed with a session event.
            std::thread::sleep(Duration::from_millis(120));
            emergency_restore_all(&state_dir);
        }
    }
}
