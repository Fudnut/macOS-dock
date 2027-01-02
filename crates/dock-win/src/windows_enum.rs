//! Live Windows 11 top-level running window discovery, foreground resolution, and fullscreen detection.

use std::ffi::c_void;

use dock_core::geometry::Rect;
use dock_core::model::RunningWindow;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Storage::Packaging::Appx::GetApplicationUserModelId;
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GA_ROOT, GA_ROOTOWNER, GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetAncestor,
    GetClassNameW, GetForegroundWindow, GetWindow, GetWindowLongPtrW, GetWindowRect,
    GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    IsZoomed, WS_CAPTION, WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_THICKFRAME,
};
use windows::core::{BOOL, PWSTR, w};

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
    if pid == 0 {
        return (None, None);
    }
    // SAFETY: `h` is opened here and closed once after its last use. `len` and `alen` hold the
    // sizes of `buf` and `abuf` when those buffers are passed, so Windows writes only inside them.
    unsafe {
        let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (None, None);
        };
        let mut exe = None;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        if QueryFullProcessImageNameW(h, PROCESS_NAME_FORMAT(0), PWSTR(buf.as_mut_ptr()), &mut len)
            .is_ok()
            && len > 0
        {
            exe = Some(String::from_utf16_lossy(&buf[..len as usize]));
        }

        let mut aumid = None;
        let mut alen = 0u32;
        let _ = GetApplicationUserModelId(h, &mut alen, None);
        if alen > 1 && alen < 512 {
            let mut abuf = vec![0u16; alen as usize];
            if GetApplicationUserModelId(h, &mut alen, Some(PWSTR(abuf.as_mut_ptr()))).is_ok() {
                let s = String::from_utf16_lossy(&abuf[..alen.saturating_sub(1) as usize]);
                if !s.is_empty() {
                    aumid = Some(s);
                }
            }
        }
        let _ = CloseHandle(h);
        let aumid = verified_app_id(exe.as_deref(), aumid);
        (exe, aumid)
    }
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
    let path = process_exe_and_aumid(pid).0?;
    let host = crate::system_file("ShellHost.exe")?;
    path.eq_ignore_ascii_case(&host.to_string_lossy())
        .then_some(panel)
}

fn window_class(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    // SAFETY: The wrapper passes the pointer and length of `buf`, so Windows cannot write past its
    // 128 units.
    let n = unsafe { GetClassNameW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

fn window_title(hwnd: HWND) -> String {
    // SAFETY: `hwnd` is passed by value and no pointer is involved. An invalid window gives a
    // length of 0.
    let len = unsafe { GetWindowTextLengthW(hwnd) };
    if len <= 0 {
        return String::new();
    }
    let mut buf = vec![0u16; (len + 1) as usize];
    // SAFETY: The wrapper passes the pointer and length of `buf`. If the title grew since the
    // length call, Windows truncates it.
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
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

struct EnumState {
    own_pid: u32,
    out: Vec<RunningWindow>,
}

unsafe extern "system" fn enum_windows_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `EnumWindows` passes back the `lparam` from `list_running_windows`, a pointer to its
    // live `EnumState`. That function does not touch the state until the enumeration ends, so this
    // is the only reference.
    unsafe {
        let state = &mut *(lparam.0 as *mut EnumState);
        if !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == state.own_pid {
            return BOOL(1);
        }

        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        let is_app = ex & WS_EX_APPWINDOW.0 != 0;
        if !is_app {
            if ex & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0 {
                return BOOL(1);
            }
            if GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.0.is_null()) {
                return BOOL(1);
            }
        }

        if is_cloaked(hwnd) {
            return BOOL(1);
        }

        let class = window_class(hwnd);
        if is_ignored_shell_class(&class) {
            return BOOL(1);
        }

        let title = window_title(hwnd);
        if title.is_empty() && !is_app {
            return BOOL(1);
        }

        let (exe, aumid) = process_exe_and_aumid(pid);
        // Skip explorer desktop shell host windows that aren't File Explorer folders.
        if aumid.as_deref() == Some(EXPLORER_ID)
            && class != "CabinetWClass"
            && class != "ExploreWClass"
        {
            return BOOL(1);
        }

        let minimized = IsIconic(hwnd).as_bool();
        state.out.push(RunningWindow {
            hwnd: hwnd.0 as isize,
            title,
            exe,
            aumid,
            minimized,
        });
    }
    BOOL(1)
}

/// Lists all visible, uncloaked user application windows on the active virtual desktop.
pub fn list_running_windows() -> Vec<RunningWindow> {
    let mut state = EnumState {
        own_pid: std::process::id(),
        out: Vec::new(),
    };
    // SAFETY: `EnumWindows` calls `enum_windows_cb` only before it returns, on this thread, so the
    // pointer to `state` stays valid. The callback casts it back to the same type.
    unsafe {
        let _ = EnumWindows(
            Some(enum_windows_cb),
            LPARAM(&mut state as *mut EnumState as isize),
        );
    }
    state.out
}

/// Resolves the root application HWND that currently holds foreground focus.
pub fn foreground_app_hwnd() -> isize {
    // SAFETY: All calls take and return window handles by value, and the code handles a null
    // result. Windows checks a handle that became stale.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return 0;
        }
        let ex = GetWindowLongPtrW(fg, GWL_EXSTYLE) as u32;
        let own_btn = ex & WS_EX_APPWINDOW.0 != 0;
        let owner = GetAncestor(fg, GA_ROOTOWNER);
        let root = GetAncestor(fg, GA_ROOT);
        let owner = if owner.0.is_null() { fg } else { owner };
        let root = if root.0.is_null() { fg } else { root };
        let chosen = if owner == fg && root != fg {
            root
        } else if own_btn && root == fg {
            fg
        } else {
            owner
        };
        chosen.0 as isize
    }
}

/// Returns true if a genuine fullscreen application (game, video player, F11 browser) covers `monitor`.
pub fn is_fullscreen_on_monitor(monitor: Rect) -> bool {
    // SAFETY: `fg` is checked for null and passed by value. `DWMWA_EXTENDED_FRAME_BOUNDS` returns a
    // `RECT`. `r` is a live local of that type, and its size is passed. `pid` is a live local.
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() || !IsWindowVisible(fg).as_bool() || IsIconic(fg).as_bool() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(fg, Some(&mut pid));
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let class = window_class(fg);
        if is_ignored_shell_class(&class) {
            return false;
        }
        let style = GetWindowLongPtrW(fg, GWL_STYLE) as u32;
        let has_chrome = (style & WS_CAPTION.0 == WS_CAPTION.0) || (style & WS_THICKFRAME.0 != 0);
        // Never treat a normal maximized desktop window (Chrome, VS Code, Electron, Explorer) as fullscreen.
        if IsZoomed(fg).as_bool() && has_chrome {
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
        if !got_frame && GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let covers = r.left <= monitor.left
            && r.top <= monitor.top
            && r.right >= monitor.right
            && r.bottom >= monitor.bottom;
        covers && !has_chrome
    }
}
