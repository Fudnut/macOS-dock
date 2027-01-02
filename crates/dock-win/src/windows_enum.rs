//! Live Windows 11 top-level running window discovery, foreground resolution, and fullscreen detection.

use std::ffi::c_void;
use std::path::PathBuf;

use dock_core::geometry::Rect;
use dock_core::model::RunningWindow;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor,
    GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};
use windows::core::{BOOL, Owned, PWSTR, w};

use crate::from_wide_slice;

const EXPLORER_ID: &str = "Microsoft.Windows.Explorer";

fn verified_app_id(exe: Option<&str>, reported: Option<String>) -> Option<String> {
    // Explorer pins can have only an app ID. Reserve it for the system binary.
    if let Some(path) = exe
        && let Some(expected) = crate::explorer_path()
        && path.eq_ignore_ascii_case(&expected.to_string_lossy())
    {
        return Some(EXPLORER_ID.into());
    }
    reported.filter(|id| !id.eq_ignore_ascii_case(EXPLORER_ID))
}

#[test]
fn explorer_id_requires_the_windows_binary() {
    let explorer = crate::explorer_path().unwrap();
    assert_eq!(
        verified_app_id(explorer.to_str(), None).as_deref(),
        Some(EXPLORER_ID)
    );
    let other = Some(r"C:\Other\explorer.exe");
    assert_eq!(verified_app_id(other, Some(EXPLORER_ID.into())), None);
    assert_eq!(verified_app_id(None, Some(EXPLORER_ID.into())), None);
    assert_eq!(
        verified_app_id(other, Some("Other".into())).as_deref(),
        Some("Other")
    );
}

pub(crate) fn process_exe_and_aumid(pid: u32) -> (Option<String>, Option<String>) {
    let mut exe = [0u16; 1024];
    let mut exe_len = exe.len() as u32;
    let mut id = [0u16; 512];
    let mut id_len = id.len() as u32;
    // SAFETY: `exe_len` and `id_len` are the sizes of `exe` and `id`, so Windows writes only inside
    // those buffers. The new process handle gets one owner, which closes it.
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, None);
        };
        let process = Owned::new(process);
        let exe = QueryFullProcessImageNameW(
            *process,
            PROCESS_NAME_FORMAT(0),
            PWSTR(exe.as_mut_ptr()),
            &mut exe_len,
        )
        .is_ok()
        .then(|| from_wide_slice(&exe));
        let aumid = GetApplicationUserModelId(*process, &mut id_len, Some(PWSTR(id.as_mut_ptr())))
            .is_ok()
            .then(|| from_wide_slice(&id))
            .filter(|id| !id.is_empty());
        let aumid = verified_app_id(exe.as_deref(), aumid);
        (exe, aumid)
    }
}

pub(crate) fn runs_file(pid: u32, file: Option<PathBuf>) -> bool {
    process_exe_and_aumid(pid)
        .0
        .zip(file)
        .is_some_and(|(exe, file)| file.as_os_str().eq_ignore_ascii_case(exe))
}

fn is_cloaked(hwnd: HWND) -> bool {
    let mut cloaked = 0u32;
    // SAFETY: `DWMWA_CLOAKED` returns a 4-byte value. `cloaked` is a live `u32` and its size is
    // passed.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&raw mut cloaked).cast::<c_void>(),
            size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
    }
}

/// Only transfer focus to the visible Windows panel owned by the system ShellHost.
pub(crate) fn quick_settings_window() -> Option<HWND> {
    let mut pid = 0;
    // SAFETY: The class name is a static string and `pid` is a live local. `hwnd` is only passed by
    // value, and a panel that closes in between makes the calls fail.
    let panel = unsafe {
        let hwnd = FindWindowW(w!("ControlCenterWindow"), None).ok()?;
        if !IsWindowVisible(hwnd).as_bool() || is_cloaked(hwnd) {
            return None;
        }
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        hwnd
    };
    runs_file(pid, crate::system_file("ShellHost.exe")).then_some(panel)
}

pub(crate) fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: The wrapper passes the pointer and length of `buf`, so Windows cannot write past its
    // 128 units.
    unsafe { GetClassNameW(hwnd, &mut buf) };
    from_wide_slice(&buf)
}

fn window_title(hwnd: HWND) -> String {
    // SAFETY: `hwnd` is passed by value, and an invalid window gives a length of 0. The wrapper
    // passes the pointer and length of `buf`. If the title grew since the length call, Windows
    // truncates it.
    unsafe {
        let mut buf = vec![0u16; GetWindowTextLengthW(hwnd) as usize + 1];
        GetWindowTextW(hwnd, &mut buf);
        from_wide_slice(&buf)
    }
}

fn is_ignored_shell_class(class: &str) -> bool {
    matches!(
        class,
        "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "Windows.UI.Core.CoreWindow"
            | "Shell_InputSwitchTopLevelWindow"
            | "Xaml_WindowedPopupClass"
            | "ForegroundStaging"
            | "MultitaskingViewFrame"
    )
}

fn running_window(hwnd: HWND) -> Option<RunningWindow> {
    // SAFETY: `hwnd` is passed by value and checked by Windows, and `pid` is a live local.
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return None;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let is_app = ex & WS_EX_APPWINDOW.0 != 0;
        let is_tool = ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
            || GetWindow(hwnd, GW_OWNER).is_ok_and(|owner| !owner.0.is_null());
        if pid == std::process::id() || (is_tool && !is_app) || is_cloaked(hwnd) {
            return None;
        }

        let class = window_class(hwnd);
        let title = window_title(hwnd);
        if is_ignored_shell_class(&class) || (title.is_empty() && !is_app) {
            return None;
        }

        let (exe, aumid) = process_exe_and_aumid(pid);
        // Skip explorer desktop shell host windows that aren't File Explorer folders.
        if aumid.as_deref() == Some(EXPLORER_ID)
            && !matches!(class.as_str(), "CabinetWClass" | "ExploreWClass")
        {
            return None;
        }

        Some(RunningWindow {
            hwnd: hwnd.0 as isize,
            title,
            exe,
            aumid,
            minimized: IsIconic(hwnd).as_bool(),
        })
    }
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `EnumWindows` passes back the `lparam` from `list_running_windows`, a pointer to its
    // live `Vec`. That function does not touch the `Vec` until the enumeration ends, so this is the
    // only reference.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<RunningWindow>) };
    out.extend(running_window(hwnd));
    BOOL(1)
}

/// Lists all visible, uncloaked user application windows on the active virtual desktop.
pub fn list_running_windows() -> Vec<RunningWindow> {
    let mut out = Vec::new();
    // SAFETY: `EnumWindows` calls `enum_windows_cb` only before it returns, on this thread, so the
    // pointer to `out` stays valid. The callback casts it back to the same type.
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut out as *mut Vec<RunningWindow> as isize),
        );
    }
    out
}

/// Resolves the root application HWND that currently holds foreground focus.
pub fn foreground_app_hwnd() -> isize {
    // SAFETY: All calls take and return window handles by value, and the code handles a null
    // result. Windows checks a handle that became stale.
    unsafe {
        let fg = GetForegroundWindow();
        let has_button = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32 & WS_EX_APPWINDOW.0 != 0;
        let owner = GetAncestor(fg, GA_ROOTOWNER);
        let chosen = if has_button || owner.0.is_null() {
            fg
        } else {
            owner
        };
        chosen.0 as isize
    }
}

/// Returns true if a genuine fullscreen application (game, video player, F11 browser) covers `monitor`.
pub fn is_fullscreen_on_monitor(monitor: Rect) -> bool {
    // SAFETY: `fg` is passed by value and checked by Windows. `DWMWA_EXTENDED_FRAME_BOUNDS` returns
    // a `RECT`. `r` is a live local of that type, and its size is passed. `pid` is a live local.
    unsafe {
        let fg = GetForegroundWindow();
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        // Never treat a normal maximized desktop window (Chrome, VS Code, Electron, Explorer) as fullscreen.
        let has_chrome = style & WS_CAPTION.0 == WS_CAPTION.0 || style & WS_THICKFRAME.0 != 0;
        if pid == std::process::id()
            || has_chrome
            || !IsWindowVisible(fg).as_bool()
            || IsIconic(fg).as_bool()
            || is_ignored_shell_class(&window_class(fg))
        {
            return false;
        }
        // Prefer DWM's actual visible extended frame bounds (excludes invisible -8px resize shadows).
        let mut r = RECT::default();
        let got_frame = DwmGetWindowAttribute(
            fg,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut r).cast::<c_void>(),
            size_of::<RECT>() as u32,
        )
        .is_ok();
        (got_frame || GetWindowRect(fg, &mut r).is_ok())
            && r.left <= monitor.left
            && r.top <= monitor.top
            && r.right >= monitor.right
            && r.bottom >= monitor.bottom
    }
}
