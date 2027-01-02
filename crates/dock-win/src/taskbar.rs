//! Crash-safe Windows 11 taskbar hider protected by `macos-dock-guard.exe`.
//!
//! Safety guarantees:
//! 1. Refuses to hide any Explorer taskbar unless `macos-dock-guard.exe` is running and confirmed.
//! 2. Saves `shell-state.json` (recording exact HWNDs, PIDs, process start times, and original
//!    auto-hide state) BEFORE calling `SetWindowPos(SWP_HIDEWINDOW)`.
//! 3. Enables Explorer `ABS_AUTOHIDE` while hidden so Explorer releases its reserved bottom strip,
//!    letting our dock's AppBar cleanly reserve Top, Bottom, Left, or Right on Windows 11.
//! 4. Unconditionally restores taskbars and original auto-hide state on Drop, panic, or crash.

use std::ffi::c_void;
use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dock_core::config::DockConfig;
use dock_core::guard_state::{HiddenWindowRecord, ShellStateFile, is_taskbar_class};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, FILETIME, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0,
    WPARAM,
};
use windows::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_VALUE_TYPE, RRF_RT_REG_DWORD,
    RegCloseKey, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetProcessTimes, OpenProcess, PROCESS_NAME_FORMAT,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW, SetEvent,
    WaitForMultipleObjects,
};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetClassNameW, GetWindowThreadProcessId, HWND_BROADCAST,
    IsWindowVisible, SMTO_ABORTIFHUNG, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetWindowPos,
    WM_SETTINGCHANGE,
};
use windows::core::{BOOL, PCWSTR, PWSTR};

use crate::to_wide;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
static GUARD_SEQ: AtomicU32 = AtomicU32::new(1);
static PANIC_HOOK_ONCE: Once = Once::new();

pub const GUARD_EXE_NAME: &str = "macos-dock-guard.exe";

pub fn runs_windows_explorer(pid: u32) -> bool {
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
    crate::explorer_path().is_some_and(|exe| path.as_os_str().eq_ignore_ascii_case(exe.as_os_str()))
}

pub fn process_start_time(pid: u32) -> Option<u64> {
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

#[derive(Clone, Debug)]
pub struct ExplorerTaskbarWindow {
    pub hwnd: HWND,
    pub class: String,
    pub pid: u32,
    pub start_time: u64,
    pub visible: bool,
}

unsafe extern "system" fn enum_explorer_taskbars_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `EnumWindows` passes back the `lparam` from `find_explorer_taskbars`, a pointer to
    // its live `Vec`. That function does not touch the `Vec` until the enumeration ends, so this is
    // the only reference.
    unsafe {
        let list = &mut *(lparam.0 as *mut Vec<ExplorerTaskbarWindow>);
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
        if !runs_windows_explorer(pid) {
            return BOOL(1);
        }
        let start_time = process_start_time(pid).unwrap_or(0);
        list.push(ExplorerTaskbarWindow {
            hwnd,
            class,
            pid,
            start_time,
            visible: IsWindowVisible(hwnd).as_bool(),
        });
    }
    BOOL(1)
}

/// Lists all genuine Explorer taskbar windows (`Shell_TrayWnd` and `Shell_SecondaryTrayWnd`).
/// Never matches our own proxy `Shell_TrayWnd` because it verifies `explorer.exe`.
pub fn find_explorer_taskbars() -> Vec<ExplorerTaskbarWindow> {
    let mut list = Vec::new();
    // SAFETY: `EnumWindows` calls `enum_explorer_taskbars_cb` only before it returns, on this
    // thread, so the pointer to `list` stays valid. The callback casts it back to the same `Vec`
    // type.
    unsafe {
        let _ = EnumWindows(
            Some(enum_explorer_taskbars_cb),
            LPARAM(&mut list as *mut Vec<ExplorerTaskbarWindow> as isize),
        );
    }
    list
}

/// Returns Explorer's primary `Shell_TrayWnd` HWND (ignoring any proxy `Shell_TrayWnd`).
pub fn find_explorer_primary_tray() -> Option<HWND> {
    // Tray notifications can be frequent. Only query matching top-level windows.
    let mut after = None;
    while let Ok(hwnd) =
        // SAFETY: The class name is a static string. `after` is null or the window from the previous
        // step, and if that window is gone the call fails and the loop ends.
        unsafe { FindWindowExW(None, after, windows::core::w!("Shell_TrayWnd"), None) }
    {
        let mut pid = 0;
        // SAFETY: `pid` is a live local that stays 0 if `hwnd` is already gone.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if runs_windows_explorer(pid) {
            return Some(hwnd);
        }
        after = Some(hwnd);
    }
    None
}

fn get_explorer_autohide() -> Option<bool> {
    let hwnd = find_explorer_primary_tray()?;
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        ..Default::default()
    };
    // SAFETY: `abd` is a live local with its true `cbSize`. `ABM_GETSTATE` returns the state as a
    // value.
    let state = unsafe { SHAppBarMessage(ABM_GETSTATE, &mut abd) } as u32;
    Some(state & ABS_AUTOHIDE != 0)
}

fn set_explorer_autohide(enable: bool) -> bool {
    let Some(hwnd) = find_explorer_primary_tray() else {
        return false;
    };
    let mut abd = APPBARDATA {
        cbSize: size_of::<APPBARDATA>() as u32,
        hWnd: hwnd,
        lParam: LPARAM((if enable { ABS_AUTOHIDE } else { 0 } | ABS_ALWAYSONTOP) as isize),
        ..Default::default()
    };
    // SAFETY: `abd` is a live local with its true `cbSize`. `ABM_SETSTATE` reads only `hWnd` and
    // `lParam` from it, and Windows checks `hWnd`.
    unsafe {
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
    true
}

const SEARCH_REG_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Search";
const SEARCH_MODE_VALUE: &str = "SearchboxTaskbarMode";

fn get_searchbox_taskbar_mode() -> Option<u32> {
    let subkey = to_wide(SEARCH_REG_SUBKEY);
    let val_name = to_wide(SEARCH_MODE_VALUE);
    let mut data: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let mut kind = REG_VALUE_TYPE(REG_DWORD.0);
    // SAFETY: `data` is 4 bytes and `size` says 4, so Windows cannot write past it. `subkey` and
    // `val_name` are NUL-terminated and live until the function returns.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val_name.as_ptr()),
            RRF_RT_REG_DWORD,
            Some(&mut kind),
            Some((&raw mut data).cast()),
            Some(&mut size),
        )
        .is_ok()
        .then_some(data)
    }
}

/// Switches Windows 11 `SearchboxTaskbarMode` and broadcasts `WM_SETTINGCHANGE` so `SearchHost`
/// immediately updates whether the search input box renders inside the popup (`1`) or in the taskbar (`>= 2`).
fn set_searchbox_taskbar_mode(mode: u32) -> bool {
    let subkey = to_wide(SEARCH_REG_SUBKEY);
    let val_name = to_wide(SEARCH_MODE_VALUE);
    let param = to_wide("ImmersiveColorSet");
    // SAFETY: `subkey`, `val_name` and `param` are NUL-terminated and live until the function
    // returns. `hkey` is used only after a successful open and closed once. Windows copies the
    // `param` string for other processes, and no window procedure in this process reads it.
    unsafe {
        let mut hkey = HKEY::default();
        if RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .is_err()
        {
            return false;
        }
        let bytes = mode.to_le_bytes();
        let ok = RegSetValueExW(
            hkey,
            PCWSTR(val_name.as_ptr()),
            Some(0),
            REG_DWORD,
            Some(&bytes),
        )
        .is_ok();
        let _ = RegCloseKey(hkey);
        if ok {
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
        ok
    }
}

fn set_window_visibility(hwnd: HWND, visible: bool) {
    let flag = if visible {
        SWP_SHOWWINDOW
    } else {
        SWP_HIDEWINDOW
    };
    // SAFETY: `hwnd` is passed by value and checked by Windows, and no pointer is involved.
    // `SWP_ASYNCWINDOWPOS` posts the request to the thread that owns the window.
    unsafe {
        let _ = SetWindowPos(
            hwnd,
            None,
            0,
            0,
            0,
            0,
            flag | SWP_ASYNCWINDOWPOS | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
}

/// Emergency sweep to restore all hidden Explorer taskbars (used by panic hook & crash recovery).
pub fn emergency_restore_all(state_dir: &Path) {
    let state = ShellStateFile::load_from(state_dir);
    let bars = find_explorer_taskbars();
    for bar in &bars {
        if !bar.visible {
            set_window_visibility(bar.hwnd, true);
        }
    }
    for _ in 0..8 {
        if bars
            .iter()
            // SAFETY: `b.hwnd` is only a handle value from the enumeration. For a taskbar that is
            // gone, Windows returns false.
            .all(|b| unsafe { IsWindowVisible(b.hwnd).as_bool() })
        {
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    if let Some(st) = state {
        if let Some(orig) = st.original_autohide {
            set_explorer_autohide(orig);
        }
        if let Some(orig_search) = st.original_searchbox_mode {
            set_searchbox_taskbar_mode(orig_search);
        }
    }
    ShellStateFile::clear_in(state_dir);
}

/// Installs a global panic hook that logs the panic and restores the Windows taskbar before unwinding.
pub fn install_panic_restore() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let dir = DockConfig::config_dir();
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("crash.log"), format!("PANIC: {info}\n"));
            emergency_restore_all(&dir);
            prev(info);
        }));
    });
}

/// Recovers any taskbar left hidden by an abrupt power loss / end-process-tree on a previous run.
pub fn recover_stale_state(state_dir: &Path) {
    if let Some(st) = ShellStateFile::load_from(state_dir)
        && st.pending_restore
    {
        log::warn!("Found stale shell-state.json from previous run; restoring taskbar first");
        emergency_restore_all(state_dir);
    }
}

struct RunningGuard {
    child: Child,
    stop_event: HANDLE,
}

impl RunningGuard {
    fn stop(mut self) {
        // SAFETY: `spawn_guard` gave this object the only copy of `stop_event`. `stop` consumes the
        // object, so the event is signaled and closed only once.
        unsafe {
            let _ = SetEvent(self.stop_event);
            let _ = CloseHandle(self.stop_event);
        }
        for _ in 0..20 {
            if self.child.try_wait().ok().flatten().is_some() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let _ = self.child.kill();
    }

    fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

/// Manages hiding and restoring Windows 11 Explorer taskbars with watchdog guard protection.
pub struct TaskbarController {
    state_dir: PathBuf,
    guard: Option<RunningGuard>,
    active: bool,
    original_autohide: Option<bool>,
    original_searchbox_mode: Option<u32>,
    hidden_records: Vec<HiddenWindowRecord>,
}

impl TaskbarController {
    pub fn new(state_dir: PathBuf) -> Self {
        recover_stale_state(&state_dir);
        Self {
            state_dir,
            guard: None,
            active: false,
            original_autohide: None,
            original_searchbox_mode: None,
            hidden_records: Vec::new(),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    fn guard_exe_path() -> Option<PathBuf> {
        let cur = std::env::current_exe().ok()?;
        let candidate = cur.parent()?.join(GUARD_EXE_NAME);
        candidate.exists().then_some(candidate)
    }

    fn spawn_guard(&self) -> Result<RunningGuard, String> {
        let exe = Self::guard_exe_path()
            .ok_or_else(|| format!("{GUARD_EXE_NAME} not found next to macos-dock.exe"))?;
        let seq = GUARD_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let ready_name = format!("Local\\MacosDockGuardReady_{pid}_{seq}");
        let stop_name = format!("Local\\MacosDockGuardStop_{pid}_{seq}");

        let ready_w = to_wide(&ready_name);
        let stop_w = to_wide(&stop_name);
        // SAFETY: `ready_w` and `stop_w` are NUL-terminated and outlive the two calls. Each error
        // path closes the events that exist at that point, and the success path returns both open
        // handles.
        let (ready_event, stop_event) = unsafe {
            let r = CreateEventW(None, true, false, PCWSTR(ready_w.as_ptr()))
                .map_err(|e| format!("create ready event: {e}"))?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(r);
                return Err("guard ready event already exists".into());
            }
            let s = CreateEventW(None, true, false, PCWSTR(stop_w.as_ptr())).map_err(|e| {
                let _ = CloseHandle(r);
                format!("create stop event: {e}")
            })?;
            if GetLastError() == ERROR_ALREADY_EXISTS {
                let _ = CloseHandle(r);
                let _ = CloseHandle(s);
                return Err("guard stop event already exists".into());
            }
            (r, s)
        };

        let mut spawn_result = None;
        for flags in [
            CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB,
            CREATE_NO_WINDOW,
        ] {
            let mut cmd = Command::new(&exe);
            cmd.env("__COMPAT_LAYER", "RunAsInvoker")
                .args([
                    "--watch",
                    &pid.to_string(),
                    "--ready-event",
                    &ready_name,
                    "--stop-event",
                    &stop_name,
                    "--state-dir",
                    &self.state_dir.to_string_lossy(),
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(flags);
            match cmd.spawn() {
                Ok(child) => {
                    spawn_result = Some(child);
                    break;
                }
                Err(e) => {
                    log::debug!("guard spawn with flags {flags:#x} failed: {e}");
                }
            }
        }

        let mut child = match spawn_result {
            Some(c) => c,
            // SAFETY: `spawn_guard` owns both events and no guard process started. This arm
            // returns, so nothing uses or closes them again.
            None => unsafe {
                let _ = CloseHandle(ready_event);
                let _ = CloseHandle(stop_event);
                return Err("failed to spawn macos-dock-guard.exe".into());
            },
        };

        // A guard confined to a job exits without arming. Stop waiting as soon as it exits.
        let handles = [ready_event, HANDLE(child.as_raw_handle())];
        // SAFETY: `ready_event` is still open, and `child` owns the process handle and outlives the
        // wait. The wrapper passes the count of the array.
        let wait = unsafe { WaitForMultipleObjects(&handles, false, 3000) };
        // SAFETY: `spawn_guard` owns `ready_event`, the wait on it is over, and no later code uses
        // it.
        unsafe {
            let _ = CloseHandle(ready_event);
        }
        if wait != WAIT_OBJECT_0 || !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            // SAFETY: This path returns an error, so `stop_event` does not move into a
            // `RunningGuard` and is closed only here.
            unsafe {
                let _ = CloseHandle(stop_event);
            }
            return Err("macos-dock-guard.exe could not confirm independent recovery".into());
        }

        Ok(RunningGuard { child, stop_event })
    }

    /// Engages taskbar hiding (spawns guard first, writes state file, enables autohide, hides taskbars).
    pub fn engage(&mut self) -> Result<(), String> {
        if self.active {
            self.re_enforce();
            return Ok(());
        }

        // 1. Guard MUST be alive before touching Explorer's taskbar.
        let guard = self.spawn_guard()?;
        self.guard = Some(guard);

        // 2. Capture current Explorer taskbar windows, auto-hide preference, and taskbar search mode.
        let bars = find_explorer_taskbars();
        if self.original_autohide.is_none() {
            self.original_autohide = get_explorer_autohide();
        }
        if self.original_searchbox_mode.is_none()
            && let Some(cur_mode) = get_searchbox_taskbar_mode()
            && cur_mode >= 2
        {
            self.original_searchbox_mode = Some(cur_mode);
        }
        let records: Vec<HiddenWindowRecord> = bars
            .iter()
            .map(|b| HiddenWindowRecord {
                handle: b.hwnd.0 as isize,
                class: b.class.clone(),
                pid: b.pid,
                process_start_time: b.start_time,
            })
            .collect();

        // 3. Persist state file BEFORE hiding anything or changing taskbar search mode.
        let state = ShellStateFile {
            version: ShellStateFile::CURRENT_VERSION,
            host_pid: std::process::id(),
            pending_restore: true,
            original_autohide: self.original_autohide,
            original_searchbox_mode: self.original_searchbox_mode,
            hidden_windows: records.clone(),
        };
        if let Err(e) = state.save_to(&self.state_dir) {
            if let Some(g) = self.guard.take() {
                g.stop();
            }
            return Err(e);
        }

        // 3b. When Windows 11 uses a taskbar-embedded search box (`SearchboxTaskbarMode >= 2`),
        // hiding `Shell_TrayWnd` hides the search input box so Win+S only shows Recent searches.
        // Switching to `1` makes `SearchHost` render a full input field inside the Search flyout!
        if self.original_searchbox_mode.is_some() {
            set_searchbox_taskbar_mode(1);
        }

        // 4. Enable Explorer auto-hide so Explorer releases its bottom strip, freeing all 4 edges.
        if self.original_autohide != Some(true) {
            set_explorer_autohide(true);
            // Give Explorer a brief moment to finish its auto-hide state transition so it doesn't
            // immediately re-show Shell_TrayWnd right after we hide it.
            std::thread::sleep(Duration::from_millis(120));
        }

        // 5. Hide every Explorer taskbar window and verify Explorer processed the hide.
        let bars = find_explorer_taskbars();
        for bar in &bars {
            set_window_visibility(bar.hwnd, false);
        }
        for _ in 0..8 {
            if bars
                .iter()
                // SAFETY: `b.hwnd` is only a handle value from the enumeration. A taskbar that is
                // gone counts as hidden.
                .all(|b| unsafe { !IsWindowVisible(b.hwnd).as_bool() })
            {
                break;
            }
            for bar in &bars {
                set_window_visibility(bar.hwnd, false);
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        self.hidden_records = records;
        self.active = true;
        log::info!(
            "Hid {} Explorer taskbar window(s) with watchdog guard armed",
            bars.len()
        );
        Ok(())
    }

    /// Periodic check (~1s): ensures guard is still alive and re-hides taskbars if Explorer
    /// re-showed them (e.g. after Explorer restart or Win11 notification flash).
    pub fn re_enforce(&mut self) {
        if !self.active {
            return;
        }
        // If guard somehow died, immediately restore taskbar for safety and try re-arming!
        let guard_alive = self.guard.as_mut().is_some_and(|g| g.is_alive());
        if !guard_alive {
            log::warn!("Taskbar guard exited unexpectedly; restoring taskbar for safety");
            self.restore();
            return;
        }

        let bars = find_explorer_taskbars();
        let mut changed = false;
        for bar in &bars {
            if bar.visible {
                set_window_visibility(bar.hwnd, false);
                changed = true;
            }
        }
        if self.original_searchbox_mode.is_some() && get_searchbox_taskbar_mode() != Some(1) {
            set_searchbox_taskbar_mode(1);
        }
        if changed {
            let records: Vec<HiddenWindowRecord> = bars
                .iter()
                .map(|b| HiddenWindowRecord {
                    handle: b.hwnd.0 as isize,
                    class: b.class.clone(),
                    pid: b.pid,
                    process_start_time: b.start_time,
                })
                .collect();
            self.hidden_records = records.clone();
            let state = ShellStateFile {
                version: ShellStateFile::CURRENT_VERSION,
                host_pid: std::process::id(),
                pending_restore: true,
                original_autohide: self.original_autohide,
                original_searchbox_mode: self.original_searchbox_mode,
                hidden_windows: records,
            };
            let _ = state.save_to(&self.state_dir);
        }
    }

    /// Cleanly restores Explorer's taskbars, restores original auto-hide state, and stops guard.
    pub fn restore(&mut self) {
        if !self.active && self.guard.is_none() {
            return;
        }
        let bars = find_explorer_taskbars();
        for bar in &bars {
            set_window_visibility(bar.hwnd, true);
        }
        for rec in &self.hidden_records {
            let hwnd = HWND(rec.handle as *mut c_void);
            if !bars.iter().any(|b| b.hwnd == hwnd) {
                // SAFETY: The recorded `hwnd` can be stale, but both calls take it by value and
                // Windows checks it. `buf` is passed as a slice with its length, and `pid` is a
                // live local.
                unsafe {
                    let mut buf = [0u16; 64];
                    let n = GetClassNameW(hwnd, &mut buf);
                    if n > 0 && String::from_utf16_lossy(&buf[..n as usize]) == rec.class {
                        let mut pid = 0u32;
                        GetWindowThreadProcessId(hwnd, Some(&mut pid));
                        if pid == rec.pid && process_start_time(pid) == Some(rec.process_start_time)
                        {
                            set_window_visibility(hwnd, true);
                        }
                    }
                }
            }
        }
        for _ in 0..8 {
            if bars
                .iter()
                // SAFETY: `b.hwnd` is only a handle value from the enumeration. If Explorer closed
                // the window, the call returns false and the loop is limited to 8 passes.
                .all(|b| unsafe { IsWindowVisible(b.hwnd).as_bool() })
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(40));
        }

        if let Some(orig) = self.original_autohide.take() {
            set_explorer_autohide(orig);
        }
        if let Some(orig_search) = self.original_searchbox_mode.take() {
            set_searchbox_taskbar_mode(orig_search);
        }
        ShellStateFile::clear_in(&self.state_dir);
        self.hidden_records.clear();
        self.active = false;

        if let Some(guard) = self.guard.take() {
            guard.stop();
        }
        log::info!("Restored Windows 11 Explorer taskbar cleanly");
    }
}

impl Drop for TaskbarController {
    fn drop(&mut self) {
        self.restore();
    }
}
