//! Standalone crash-recovery watchdog (`macos-dock-guard.exe`).
//!
//! Spawned out-of-job by `macos-dock.exe` before Explorer's Windows 11 taskbar is hidden.
//! Sleeps with 0% CPU on `WaitForMultipleObjects([host_process, stop_event])`. If `macos-dock.exe`
//! dies without signaling `stop_event`, this guard immediately restores `Shell_TrayWnd`,
//! `Shell_SecondaryTrayWnd`, and the user's original taskbar auto-hide setting.

#![windows_subsystem = "windows"]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use dock_core::config::DockConfig;
use dock_core::guard_state::{ShellStateFile, is_taskbar_class};
use windows::Win32::Foundation::{
    CloseHandle, FILETIME, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::JobObjects::{
    IsProcessInJob, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, QueryInformationJobObject,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, RegCloseKey, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetWindowsDirectoryW;
use windows::Win32::System::Threading::{
    EVENT_MODIFY_STATE, GetCurrentProcess, GetProcessTimes, INFINITE, OpenEventW, OpenProcess,
    PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    QueryFullProcessImageNameW, SYNCHRONIZATION_ACCESS_RIGHTS, SetEvent, WaitForMultipleObjects,
};
use windows::Win32::UI::Shell::{
    ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowThreadProcessId, HWND_BROADCAST, IsWindowVisible,
    SMTO_ABORTIFHUNG, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER,
    SWP_SHOWWINDOW, SendMessageTimeoutW, SetWindowPos, WM_SETTINGCHANGE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

fn runs_windows_explorer(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `h` is opened here and closed once before any return that follows. `len` starts as
    // the size of `buf`, so Windows writes only inside `buf`.
    let path = unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let r = QueryFullProcessImageNameW(
            h,
            PROCESS_NAME_FORMAT(0),
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(h);
        if r.is_err() {
            return false;
        }
        PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]))
    };
    // SAFETY: The wrapper passes the pointer and length of `buf`, so Windows cannot write past its
    // 1024 units.
    let n = unsafe { GetWindowsDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return false;
    }
    let explorer = PathBuf::from(String::from_utf16_lossy(&buf[..n])).join("explorer.exe");
    path.as_os_str().eq_ignore_ascii_case(explorer.as_os_str())
}

fn process_start_time(pid: u32) -> Option<u64> {
    // SAFETY: `h` is opened here and closed once after the query. The four `FILETIME` out pointers
    // are locals that outlive `GetProcessTimes`.
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let ok = GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u).is_ok();
        let _ = CloseHandle(h);
        ok.then_some((u64::from(c.dwHighDateTime) << 32) | u64::from(c.dwLowDateTime))
    }
}

struct TaskbarCollector {
    windows: Vec<(HWND, String, u32)>,
}

unsafe extern "system" fn enum_taskbars_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `EnumWindows` passes back the `lparam` from `find_explorer_taskbars`, a pointer to
    // its live `TaskbarCollector`. That function does not touch the collector until the enumeration
    // ends, so this is the only reference.
    unsafe {
        let col = &mut *(lparam.0 as *mut TaskbarCollector);
        let mut buf = [0u16; 64];
        let n = GetClassNameW(hwnd, &mut buf);
        if n <= 0 {
            return BOOL(1);
        }
        let class = String::from_utf16_lossy(&buf[..n as usize]);
        if !is_taskbar_class(&class) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if runs_windows_explorer(pid) {
            col.windows.push((hwnd, class, pid));
        }
    }
    BOOL(1)
}

fn find_explorer_taskbars() -> Vec<(HWND, String, u32)> {
    let mut col = TaskbarCollector {
        windows: Vec::new(),
    };
    // SAFETY: `EnumWindows` calls `enum_taskbars_cb` only before it returns, on this thread, so the
    // pointer to `col` stays valid. The callback casts it back to the same type.
    unsafe {
        let _ = EnumWindows(
            Some(enum_taskbars_cb),
            LPARAM(&mut col as *mut TaskbarCollector as isize),
        );
    }
    col.windows
}

fn restore_autohide_if_recorded(original_autohide: Option<bool>, primary_tray: Option<HWND>) {
    let Some(was_autohide) = original_autohide else {
        return;
    };
    let Some(hwnd) = primary_tray else {
        return;
    };
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        lParam: LPARAM((if was_autohide { ABS_AUTOHIDE } else { 0 } | ABS_ALWAYSONTOP) as isize),
        ..Default::default()
    };
    // SAFETY: `abd` is a live local with its true `cbSize`. `ABM_SETSTATE` reads only `hWnd` and
    // `lParam` from it, and Windows checks `hWnd`.
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

fn restore_searchbox_mode_if_recorded(original_mode: Option<u32>) {
    let Some(mode) = original_mode else {
        return;
    };
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Search");
    let val_name = to_wide("SearchboxTaskbarMode");
    let param = to_wide("ImmersiveColorSet");
    // SAFETY: `subkey`, `val_name` and `param` are NUL-terminated and live to the end of this
    // function. `hkey` is used only after a successful open and closed once. Windows copies the
    // `param` string for other processes, and this process has no window that could read it later.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_ok()
        {
            let bytes = mode.to_le_bytes();
            let _ = RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                Some(0),
                REG_DWORD,
                Some(&bytes),
            );
            let _ = RegCloseKey(hkey);
            let _ = SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(param.as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                500,
                None,
            );
        }
    }
}

fn restore_all(state_dir: &Path) {
    let state = ShellStateFile::load_from(state_dir);

    // 1. Show any recorded windows whose class, PID, and start time still match.
    if let Some(ref st) = state {
        for rec in &st.hidden_windows {
            let hwnd = HWND(rec.handle as *mut _);
            // SAFETY: The saved `hwnd` can be stale, but each call takes it by value and Windows
            // checks it, so a dead window only gives an error. `buf` and `pid` are locals that
            // outlive the calls that fill them.
            unsafe {
                let mut buf = [0u16; 64];
                let n = GetClassNameW(hwnd, &mut buf);
                if n <= 0 {
                    continue;
                }
                let class = String::from_utf16_lossy(&buf[..n as usize]);
                if class != rec.class || !is_taskbar_class(&class) {
                    continue;
                }
                let mut pid = 0u32;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == rec.pid
                    && rec.process_start_time != 0
                    && process_start_time(pid) == Some(rec.process_start_time)
                {
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        0,
                        0,
                        0,
                        0,
                        SWP_SHOWWINDOW
                            | SWP_ASYNCWINDOWPOS
                            | SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOACTIVATE,
                    );
                }
            }
        }
    }

    // 2. Sweep all hidden Explorer Shell_TrayWnd / Shell_SecondaryTrayWnd windows.
    let taskbars = find_explorer_taskbars();
    let mut primary_tray = None;
    for &(hwnd, ref class, _) in &taskbars {
        if class == "Shell_TrayWnd" && primary_tray.is_none() {
            primary_tray = Some(hwnd);
        }
        // SAFETY: `hwnd` comes from the enumeration above and is passed by value. If Explorer
        // destroyed the window since then, both calls fail without a memory access here.
        unsafe {
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_SHOWWINDOW
                        | SWP_ASYNCWINDOWPOS
                        | SWP_NOMOVE
                        | SWP_NOSIZE
                        | SWP_NOZORDER
                        | SWP_NOACTIVATE,
                );
            }
        }
    }

    // Wait briefly so Explorer finishes processing queued SWP_SHOWWINDOW.
    for _ in 0..10 {
        if taskbars
            .iter()
            // SAFETY: `h` is only a window handle value from `taskbars`. For a window that is gone,
            // Windows returns false.
            .all(|(h, _, _)| unsafe { IsWindowVisible(*h).as_bool() })
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // 3. Restore original Explorer taskbar auto-hide setting and taskbar search box mode.
    if let Some(ref st) = state {
        restore_autohide_if_recorded(st.original_autohide, primary_tray);
        restore_searchbox_mode_if_recorded(st.original_searchbox_mode);
    }

    // 4. Clear pending restore state file.
    ShellStateFile::clear_in(state_dir);
}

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
    let mut ret_len = 0u32;
    // SAFETY: `None` selects the job of this process. `info` is the structure that
    // `JobObjectExtendedLimitInformation` requires, and the length passed is its size.
    let queried = unsafe {
        QueryInformationJobObject(
            None,
            JobObjectExtendedLimitInformation,
            (&raw mut info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            Some(&mut ret_len),
        )
    };
    if queried.is_err() {
        return false;
    }
    job_limits_allow_independent_watch(info.BasicLimitInformation.LimitFlags.0)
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
    let args: Vec<String> = std::env::args().collect();

    let mut host_pid: Option<u32> = None;
    let mut ready_event: Option<String> = None;
    let mut stop_event: Option<String> = None;
    let mut state_dir: PathBuf = DockConfig::config_dir();
    let mut restore_only = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--restore" => restore_only = true,
            "--watch" if i + 1 < args.len() => {
                host_pid = args[i + 1].parse().ok();
                i += 1;
            }
            "--ready-event" if i + 1 < args.len() => {
                ready_event = Some(args[i + 1].clone());
                i += 1;
            }
            "--stop-event" if i + 1 < args.len() => {
                stop_event = Some(args[i + 1].clone());
                i += 1;
            }
            "--state-dir" if i + 1 < args.len() => {
                state_dir = PathBuf::from(&args[i + 1]);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }

    if restore_only {
        restore_all(&state_dir);
        return;
    }

    let (Some(pid), Some(ready_name), Some(stop_name)) = (host_pid, ready_event, stop_event) else {
        return;
    };

    // SAFETY: Each handle is checked when it is opened, and is closed once after its last use.
    // `ready_w` and `stop_w` are NUL-terminated and outlive the `OpenEventW` calls. `handles` holds
    // two handles that stay open during the wait.
    unsafe {
        // A fallback spawn can inherit the host's job. Never signal readiness if
        // job termination could also take the watchdog down, or the check failed.
        if !can_watch_independently() {
            return;
        }
        let Ok(host_handle) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) else {
            // Host already exited before we could attach — ensure taskbar is restored.
            restore_all(&state_dir);
            return;
        };

        let ready_w = to_wide(&ready_name);
        let stop_w = to_wide(&stop_name);
        let Ok(ready_h) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(ready_w.as_ptr())) else {
            let _ = CloseHandle(host_handle);
            return;
        };
        let Ok(stop_h) = OpenEventW(
            SYNCHRONIZATION_ACCESS_RIGHTS(0x0010_0000), // SYNCHRONIZE
            false,
            PCWSTR(stop_w.as_ptr()),
        ) else {
            let _ = CloseHandle(ready_h);
            let _ = CloseHandle(host_handle);
            return;
        };

        // Handshake with host: guard is armed!
        let _ = SetEvent(ready_h);
        let _ = CloseHandle(ready_h);

        let handles: [HANDLE; 2] = [stop_h, host_handle];
        let wait = WaitForMultipleObjects(&handles, false, INFINITE);

        let _ = CloseHandle(stop_h);
        let _ = CloseHandle(host_handle);

        // Index 0 = stop_event (clean exit); index 1 = host_handle (unexpected death!).
        if wait != WAIT_OBJECT_0 {
            // Brief settle pause so Explorer is ready if the host was killed with a session event.
            std::thread::sleep(Duration::from_millis(120));
            restore_all(&state_dir);
        }
    }
}
