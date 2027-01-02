//! Launching apps, focusing/minimizing/closing windows, opening Shell folders, and opening local Windows 11 shell panels.

use std::ffi::c_void;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use dock_core::model::{LaunchTarget, Place};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Com::{CLSCTX_LOCAL_SERVER, CoCreateInstance, IServiceProvider};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GWL_EXSTYLE, GetForegroundWindow,
    GetLastActivePopup, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsIconic, IsWindowVisible, PostMessageW, SC_CLOSE, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
    SW_SHOWNORMAL, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos,
    ShowWindow, SwitchToThisWindow, WM_CLOSE, WM_SYSCOMMAND, WS_EX_TOPMOST,
};
use windows::core::{PCWSTR, w};
use windows_core::{GUID, HRESULT, IUnknown, IUnknown_Vtbl, interface};

use crate::icons::dirs_downloads;
use crate::to_wide;

/// Launches a `.lnk`, `.exe`, or Packaged Store AUMID.
pub fn launch(target: &LaunchTarget) {
    match target {
        LaunchTarget::Link(path) => {
            let file = to_wide(&path.to_string_lossy());
            // SAFETY: `file` is a NUL-terminated buffer that lives until the end of this match arm,
            // after the call. The null parameters and directory are optional.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(file.as_ptr()),
                    PCWSTR::null(),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
        }
        LaunchTarget::Exe { path, args } => {
            let file = to_wide(&path.to_string_lossy());
            let dir = path
                .parent()
                .map(|p| to_wide(&p.to_string_lossy()))
                .unwrap_or_else(|| vec![0]);
            let params = if args.is_empty() {
                None
            } else {
                Some(to_wide(args))
            };
            // SAFETY: `file`, `params` and `dir` are NUL-terminated buffers that live until the end
            // of this match arm. `params.as_ref()` borrows the string, so its pointer does not
            // dangle.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(file.as_ptr()),
                    params
                        .as_ref()
                        .map_or(PCWSTR::null(), |p| PCWSTR(p.as_ptr())),
                    if dir.len() > 1 {
                        PCWSTR(dir.as_ptr())
                    } else {
                        PCWSTR::null()
                    },
                    SW_SHOWNORMAL,
                );
            }
        }
        LaunchTarget::Packaged(aumid) => {
            let arg = format!("shell:AppsFolder\\{aumid}");
            let Some(path) = crate::explorer_path() else {
                return;
            };
            let file = to_wide(&path.to_string_lossy());
            let params = to_wide(&arg);
            // SAFETY: `file` (Explorer) and `params` (the `shell:AppsFolder` argument) are
            // NUL-terminated buffers that live until the end of this match arm.
            unsafe {
                ShellExecuteW(
                    None,
                    w!("open"),
                    PCWSTR(file.as_ptr()),
                    PCWSTR(params.as_ptr()),
                    PCWSTR::null(),
                    SW_SHOWNORMAL,
                );
            }
        }
    }
}

/// Focuses and raises a running top-level window above any overlapping windows,
/// working reliably from a `WS_EX_NOACTIVATE` dock across both normal and elevated apps.
pub fn focus_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    let root = HWND(hwnd_val as *mut c_void);
    // SAFETY: Every window handle is passed by value and checked by Windows, so a window that
    // closes in between only makes a call fail. `target_pid` is the only out pointer and is a live
    // local. Each thread input attachment that succeeded is detached.
    unsafe {
        let target = {
            let pop = GetLastActivePopup(root);
            if !pop.0.is_null() && IsWindowVisible(pop).as_bool() {
                pop
            } else {
                root
            }
        };

        let was_iconic = IsIconic(root).as_bool();
        let fg = GetForegroundWindow();
        let cur_tid = GetCurrentThreadId();
        let mut target_pid = 0u32;
        let target_tid = GetWindowThreadProcessId(target, Some(&mut target_pid));
        let fg_tid = if !fg.0.is_null() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };

        // Temporarily share input queue with the current foreground thread (and target thread)
        // so Windows allows our non-activating dock to transfer focus above overlapping windows.
        let attached_fg =
            fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_target = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        if target_pid != 0 {
            let _ = AllowSetForegroundWindow(target_pid);
        }

        if was_iconic {
            let _ = ShowWindow(root, SW_RESTORE);
        } else {
            let _ = ShowWindow(target, SW_SHOW);
        }
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);

        if attached_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }

        // Fallback for minimized elevated windows (Task Manager) or when foreground is elevated
        // so AttachThreadInput could not attach across UIPI.
        if IsIconic(root).as_bool() || GetForegroundWindow() != target {
            SwitchToThisWindow(target, true);
        }
        if !IsIconic(root).as_bool() && GetForegroundWindow() != target {
            let ex = GetWindowLongPtrW(target, GWL_EXSTYLE) as u32;
            if ex & WS_EX_TOPMOST.0 == 0 {
                let _ = SetWindowPos(
                    target,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
                let _ = SetWindowPos(
                    target,
                    Some(HWND_NOTOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
                );
            }
            let _ = SetForegroundWindow(target);
        }
    }
}

/// Minimizes a running top-level window.
pub fn minimize_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    // SAFETY: `hwnd` is not null and is passed by value. If the window closed, `ShowWindow` fails
    // without a memory access here.
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

pub fn close_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    // SAFETY: Both messages are posted with numbers only, so no pointer goes to the other process.
    // Windows checks `hwnd`.
    unsafe {
        if PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).is_err() {
            let _ = PostMessageW(
                Some(hwnd),
                WM_SYSCOMMAND,
                WPARAM(SC_CLOSE as usize),
                LPARAM(0),
            );
        }
    }
}

/// Opens Downloads or Recycle Bin in File Explorer.
pub fn open_place(place: Place) {
    let target = match place {
        Place::Downloads => dirs_downloads()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|| "shell:Downloads".into()),
        Place::RecycleBin => "shell:RecycleBinFolder".into(),
    };
    let Some(path) = crate::explorer_path() else {
        return;
    };
    let exe = to_wide(&path.to_string_lossy());
    let arg = to_wide(&target);
    // SAFETY: `exe` and `arg` are NUL-terminated buffers that live until the function returns,
    // after the synchronous `ShellExecuteW` call.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe.as_ptr()),
            PCWSTR(arg.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

/// Opens File Explorer highlighting the executable/shortcut path on disk.
pub fn open_file_location(path: &Path) {
    let Some(explorer) = crate::explorer_path() else {
        return;
    };
    let _ = Command::new(explorer)
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// Opens Task Manager.
pub fn open_task_manager() {
    let Some(path) = crate::system_file("taskmgr.exe") else {
        return;
    };
    let exe = to_wide(&path.to_string_lossy());
    // SAFETY: `exe` is the NUL-terminated path of `taskmgr.exe` and lives until the function
    // returns. The other string arguments are static or null.
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(exe.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

// The dock does not take focus. Keyboard shortcuts would go to whichever
// window owns input, including a full-screen Remote Desktop client.
// Ask the shell in this session instead. Never fall back to simulated keys.
fn open_shell_panel(uri: PCWSTR) -> bool {
    // SAFETY: The three callers in this module pass `uri` from `w!`, so it is a static
    // NUL-terminated string. The other strings are static or null.
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            uri,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = result.0 as isize;
    if code <= 32 {
        log::warn!("Could not open local shell panel (ShellExecute code {code})");
    }
    code > 32
}

// Windows 11's Start button service. Only the first method is needed.
// ABI reference: ExplorerPatcher, TwinUIPatches.cpp, IImmersiveLauncher.
#[interface("d8d60399-a0f1-f987-5551-321fd1b49864")]
unsafe trait IImmersiveLauncher: IUnknown {
    fn show_start_view(&self, method: u32, flags: u32) -> HRESULT;
}

fn show_start() -> windows_core::Result<()> {
    const IMMERSIVE_SHELL: GUID = GUID::from_u128(0xc2f03a33_21f5_47fa_b4bb_156362a2f239);
    const LAUNCHER: GUID = GUID::from_u128(0x6f86e01c_c649_4d61_be23_f1322ddeca9d);
    const START_BUTTON: u32 = 11;
    // SAFETY: The two GUIDs are constants that outlive the calls. `QueryService` returns an
    // interface for the IID of `IImmersiveLauncher`, and its first method after `IUnknown` takes
    // two 32-bit enum values, as in the ABI reference above.
    unsafe {
        let shell: IServiceProvider =
            CoCreateInstance(&IMMERSIVE_SHELL, None, CLSCTX_LOCAL_SERVER)?;
        let launcher: IImmersiveLauncher = shell.QueryService(&LAUNCHER)?;
        launcher.show_start_view(START_BUTTON, 0).ok()
    }
}

pub fn trigger_start_menu() {
    if let Err(error) = show_start() {
        log::warn!("Could not open local Start menu: {}", error.code());
    }
}

pub fn trigger_search() {
    open_shell_panel(w!("ms-search:"));
}

pub fn trigger_quick_settings() {
    // SAFETY: `GetForegroundWindow` takes no arguments. Its result is kept only as a number to
    // compare.
    let previous = unsafe { GetForegroundWindow() }.0 as isize;
    // The trailing slash selects Quick Settings.
    if !open_shell_panel(w!("ms-actioncenter:controlcenter/")) {
        return;
    }

    // ShellHost can show the panel asynchronously while RDP keeps focus.
    // Wait off the UI thread and stop if the user switches windows.
    std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < deadline {
            let panel = crate::windows_enum::quick_settings_window();
            // SAFETY: `GetForegroundWindow` takes no arguments and can be called from this worker
            // thread.
            if unsafe { GetForegroundWindow() }.0 as isize != previous {
                return;
            }
            if let Some(panel) = panel {
                // SAFETY: `panel` is a handle value that `quick_settings_window` just found. If the
                // panel closed since then, Windows returns false.
                if !unsafe { SetForegroundWindow(panel) }.as_bool() {
                    log::debug!("Windows declined focus for Quick Settings");
                }
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    });
}

pub fn trigger_notifications_calendar() {
    open_shell_panel(w!("ms-actioncenter:"));
}
