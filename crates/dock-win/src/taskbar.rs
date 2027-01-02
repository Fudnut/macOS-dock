//! Crash-safe Windows 11 taskbar hider protected by `macos-dock-guard.exe`.
//!
//! Safety guarantees:
//! 1. Refuses to hide any Explorer taskbar unless `macos-dock-guard.exe` is running and confirmed.
//! 2. Saves `shell-state.json` (recording the original auto-hide and search box state) BEFORE
//!    calling `SetWindowPos(SWP_HIDEWINDOW)`.
//! 3. Enables Explorer `ABS_AUTOHIDE` while hidden so Explorer releases its reserved bottom strip,
//!    letting our dock's AppBar cleanly reserve Top, Bottom, Left, or Right on Windows 11.
//! 4. Unconditionally restores taskbars and original auto-hide state on Drop, panic, or crash.

use std::os::windows::io::AsRawHandle;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use dock_core::config::DockConfig;
use dock_core::guard_state::{ShellStateFile, is_taskbar_class};
use windows::Win32::Foundation::{
    ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, REG_DWORD, RegSetKeyValueW};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_ALWAYSONTOP, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowExW, GetWindowThreadProcessId, HWND_BROADCAST, IsWindowVisible,
    SMTO_ABORTIFHUNG, SWP_ASYNCWINDOWPOS, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SWP_SHOWWINDOW, SendMessageTimeoutW, SetWindowPos, WM_SETTINGCHANGE,
};
use windows::core::{BOOL, Owned, PCWSTR, w};

use crate::windows_enum::{runs_file, window_class};
use crate::{registry_dword, to_wide};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
static GUARD_SEQ: AtomicU32 = AtomicU32::new(1);

const GUARD_EXE_NAME: &str = "macos-dock-guard.exe";

fn runs_windows_explorer(hwnd: HWND) -> bool {
    let mut pid = 0;
    // SAFETY: `pid` is a live local that stays 0 if `hwnd` is already gone.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    runs_file(pid, crate::explorer_path())
}

unsafe extern "system" fn enum_explorer_taskbars_cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
    if is_taskbar_class(&window_class(hwnd)) && runs_windows_explorer(hwnd) {
        // SAFETY: `EnumWindows` passes back the `lparam` from `find_explorer_taskbars`, a pointer
        // to its live `Vec`. That function does not touch the `Vec` until the enumeration ends, so
        // this is the only reference.
        unsafe { &mut *(lparam.0 as *mut Vec<HWND>) }.push(hwnd);
    }
    BOOL(1)
}

/// Lists all genuine Explorer taskbar windows (`Shell_TrayWnd` and `Shell_SecondaryTrayWnd`).
/// Never matches our own proxy `Shell_TrayWnd` because it verifies `explorer.exe`.
pub(crate) fn find_explorer_taskbars() -> Vec<HWND> {
    let mut list = Vec::new();
    // SAFETY: `EnumWindows` calls `enum_explorer_taskbars_cb` only before it returns, on this
    // thread, so the pointer to `list` stays valid. The callback casts it back to the same `Vec`
    // type.
    unsafe {
        let _ = EnumWindows(
            Some(enum_explorer_taskbars_cb),
            LPARAM(&mut list as *mut Vec<HWND> as isize),
        );
    }
    list
}

/// Returns Explorer's primary `Shell_TrayWnd` HWND (ignoring any proxy `Shell_TrayWnd`).
pub(crate) fn find_explorer_primary_tray() -> Option<HWND> {
    // Tray notifications can be frequent. Only query matching top-level windows.
    let mut after = None;
    while let Ok(hwnd) =
        // SAFETY: The class name is a static string. `after` is null or the window from the previous
        // step, and if that window is gone the call fails and the loop ends.
        unsafe { FindWindowExW(None, after, w!("Shell_TrayWnd"), None) }
    {
        if runs_windows_explorer(hwnd) {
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

fn set_explorer_autohide(enable: bool) {
    let Some(hwnd) = find_explorer_primary_tray() else {
        return;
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
}

const SEARCH_REG_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Search");
const SEARCH_MODE_VALUE: PCWSTR = w!("SearchboxTaskbarMode");

/// Switches Windows 11 `SearchboxTaskbarMode` and broadcasts `WM_SETTINGCHANGE` so `SearchHost`
/// immediately updates whether the search input box renders inside the popup (`1`) or in the taskbar (`>= 2`).
fn set_searchbox_taskbar_mode(mode: u32) {
    // SAFETY: All strings are static. `mode` is a live 4-byte value and the size passed is 4.
    // Windows copies the setting name for other processes, and no window procedure in this process
    // reads it.
    unsafe {
        if RegSetKeyValueW(
            HKEY_CURRENT_USER,
            SEARCH_REG_SUBKEY,
            SEARCH_MODE_VALUE,
            REG_DWORD.0,
            Some((&raw const mode).cast()),
            size_of::<u32>() as u32,
        )
        .is_ok()
        {
            SendMessageTimeoutW(
                HWND_BROADCAST,
                WM_SETTINGCHANGE,
                WPARAM(0),
                LPARAM(w!("ImmersiveColorSet").as_ptr() as isize),
                SMTO_ABORTIFHUNG,
                500,
                None,
            );
        }
    }
}

fn is_visible(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is passed by value. For a window that is gone, Windows returns false.
    unsafe { IsWindowVisible(hwnd).as_bool() }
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

fn apply_visibility(bars: &[HWND], visible: bool) {
    for _ in 0..10 {
        for bar in bars {
            set_window_visibility(*bar, visible);
        }
        if bars.iter().all(|bar| is_visible(*bar) == visible) {
            return;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
}

fn restore_shell(state_dir: &Path, state: &ShellStateFile) {
    apply_visibility(&find_explorer_taskbars(), true);
    if let Some(autohide) = state.original_autohide {
        set_explorer_autohide(autohide);
    }
    if let Some(mode) = state.original_searchbox_mode {
        set_searchbox_taskbar_mode(mode);
    }
    ShellStateFile::clear_in(state_dir);
}

/// Emergency sweep to restore all hidden Explorer taskbars (used by the guard, the panic hook and
/// crash recovery).
pub fn emergency_restore_all(state_dir: &Path) {
    let state = ShellStateFile::load_from(state_dir).unwrap_or_default();
    restore_shell(state_dir, &state);
}

/// Installs a global panic hook that logs the panic and restores the Windows taskbar before unwinding.
pub fn install_panic_restore() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let dir = DockConfig::config_dir();
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("crash.log"), format!("PANIC: {info}\n"));
        emergency_restore_all(&dir);
        prev(info);
    }));
}

/// Recovers any taskbar left hidden by an abrupt power loss / end-process-tree on a previous run.
fn recover_stale_state(state_dir: &Path) {
    if ShellStateFile::load_from(state_dir).is_some_and(|state| state.pending_restore) {
        log::warn!("Found stale shell-state.json from previous run; restoring taskbar first");
        emergency_restore_all(state_dir);
    }
}

fn create_event(name: &str) -> Result<Owned<HANDLE>, String> {
    let wide = to_wide(name);
    // SAFETY: `wide` is NUL-terminated and outlives the call. The new handle gets one owner, which
    // closes it.
    unsafe {
        let event = Owned::new(
            CreateEventW(None, true, false, PCWSTR(wide.as_ptr()))
                .map_err(|e| format!("create guard event: {e}"))?,
        );
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return Err("guard event already exists".into());
        }
        Ok(event)
    }
}

struct RunningGuard {
    child: Child,
    stop_event: Owned<HANDLE>,
}

impl RunningGuard {
    fn stop(mut self) {
        // SAFETY: This object owns the open event.
        unsafe {
            let _ = SetEvent(*self.stop_event);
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
    engaged: Option<(RunningGuard, ShellStateFile)>,
}

impl TaskbarController {
    pub fn new(state_dir: PathBuf) -> Self {
        recover_stale_state(&state_dir);
        Self {
            state_dir,
            engaged: None,
        }
    }

    fn is_active(&self) -> bool {
        self.engaged.is_some()
    }

    fn spawn_guard(&self) -> Result<RunningGuard, String> {
        let exe = std::env::current_exe()
            .map(|exe| exe.with_file_name(GUARD_EXE_NAME))
            .ok()
            .filter(|exe| exe.exists())
            .ok_or_else(|| format!("{GUARD_EXE_NAME} not found next to macos-dock.exe"))?;
        let seq = GUARD_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let ready_name = format!("Local\\MacosDockGuardReady_{pid}_{seq}");
        let stop_name = format!("Local\\MacosDockGuardStop_{pid}_{seq}");
        let ready_event = create_event(&ready_name)?;
        let stop_event = create_event(&stop_name)?;

        let mut child = [
            CREATE_NO_WINDOW | CREATE_BREAKAWAY_FROM_JOB,
            CREATE_NO_WINDOW,
        ]
        .into_iter()
        .find_map(|flags| {
            Command::new(&exe)
                .env("__COMPAT_LAYER", "RunAsInvoker")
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
                .creation_flags(flags)
                .spawn()
                .inspect_err(|e| log::debug!("guard spawn with flags {flags:#x} failed: {e}"))
                .ok()
        })
        .ok_or("failed to spawn macos-dock-guard.exe")?;

        // A guard confined to a job exits without arming. Stop waiting as soon as it exits.
        let handles = [*ready_event, HANDLE(child.as_raw_handle())];
        // SAFETY: `ready_event` is still open, and `child` owns the process handle and outlives the
        // wait. The wrapper passes the count of the array.
        let wait = unsafe { WaitForMultipleObjects(&handles, false, 3000) };
        if wait != WAIT_OBJECT_0 || !matches!(child.try_wait(), Ok(None)) {
            let _ = child.kill();
            return Err("macos-dock-guard.exe could not confirm independent recovery".into());
        }

        Ok(RunningGuard { child, stop_event })
    }

    /// Engages taskbar hiding (spawns guard first, writes state file, enables autohide, hides taskbars).
    pub fn engage(&mut self) -> Result<(), String> {
        if self.is_active() {
            self.re_enforce();
            return Ok(());
        }

        // 1. Guard MUST be alive before touching Explorer's taskbar.
        let guard = self.spawn_guard()?;

        // 2. Capture the current auto-hide preference and taskbar search mode.
        let original_autohide = get_explorer_autohide();
        let original_searchbox_mode =
            registry_dword(SEARCH_REG_SUBKEY, SEARCH_MODE_VALUE).filter(|mode| *mode >= 2);

        // 3. Persist state file BEFORE hiding anything or changing taskbar search mode.
        let state = ShellStateFile {
            version: ShellStateFile::CURRENT_VERSION,
            host_pid: std::process::id(),
            pending_restore: true,
            original_autohide,
            original_searchbox_mode,
        };
        if let Err(e) = state.save_to(&self.state_dir) {
            guard.stop();
            return Err(e);
        }
        self.engaged = Some((guard, state));

        // 3b. When Windows 11 uses a taskbar-embedded search box (`SearchboxTaskbarMode >= 2`),
        // hiding `Shell_TrayWnd` hides the search input box so Win+S only shows Recent searches.
        // Switching to `1` makes `SearchHost` render a full input field inside the Search flyout!
        if original_searchbox_mode.is_some() {
            set_searchbox_taskbar_mode(1);
        }

        // 4. Enable Explorer auto-hide so Explorer releases its bottom strip, freeing all 4 edges.
        if original_autohide != Some(true) {
            set_explorer_autohide(true);
            // Give Explorer a brief moment to finish its auto-hide state transition so it doesn't
            // immediately re-show Shell_TrayWnd right after we hide it.
            std::thread::sleep(Duration::from_millis(120));
        }

        // 5. Hide every Explorer taskbar window and verify Explorer processed the hide.
        let bars = find_explorer_taskbars();
        apply_visibility(&bars, false);
        log::info!(
            "Hid {} Explorer taskbar window(s) with watchdog guard armed",
            bars.len()
        );
        Ok(())
    }

    /// Periodic check (~1s): ensures guard is still alive and re-hides taskbars if Explorer
    /// re-showed them (e.g. after Explorer restart or Win11 notification flash).
    pub fn re_enforce(&mut self) {
        let Some((guard, state)) = &mut self.engaged else {
            return;
        };
        // If guard somehow died, immediately restore taskbar for safety.
        if !guard.is_alive() {
            log::warn!("Taskbar guard exited unexpectedly; restoring taskbar for safety");
            self.restore();
            return;
        }

        if !ShellStateFile::path_in(&self.state_dir).exists()
            && let Err(e) = state.save_to(&self.state_dir)
        {
            log::warn!("Could not save the taskbar state ({e}); restoring taskbar for safety");
            self.restore();
            return;
        }

        for bar in find_explorer_taskbars() {
            if is_visible(bar) {
                set_window_visibility(bar, false);
            }
        }
        if state.original_searchbox_mode.is_some()
            && registry_dword(SEARCH_REG_SUBKEY, SEARCH_MODE_VALUE) != Some(1)
        {
            set_searchbox_taskbar_mode(1);
        }
    }

    /// Cleanly restores Explorer's taskbars, restores original auto-hide state, and stops guard.
    pub fn restore(&mut self) {
        let Some((guard, state)) = self.engaged.take() else {
            return;
        };
        restore_shell(&self.state_dir, &state);
        guard.stop();
        log::info!("Restored Windows 11 Explorer taskbar cleanly");
    }
}

impl Drop for TaskbarController {
    fn drop(&mut self) {
        self.restore();
    }
}
