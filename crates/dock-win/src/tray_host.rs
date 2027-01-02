//! Real Windows 11 System Tray host (`Shell_TrayWnd` proxy).
//!
//! Creates a hidden window of class `Shell_TrayWnd` positioned ahead of Explorer's own
//! `Shell_TrayWnd`, broadcasts `TaskbarCreated` once so running background apps (Discord, Steam,
//! OneDrive, VPNs, NVIDIA, etc.) re-register their notification icons, captures each icon's
//! bitmap, tooltip, and callback. Only validated shell requests reach Explorer's current tray.

use std::collections::HashMap;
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
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetMessageW, GetPropW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_TOPMOST, IsWindow,
    KillTimer, MSG, PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW,
    RemovePropW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW,
    SendNotifyMessageW, SetPropW, SetTimer, SetWindowPos, TranslateMessage, WM_COPYDATA,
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
    pub hwnd: isize,
    pub owner_pid: u32,
    pub uid: u32,
    pub callback_message: Option<u32>,
    pub version: u32,
    pub tip: String,
    pub hidden: bool,
    pub icon: Option<IconBitmap>,
}

#[derive(Default)]
struct TrayShared {
    icons: Mutex<Vec<TrayIconEntry>>,
    index: Mutex<HashMap<TrayKey, usize>>,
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
        let bmp = pkt
            .hicon
            .and_then(|h| hicon_to_bgra(HICON(h as *mut c_void)));

        let mut list = self.icons.lock();
        let mut idx_map = self.index.lock();

        if owner_pid == 0
            || idx_map.get(&key).is_some_and(|&pos| {
                let old = &list[pos];
                old.owner_pid != owner_pid || old.hwnd != pkt.hwnd
            })
        {
            return false;
        }

        match pkt.action {
            Nim::Delete => {
                if let Some(pos) = idx_map.remove(&key) {
                    list.remove(pos);
                    // Rebuild index map after removal.
                    idx_map.clear();
                    for (i, e) in list.iter().enumerate() {
                        idx_map.insert(e.key, i);
                    }
                    drop(idx_map);
                    drop(list);
                    self.bump();
                }
            }
            Nim::Add | Nim::Modify | Nim::SetVersion => {
                if let Some(&pos) = idx_map.get(&key) {
                    let entry = &mut list[pos];
                    if matches!(pkt.action, Nim::Add | Nim::Modify) {
                        entry.uid = pkt.uid;
                    }
                    if let Some(cb) = pkt.callback_message {
                        entry.callback_message = Some(cb);
                    }
                    if let Some(v) = pkt.version {
                        entry.version = v;
                    }
                    if let Some(t) = pkt.tip {
                        entry.tip = t;
                    }
                    if let Some(h) = pkt.hidden {
                        entry.hidden = h;
                    }
                    if let Some(b) = bmp {
                        entry.icon = Some(b);
                    }
                } else if pkt.action != Nim::SetVersion && list.len() < 128 {
                    let pos = list.len();
                    list.push(TrayIconEntry {
                        key,
                        id: tray_icon_id(key, owner_pid),
                        hwnd: pkt.hwnd,
                        owner_pid,
                        uid: pkt.uid,
                        callback_message: pkt.callback_message,
                        version: pkt.version.unwrap_or(0),
                        tip: pkt.tip.unwrap_or_default(),
                        hidden: pkt.hidden.unwrap_or(false),
                        icon: bmp,
                    });
                    idx_map.insert(key, pos);
                }
                drop(idx_map);
                drop(list);
                self.bump();
            }
            Nim::SetFocus => {}
        }
        true
    }

    fn sweep_dead(&self) {
        let mut list = self.icons.lock();
        let before = list.len();
        list.retain(|entry| window_pid(entry.hwnd) == Some(entry.owner_pid));
        if list.len() != before {
            let mut idx_map = self.index.lock();
            idx_map.clear();
            for (i, e) in list.iter().enumerate() {
                idx_map.insert(e.key, i);
            }
            drop(idx_map);
            drop(list);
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

unsafe fn broadcast_taskbar_created(proxy_hwnd: HWND) {
    // SAFETY: Both calls take handles by value, and the registered message has zero parameters.
    // Windows checks `proxy_hwnd`.
    unsafe {
        // Ensure our proxy Shell_TrayWnd is first in Z-order before apps call FindWindowW("Shell_TrayWnd").
        let _ = SetWindowPos(
            proxy_hwnd,
            Some(HWND_TOPMOST),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
        let tc_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
        if tc_msg != 0 {
            // Non-blocking broadcast so this proxy thread stays responsive inside GetMessageW
            // to immediately accept every app's Shell_NotifyIconW(NIM_ADD) WM_COPYDATA!
            let _ = SendNotifyMessageW(HWND_BROADCAST, tc_msg, WPARAM(0), LPARAM(0));
        }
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
            let shared = LOCAL_SHARED.with(|s| s.borrow().clone());
            let Some(shared) = shared else {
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
            let mut reply = 0usize;
            if let Some(explorer) = find_explorer_primary_tray() {
                // SAFETY: `lparam` is the `COPYDATASTRUCT` of the message that is still in
                // progress, so it is valid until the call returns, and Windows copies its data for
                // Explorer. `reply` is a local that is written only before the return.
                unsafe {
                    let _ = SendMessageTimeoutW(
                        explorer,
                        WM_COPYDATA,
                        wparam,
                        lparam,
                        SMTO_ABORTIFHUNG,
                        3000,
                        Some(&mut reply),
                    );
                }
            }
            // Explorer may already know this icon after a TaskbarCreated broadcast.
            if accepted_add && reply == 0 {
                LRESULT(1)
            } else {
                LRESULT(reply as isize)
            }
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SWEEP {
                LOCAL_SHARED.with(|s| {
                    if let Some(sh) = s.borrow().as_ref() {
                        sh.sweep_dead();
                    }
                });
            } else if wparam.0 == TIMER_ZORDER {
                refresh_tray_properties(hwnd);
                // Keep proxy Shell_TrayWnd at the front of the HWND Z-order so new tray icons find us first.
                // SAFETY: `hwnd` is the proxy window that is processing this timer message, and the
                // call takes no pointer.
                unsafe {
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );
                }
            } else if wparam.0 == TIMER_INITIAL_BROADCAST {
                // SAFETY: `hwnd` is the live proxy window, on the thread that owns it, and
                // `TIMER_INITIAL_BROADCAST` is its own timer. This is also the window that
                // `broadcast_taskbar_created` needs.
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_INITIAL_BROADCAST);
                    broadcast_taskbar_created(hwnd);
                }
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
                LOCAL_SHARED.with(|cell| {
                    *cell.borrow_mut() = Some(sh_bg.clone());
                });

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
                    let _ = SetWindowPos(
                        hwnd,
                        Some(HWND_TOPMOST),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                    );

                    *ph_bg.lock() = Some(hwnd.0 as isize);

                    let _ = SetTimer(Some(hwnd), TIMER_SWEEP, 5000, None);
                    let _ = SetTimer(Some(hwnd), TIMER_ZORDER, 2000, None);
                    // Fire non-blocking TaskbarCreated once we are actively pumping GetMessageW!
                    let _ = SetTimer(Some(hwnd), TIMER_INITIAL_BROADCAST, 350, None);

                    let mut msg = MSG::default();
                    while run_bg.load(Ordering::Relaxed)
                        && GetMessageW(&mut msg, None, 0, 0).as_bool()
                    {
                        let _ = TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }

                    if IsWindow(Some(hwnd)).as_bool() {
                        let _ = DestroyWindow(hwnd);
                    }
                    *ph_bg.lock() = None;
                }

                LOCAL_SHARED.with(|cell| {
                    *cell.borrow_mut() = None;
                });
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
        let found = {
            let list = self.shared.icons.lock();
            list.iter().find(|i| i.key == key).cloned()
        };
        let Some(entry) = found else {
            return;
        };
        let Some(cb_msg) = entry.callback_message else {
            return;
        };
        let hwnd = HWND(entry.hwnd as *mut c_void);
        // SAFETY: `hwnd` is passed by value and checked by Windows. The callback message number is
        // 0x400 or higher, so Windows does not treat its parameters as pointers.
        unsafe {
            if window_pid(entry.hwnd) != Some(entry.owner_pid) {
                self.shared.sweep_dead();
                return;
            }
            let _ = AllowSetForegroundWindow(entry.owner_pid);
            let callbacks =
                build_click_callbacks(entry.uid, entry.version, click, cursor_x, cursor_y);
            for cb in callbacks {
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
                let _ = PostMessageW(
                    Some(HWND(h as *mut c_void)),
                    0x0010, /* WM_CLOSE */
                    WPARAM(0),
                    LPARAM(0),
                );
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
            flags: 0,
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
}
