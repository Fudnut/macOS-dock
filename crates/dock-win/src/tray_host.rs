//! Real Windows 11 System Tray host (`Shell_TrayWnd` proxy).
//!
//! Creates a hidden window of class `Shell_TrayWnd` positioned ahead of Explorer's own
//! `Shell_TrayWnd`, broadcasts `TaskbarCreated` once so running background apps (Discord, Steam,
//! OneDrive, VPNs, NVIDIA, etc.) re-register their notification icons, captures each icon's
//! bitmap, tooltip, and callback. Only validated shell requests reach Explorer's current tray.

use std::ffi::c_void;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};

use dock_core::tray_wire::{
    DW_APPBAR, DW_ICON_RECT, DW_NOTIFY_ICON, EXTENDED_NOTIFY_PACKET_SIZE, Nim, NotifyIconPacket,
    TrayClick, TrayKey, build_click_callbacks, parse_notify_icon,
};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{SHAllocShared, SHFreeShared, SHLockShared, SHUnlockShared};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetPropW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_TOPMOST,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    RemovePropW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW,
    SendNotifyMessageW, SetPropW, SetTimer, SetWindowPos, TranslateMessage, WM_CLOSE, WM_COPYDATA,
    WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::icons::{IconBitmap, hicon_to_bgra};
use crate::taskbar::find_explorer_primary_tray;
use crate::to_wide;
use crate::windows_enum::process_exe_and_aumid;

/// One live notification-area tray icon hosted by our dock.
#[derive(Clone, Debug)]
pub struct TrayIconEntry {
    pub key: TrayKey,
    pub id: String,
    hwnd: isize,
    owner_pid: u32,
    uid: u32,
    callback_message: Option<u32>,
    version: u32,
    pub tip: String,
    hidden: bool,
    pub icon: Option<IconBitmap>,
}

impl TrayIconEntry {
    fn is_alive(&self) -> bool {
        window_pid(self.hwnd) == Some(self.owner_pid)
    }
}

#[derive(Default)]
struct TrayShared {
    icons: Mutex<Vec<TrayIconEntry>>,
    notify_hwnd: Mutex<Option<isize>>,
    notify_msg: u32,
}

impl TrayShared {
    fn snapshot(&self) -> Vec<TrayIconEntry> {
        self.icons
            .lock()
            .iter()
            .filter(|i| !i.hidden && i.icon.is_some())
            .cloned()
            .collect()
    }

    fn bump(&self) {
        if let Some(h) = *self.notify_hwnd.lock() {
            // SAFETY: The message goes to the thread that owns the dock window and has zero
            // parameters, so no pointer crosses threads. If the window is gone, the post fails.
            unsafe {
                let _ = PostMessageW(
                    Some(HWND(h as *mut c_void)),
                    self.notify_msg,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    fn apply_packet(&self, pkt: NotifyIconPacket, owner_pid: u32) -> bool {
        let key = pkt.key();
        // Extract icon bitmap synchronously while the sender's HICON is guaranteed alive.
        let icon = pkt
            .hicon
            .and_then(|h| hicon_to_bgra(HICON(h as *mut c_void)));

        if pkt.action == Nim::Add {
            self.sweep_dead();
        }
        let mut list = self.icons.lock();
        let found = list.iter().position(|entry| entry.key == key);
        if owner_pid == 0
            || found.is_some_and(|i| list[i].owner_pid != owner_pid || list[i].hwnd != pkt.hwnd)
        {
            return false;
        }

        match (pkt.action, found) {
            (Nim::Delete, Some(i)) => {
                list.remove(i);
            }
            (Nim::Add | Nim::Modify | Nim::SetVersion, Some(i)) => {
                let entry = &mut list[i];
                if pkt.action != Nim::SetVersion {
                    entry.uid = pkt.uid;
                }
                entry.callback_message = pkt.callback_message.or(entry.callback_message);
                entry.version = pkt.version.unwrap_or(entry.version);
                entry.hidden = pkt.hidden.unwrap_or(entry.hidden);
                if let Some(tip) = pkt.tip {
                    entry.tip = tip;
                }
                if icon.is_some() {
                    entry.icon = icon;
                }
            }
            (Nim::Add | Nim::Modify, None) if list.len() < 128 => list.push(TrayIconEntry {
                key,
                id: tray_icon_id(key, owner_pid),
                hwnd: pkt.hwnd,
                owner_pid,
                uid: pkt.uid,
                callback_message: pkt.callback_message,
                version: pkt.version.unwrap_or(0),
                tip: pkt.tip.unwrap_or_default(),
                hidden: pkt.hidden.unwrap_or(false),
                icon,
            }),
            _ => return true,
        }
        drop(list);
        self.bump();
        true
    }

    fn sweep_dead(&self) {
        let mut list = self.icons.lock();
        let before = list.len();
        list.retain(TrayIconEntry::is_alive);
        let changed = list.len() != before;
        drop(list);
        if changed {
            self.bump();
        }
    }
}

/// Active proxy tray host handle. Dropping it destroys the proxy `Shell_TrayWnd` cleanly.
pub struct TrayHost {
    shared: Arc<TrayShared>,
    proxy_hwnd: Arc<Mutex<Option<isize>>>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

// Thread-local pointer to the active `TrayShared` for the proxy WndProc.
thread_local! {
    static LOCAL_SHARED: std::cell::RefCell<Option<Arc<TrayShared>>> = const { std::cell::RefCell::new(None) };
}

const TIMER_SWEEP: usize = 1;
const TIMER_ZORDER: usize = 2;
const TIMER_INITIAL_BROADCAST: usize = 3;

fn tray_icon_id(key: TrayKey, owner_pid: u32) -> String {
    match key {
        TrayKey::Guid(guid) => format!("guid:{:032x}", u128::from_be_bytes(guid)),
        TrayKey::HwndUid(..) => process_exe_and_aumid(owner_pid)
            .0
            .and_then(|exe| {
                Path::new(&exe)
                    .file_name()
                    .map(|name| name.to_string_lossy().to_lowercase())
            })
            .unwrap_or_default(),
    }
}

fn window_pid(hwnd: isize) -> Option<u32> {
    let mut pid = 0;
    // SAFETY: `pid` is a live local, and `hwnd` is passed by value. An invalid window leaves `pid`
    // at 0.
    unsafe { GetWindowThreadProcessId(HWND(hwnd as *mut c_void), Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

// Windows 11 APPBARMSGDATAV3 and WINNOTIFYICONIDENTIFIER have fixed wire layouts.
fn valid_shell_request(kind: usize, data: &[u8]) -> bool {
    let field = |i: usize| u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
    match kind {
        DW_APPBAR if data.len() == 64 && field(0) == 40 => match field(40) {
            2 | 3 | 7 | 8 | 11 | 12 => field(12) <= 3, // edge
            0 | 1 | 4..=6 | 9 | 10 => true,
            _ => false,
        },
        DW_ICON_RECT if data.len() == 40 => {
            field(0) != 0
                && matches!(field(4), 1 | 2)
                && matches!(field(8), 28 | 32 | 40)
                && (field(16) != 0 || data[24..].iter().any(|&b| b != 0))
        }
        _ => false,
    }
}

fn forward(explorer: HWND, wparam: WPARAM, kind: usize, data: &[u8]) -> usize {
    let cds = COPYDATASTRUCT {
        dwData: kind,
        cbData: data.len() as u32,
        lpData: data.as_ptr().cast_mut().cast(),
    };
    let mut reply = 0;
    // SAFETY: `cds` and the `data` it points to live until the call returns, and Windows copies them
    // for Explorer. `reply` is a local that is written only before the return.
    unsafe {
        let _ = SendMessageTimeoutW(
            explorer,
            WM_COPYDATA,
            wparam,
            LPARAM((&raw const cds) as isize),
            SMTO_ABORTIFHUNG,
            3000,
            Some(&mut reply),
        );
    }
    reply
}

fn forward_appbar(explorer: HWND, wparam: WPARAM, data: &[u8]) -> usize {
    const DATA_LEN: usize = 40;
    const HANDLE_AT: usize = 48;
    const PID_AT: usize = 56;

    let Some(explorer_pid) = window_pid(explorer.0 as isize) else {
        return 0;
    };
    let mut packet = data.to_vec();
    let mut handle = [0; 8];
    handle.copy_from_slice(&packet[HANDLE_AT..PID_AT]);
    let handle = HANDLE(usize::from_ne_bytes(handle) as *mut c_void);
    // SAFETY: shell32 allocated `handle` for this process, because it found this proxy window.
    // Windows returns null when there is no shared data, and the block holds an `APPBARDATA` of
    // `DATA_LEN` bytes. Each pointer is used only while its block is locked, and the copy for
    // Explorer is freed once.
    unsafe {
        let ours = SHLockShared(handle, std::process::id());
        if ours.is_null() {
            return forward(explorer, wparam, DW_APPBAR, data);
        }
        let copy = SHAllocShared(Some(ours), DATA_LEN as u32, explorer_pid);
        packet[HANDLE_AT..PID_AT].copy_from_slice(&(copy.0 as usize).to_ne_bytes());
        packet[PID_AT..PID_AT + 4].copy_from_slice(&explorer_pid.to_ne_bytes());
        let reply = forward(explorer, wparam, DW_APPBAR, &packet);
        let answer = SHLockShared(copy, explorer_pid);
        if !answer.is_null() {
            ours.cast::<u8>()
                .copy_from_nonoverlapping(answer.cast(), DATA_LEN);
            let _ = SHUnlockShared(answer);
        }
        let _ = SHUnlockShared(ours);
        let _ = SHFreeShared(copy, explorer_pid);
        reply
    }
}

fn refresh_tray_properties(proxy: HWND) {
    let explorer = find_explorer_primary_tray();
    for name in ["TaskbandHWND", "AllowConsentToStealFocus"] {
        let wide = to_wide(name);
        let key = PCWSTR(wide.as_ptr());
        // SAFETY: `key` points into `wide`, which lives for the full loop pass. The property values
        // are opaque handles that are copied and never dereferenced here.
        unsafe {
            let value = explorer.map(|h| GetPropW(h, key)).unwrap_or_default();
            if value.0.is_null() {
                let _ = RemovePropW(proxy, key);
            } else {
                let _ = SetPropW(proxy, key, Some(value));
            }
        }
    }
}

fn raise_proxy(proxy: HWND) {
    // SAFETY: The call takes handles by value and no pointer. Windows checks `proxy`.
    unsafe {
        let _ = SetWindowPos(
            proxy,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

unsafe extern "system" fn tray_proxy_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            let Some(shared) = LOCAL_SHARED.with_borrow(Clone::clone) else {
                return LRESULT(0);
            };

            // Windows marshals WM_COPYDATA for the lifetime of this synchronous call.
            // SAFETY: Windows refuses to post `WM_COPYDATA`, so `lparam` is null or points to an
            // aligned `COPYDATASTRUCT` that stays valid until this procedure returns.
            let Some(cds) = (unsafe { (lparam.0 as *const COPYDATASTRUCT).as_ref() }) else {
                return LRESULT(0);
            };
            if cds.lpData.is_null()
                || !(1..=EXTENDED_NOTIFY_PACKET_SIZE).contains(&(cds.cbData as usize))
            {
                return LRESULT(0);
            }
            // SAFETY: `lpData` is not null, and Windows copied `cbData` bytes there for this
            // message. The size check above limits the length, and `bytes` is not used after this
            // procedure returns.
            let bytes =
                unsafe { std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize) };
            let mut accepted_add = false;
            if cds.dwData == DW_NOTIFY_ICON {
                let Some(pkt) = parse_notify_icon(bytes) else {
                    return LRESULT(0);
                };
                let Some(owner) = window_pid(pkt.hwnd) else {
                    return LRESULT(0);
                };
                // wParam is optional and sender-supplied. It can disprove a match,
                // but it cannot authenticate a process. Keep Windows' default UIPI filter.
                if wparam.0 != 0 && window_pid(wparam.0 as isize) != Some(owner) {
                    return LRESULT(0);
                }
                accepted_add = pkt.action == Nim::Add;
                if !shared.apply_packet(pkt, owner) {
                    return LRESULT(0);
                }
            } else if !valid_shell_request(cds.dwData, bytes) {
                return LRESULT(0);
            }

            // Resolve the current class and Explorer image on every send. Never
            // retain a recycled HWND or hold the icon locks across a synchronous call.
            let reply = match find_explorer_primary_tray() {
                Some(explorer) if cds.dwData == DW_APPBAR => {
                    forward_appbar(explorer, wparam, bytes)
                }
                Some(explorer) => forward(explorer, wparam, cds.dwData, bytes),
                None => 0,
            };
            // Explorer may already know this icon after a TaskbarCreated broadcast.
            LRESULT(if accepted_add { 1 } else { reply as isize })
        }
        WM_TIMER => {
            match wparam.0 {
                TIMER_SWEEP => LOCAL_SHARED.with_borrow(|shared| {
                    if let Some(shared) = shared {
                        shared.sweep_dead();
                    }
                }),
                // Keep proxy Shell_TrayWnd at the front of the HWND Z-order so new tray icons find us first.
                TIMER_ZORDER => {
                    refresh_tray_properties(hwnd);
                    raise_proxy(hwnd);
                }
                TIMER_INITIAL_BROADCAST => {
                    raise_proxy(hwnd);
                    // Non-blocking broadcast so this proxy thread stays responsive inside GetMessageW
                    // to immediately accept every app's Shell_NotifyIconW(NIM_ADD) WM_COPYDATA!
                    // SAFETY: `hwnd` is the live proxy window, on the thread that owns it, and
                    // `TIMER_INITIAL_BROADCAST` is its own timer. The registered message has zero
                    // parameters.
                    unsafe {
                        let _ = KillTimer(Some(hwnd), TIMER_INITIAL_BROADCAST);
                        let created = RegisterWindowMessageW(w!("TaskbarCreated"));
                        let _ = SendNotifyMessageW(HWND_BROADCAST, created, WPARAM(0), LPARAM(0));
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: The call takes only an exit code, and this thread owns the message loop that
            // gets `WM_QUIT`.
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl TrayHost {
    /// Starts the proxy `Shell_TrayWnd` on a dedicated Win32 thread and notifies `notify_hwnd`
    /// with `notify_msg` whenever tray icons change.
    pub fn start(notify_hwnd: Option<isize>, notify_msg: u32) -> Self {
        let shared = Arc::new(TrayShared {
            notify_hwnd: Mutex::new(notify_hwnd),
            notify_msg,
            ..Default::default()
        });
        let proxy_hwnd = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(true));

        let sh_bg = shared.clone();
        let ph_bg = proxy_hwnd.clone();
        let run_bg = running.clone();

        let thread = thread::Builder::new()
            .name("macos-dock-tray-host".into())
            .spawn(move || {
                LOCAL_SHARED.set(Some(sh_bg));

                // SAFETY: The class name is static, and `tray_proxy_wndproc` has the `WNDPROC`
                // signature and lives as long as the process. This thread creates the window, runs
                // its message loop and destroys it. `cls` and `msg` are live locals for the calls
                // that use them.
                unsafe {
                    let hinst = GetModuleHandleW(None).unwrap_or_default();
                    let cls = WNDCLASSW {
                        lpfnWndProc: Some(tray_proxy_wndproc),
                        hInstance: hinst.into(),
                        lpszClassName: w!("Shell_TrayWnd"),
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&cls);

                    let Ok(hwnd) = CreateWindowExW(
                        WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                        w!("Shell_TrayWnd"),
                        w!(""),
                        WS_POPUP,
                        0,
                        0,
                        0,
                        0,
                        None,
                        None,
                        Some(hinst.into()),
                        None,
                    ) else {
                        log::warn!("Failed to create proxy Shell_TrayWnd");
                        return;
                    };

                    refresh_tray_properties(hwnd);
                    raise_proxy(hwnd);

                    *ph_bg.lock() = Some(hwnd.0 as isize);

                    let _ = SetTimer(Some(hwnd), TIMER_SWEEP, 5000, None);
                    let _ = SetTimer(Some(hwnd), TIMER_ZORDER, 250, None);
                    // Fire non-blocking TaskbarCreated once we are actively pumping GetMessageW!
                    let _ = SetTimer(Some(hwnd), TIMER_INITIAL_BROADCAST, 350, None);

                    let mut msg = MSG::default();
                    while run_bg.load(Ordering::Relaxed)
                        && GetMessageW(&mut msg, None, 0, 0).as_bool()
                    {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    let _ = DestroyWindow(hwnd);
                    *ph_bg.lock() = None;
                }

                LOCAL_SHARED.set(None);
            })
            .ok();

        Self {
            shared,
            proxy_hwnd,
            running,
            thread,
        }
    }

    pub fn set_notify_hwnd(&self, hwnd: Option<isize>) {
        *self.shared.notify_hwnd.lock() = hwnd;
    }

    /// Returns all currently visible tray icons with valid bitmaps.
    pub fn snapshot(&self) -> Vec<TrayIconEntry> {
        self.shared.snapshot()
    }

    /// Delivers a left/double/right/middle click to the owning tray app window.
    pub fn click_icon(&self, key: TrayKey, click: TrayClick, cursor_x: i32, cursor_y: i32) {
        let list = self.shared.icons.lock();
        let found = list.iter().find(|i| i.key == key).cloned();
        drop(list);
        let Some(entry) = found else {
            return;
        };
        let Some(cb_msg) = entry.callback_message else {
            return;
        };
        let hwnd = HWND(entry.hwnd as *mut c_void);
        if !entry.is_alive() {
            self.shared.sweep_dead();
            return;
        }
        // SAFETY: `hwnd` is passed by value and checked by Windows. The callback message number is
        // 0x400 or higher, so Windows does not treat its parameters as pointers.
        unsafe {
            let _ = AllowSetForegroundWindow(entry.owner_pid);
            for cb in build_click_callbacks(entry.uid, entry.version, click, cursor_x, cursor_y) {
                let _ = SendNotifyMessageW(hwnd, cb_msg, WPARAM(cb.wparam), LPARAM(cb.lparam));
            }
        }
    }
}

impl Drop for TrayHost {
    fn drop(&mut self) {
        self.running.store(false, Ordering::Relaxed);
        if let Some(h) = *self.proxy_hwnd.lock() {
            // SAFETY: `WM_CLOSE` is posted with zero parameters. The proxy thread clears
            // `proxy_hwnd` after it destroys the window, and Windows checks the handle if that
            // happens at the same time.
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut c_void)), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_forwarding_checks_layout_and_operation() {
        let mut appbar = [0u8; 64];
        appbar[0] = 40;
        appbar[40] = 3;
        assert!(valid_shell_request(DW_APPBAR, &appbar));
        assert!(!valid_shell_request(DW_APPBAR, &appbar[..63]));
        assert!(!valid_shell_request(999, &appbar));
        appbar[12] = 4;
        assert!(!valid_shell_request(DW_APPBAR, &appbar));
        appbar[40] = 13;
        assert!(!valid_shell_request(DW_APPBAR, &appbar));

        let mut rect = [0u8; 40];
        rect[..4].copy_from_slice(&dock_core::tray_wire::NOTIFY_SIGNATURE.to_le_bytes());
        rect[4] = 1;
        rect[8] = 32;
        rect[16] = 1;
        assert!(valid_shell_request(DW_ICON_RECT, &rect));
        assert!(!valid_shell_request(DW_ICON_RECT, &rect[..39]));
        rect[16] = 0;
        assert!(!valid_shell_request(DW_ICON_RECT, &rect));
        rect[24] = 1;
        assert!(valid_shell_request(DW_ICON_RECT, &rect));
        rect[4] = 255;
        assert!(!valid_shell_request(DW_ICON_RECT, &rect));
    }

    #[test]
    fn tray_guid_cannot_switch_window_or_process() {
        let shared = TrayShared::default();
        let mut pkt = NotifyIconPacket {
            action: Nim::Add,
            hwnd: 1,
            uid: 2,
            callback_message: Some(0x8001),
            hicon: None,
            tip: None,
            hidden: None,
            version: None,
            guid: Some([3; 16]),
        };
        assert!(!shared.apply_packet(pkt.clone(), 0));
        assert!(shared.apply_packet(pkt.clone(), 10));
        pkt.action = Nim::Modify;
        assert!(!shared.apply_packet(pkt.clone(), 11));
        pkt.hwnd = 2;
        assert!(!shared.apply_packet(pkt.clone(), 10));
        pkt.action = Nim::Delete;
        assert!(!shared.apply_packet(pkt.clone(), 11));
        assert_eq!(shared.icons.lock().len(), 1);
        pkt.hwnd = 1;
        assert!(shared.apply_packet(pkt, 10));
        assert!(shared.icons.lock().is_empty());
    }

    #[test]
    fn restarted_app_replaces_its_dead_guid_icon() {
        let shared = TrayShared::default();
        let pkt = NotifyIconPacket {
            action: Nim::Add,
            hwnd: 1,
            uid: 2,
            callback_message: None,
            hicon: None,
            tip: None,
            hidden: None,
            version: None,
            guid: Some([3; 16]),
        };
        assert!(shared.apply_packet(pkt.clone(), 10));
        assert!(shared.apply_packet(NotifyIconPacket { hwnd: 2, ..pkt }, 11));
        let list = shared.icons.lock();
        assert_eq!((list.len(), list[0].owner_pid), (1, 11));
    }
}
