//! Launching apps, focusing/minimizing/closing windows, opening Shell folders, and triggering Windows 11 shell shortcuts.

use std::ffi::c_void;
use std::path::Path;
use std::process::Command;

use dock_core::model::{LaunchTarget, Place};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput, VIRTUAL_KEY, VK_A,
    VK_LWIN, VK_N, VK_S,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetForegroundWindow, GetWindowThreadProcessId, IsIconic,
    PostMessageW, SW_MINIMIZE, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL, SetForegroundWindow, ShowWindow,
    SwitchToThisWindow, WM_CLOSE,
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
            let file = to_wide("explorer.exe");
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

/// Focuses and restores a running top-level window cleanly, including minimized elevated
/// windows (such as Task Manager) where `ShowWindow(SW_RESTORE)` is blocked by UIPI.
pub fn focus_window(hwnd_val: isize) {
    if hwnd_val == 0 {
        return;
    }
    let hwnd = HWND(hwnd_val as *mut c_void);
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
        let was_iconic = IsIconic(hwnd).as_bool();
        if was_iconic {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        let _ = SetForegroundWindow(hwnd);

        // Fallback for elevated/admin windows (e.g. Task Manager) or foreground-lock cases:
        // Windows UIPI blocks `ShowWindow(SW_RESTORE)` from medium integrity, whereas
        // `SwitchToThisWindow(hwnd, true)` restores and brings the window to the front cleanly.
        if IsIconic(hwnd).as_bool() || GetForegroundWindow() != hwnd {
            SwitchToThisWindow(hwnd, true);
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
    let exe = to_wide("explorer.exe");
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
    let _ = Command::new("explorer.exe")
        .arg(format!("/select,{}", path.display()))
        .spawn();
}

/// Opens Task Manager.
pub fn open_task_manager() {
    let exe = to_wide("taskmgr.exe");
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
