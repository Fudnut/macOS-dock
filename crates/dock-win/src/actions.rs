//! Launching apps, focusing/minimizing/closing windows, opening Shell folders, and triggering Windows 11 shell shortcuts.

use std::ffi::c_void;
use std::path::Path;
use std::process::Command;

use dock_core::model::{LaunchTarget, Place};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A,
    VK_LWIN, VK_N, VK_S,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, GWL_EXSTYLE, GetForegroundWindow,
    GetLastActivePopup, GetWindowLongPtrW, GetWindowThreadProcessId, HWND_NOTOPMOST, HWND_TOPMOST,
    IsIconic, IsWindowVisible, PostMessageW, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SetForegroundWindow, SetWindowPos, ShowWindow,
    SwitchToThisWindow, WM_CLOSE, WS_EX_TOPMOST,
};
use windows::core::{PCWSTR, w};

use crate::icons::dirs_downloads;
use crate::to_wide;

/// Launches a `.lnk`, `.exe`, or Packaged Store AUMID.
pub fn launch(target: &LaunchTarget) {
    match target {
        LaunchTarget::Link(path) => {
            let file = to_wide(&path.to_string_lossy());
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
            let Some(path) = crate::explorer_path() else { return };
            let file = to_wide(&path.to_string_lossy());
            let params = to_wide(&arg);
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
        let attached_fg = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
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
    unsafe {
        let _ = ShowWindow(hwnd, SW_MINIMIZE);
    }
}

/// Requests graceful close (`WM_CLOSE`) of a running top-level window.
pub fn close_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    unsafe {
        let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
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
    let Some(path) = crate::explorer_path() else { return };
    let exe = to_wide(&path.to_string_lossy());
    let arg = to_wide(&target);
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
    let Some(explorer) = crate::explorer_path() else { return };
    let _ = Command::new(explorer)
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// Opens Task Manager.
pub fn open_task_manager() {
    let Some(path) = crate::system_file("taskmgr.exe") else { return };
    let exe = to_wide(&path.to_string_lossy());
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

fn send_key_chord(keys: &[VIRTUAL_KEY]) {
    let mut inputs = Vec::with_capacity(keys.len() * 2);
    for &vk in keys {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    ..Default::default()
                },
            },
        });
    }
    for &vk in keys.iter().rev() {
        inputs.push(INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: vk,
                    dwFlags: KEYEVENTF_KEYUP,
                    ..Default::default()
                },
            },
        });
    }
    unsafe {
        SendInput(&inputs, size_of::<INPUT>() as i32);
    }
}

/// Triggers the Windows 11 Start menu (`Win`).
pub fn trigger_start_menu() {
    send_key_chord(&[VK_LWIN]);
}

/// Triggers Windows 11 Search (`Win + S`).
pub fn trigger_search() {
    send_key_chord(&[VK_LWIN, VK_S]);
}

/// Triggers Windows 11 Quick Settings (`Win + A` — Wi-Fi, Bluetooth, Volume, Brightness).
pub fn trigger_quick_settings() {
    send_key_chord(&[VK_LWIN, VK_A]);
}

/// Triggers Windows 11 Notification Center & Calendar (`Win + N`).
pub fn trigger_notifications_calendar() {
    send_key_chord(&[VK_LWIN, VK_N]);
}
