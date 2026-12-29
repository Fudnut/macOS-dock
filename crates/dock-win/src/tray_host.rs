//! Real Windows 11 System Tray host (`Shell_TrayWnd` proxy).
//!
//! Creates a hidden window of class `Shell_TrayWnd` positioned ahead of Explorer's own
//! `Shell_TrayWnd`, broadcasts `TaskbarCreated` once so running background apps (Discord, Steam,
//! OneDrive, VPNs, NVIDIA, etc.) re-register their notification icons, captures each icon's
//! `HICON` bitmap, tooltip, and callback info, and forwards EVERY `WM_COPYDATA` untouched to
//! Explorer's real `Shell_TrayWnd` so Explorer's tray remains 100% intact.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use dock_core::tray_wire::{
    DW_NOTIFY_ICON, Nim, TrayClick, TrayKey, build_click_callbacks, parse_notify_icon,
};
use parking_lot::Mutex;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
    DestroyWindow, DispatchMessageW, GetMessageW, GetPropW, GetWindowThreadProcessId, HICON,
    HWND_BROADCAST, HWND_TOPMOST, IsWindow, KillTimer, MSG, MSGFLT_ALLOW, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW, SendNotifyMessageW, SetPropW, SetTimer,
    SetWindowPos, TranslateMessage, WM_COPYDATA, WM_DESTROY, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{PCWSTR, w};

use crate::icons::{IconBitmap, hicon_to_bgra};
use crate::taskbar::find_explorer_primary_tray;
use crate::to_wide;

/// One live notification-area tray icon hosted by our dock.
#[derive(Clone, Debug)]
pub struct TrayIconEntry {
    pub key: TrayKey,
    pub hwnd: isize,
    pub owner_pid: u32,
    pub uid: u32,
    pub callback_message: Option<u32>,
    pub version: u32,
    pub tip: String,
    pub hidden: bool,
    pub icon: Option<IconBitmap>,
}

struct TrayShared {
    icons: Mutex<Vec<TrayIconEntry>>,
    index: Mutex<HashMap<TrayKey, usize>>,
    generation: AtomicU64,
    explorer_tray: Mutex<Option<isize>>,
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
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(h) = *self.notify_hwnd.lock() {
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

    fn apply_packet(&self, pkt: dock_core::tray_wire::NotifyIconPacket) {
        let key = pkt.key();
        let mut owner_pid = 0u32;
        if pkt.hwnd != 0 {
            unsafe {
                GetWindowThreadProcessId(HWND(pkt.hwnd as *mut c_void), Some(&mut owner_pid));
            }
        }
        // Extract icon bitmap synchronously while the sender's HICON is guaranteed alive.
        let bmp = pkt.hicon.and_then(|h| hicon_to_bgra(HICON(h as *mut c_void)));

        let mut list = self.icons.lock();
        let mut idx_map = self.index.lock();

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
                    if pkt.hwnd != 0 {
                        entry.hwnd = pkt.hwnd;
                    }
                    if owner_pid != 0 {
                        entry.owner_pid = owner_pid;
                    }
                    entry.uid = pkt.uid;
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
    }

    fn sweep_dead(&self) {
        let mut list = self.icons.lock();
        let before = list.len();
        list.retain(|entry| {
            if entry.hwnd == 0 {
                return false;
            }
            let hwnd = HWND(entry.hwnd as *mut c_void);
            if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return false;
            }
            let mut pid = 0u32;
            unsafe {
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
            }
            entry.owner_pid == 0 || pid == entry.owner_pid
        });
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

unsafe fn broadcast_taskbar_created(proxy_hwnd: HWND) {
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

            // 1. Always forward untouched to Explorer's real Shell_TrayWnd FIRST.
            let explorer = *shared.explorer_tray.lock();
            let mut explorer_reply = 0usize;
            if let Some(exp) = explorer {
                let exp_hwnd = HWND(exp as *mut c_void);
                if unsafe { IsWindow(Some(exp_hwnd)).as_bool() } {
                    let _ = unsafe {
                        SendMessageTimeoutW(
                            exp_hwnd,
                            WM_COPYDATA,
                            wparam,
                            lparam,
                            SMTO_ABORTIFHUNG,
                            3000,
                            Some(&mut explorer_reply),
                        )
                    };
                }
            }

            // 2. Inspect and capture the icon/tooltip/callback into our dock's model.
            let cds = unsafe { &*(lparam.0 as *const COPYDATASTRUCT) };
            if cds.dwData == DW_NOTIFY_ICON && !cds.lpData.is_null() && cds.cbData > 0 {
                let bytes = unsafe {
                    std::slice::from_raw_parts(cds.lpData.cast::<u8>(), cds.cbData as usize)
                };
                if let Some(pkt) = parse_notify_icon(bytes) {
                    let is_add = pkt.action == Nim::Add;
                    shared.apply_packet(pkt);
                    // On first TaskbarCreated re-add, Explorer may reply 0 (already known) while
                    // our proxy just learned it; returning 1 allows the app to send NIM_SETVERSION.
                    if is_add && explorer_reply == 0 {
                        return LRESULT(1);
                    }
                }
            }

            LRESULT(explorer_reply as isize)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_SWEEP {
                LOCAL_SHARED.with(|s| {
                    if let Some(sh) = s.borrow().as_ref() {
                        sh.sweep_dead();
                    }
                });
            } else if wparam.0 == TIMER_ZORDER {
                // Keep proxy Shell_TrayWnd at the front of the HWND Z-order so new tray icons find us first.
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
                unsafe {
                    let _ = KillTimer(Some(hwnd), TIMER_INITIAL_BROADCAST);
                    broadcast_taskbar_created(hwnd);
                }
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

impl TrayHost {
    /// Starts the proxy `Shell_TrayWnd` on a dedicated Win32 thread and notifies `notify_hwnd`
    /// with `notify_msg` whenever tray icons change.
    pub fn start(notify_hwnd: Option<isize>, notify_msg: u32) -> Self {
        let explorer_hwnd = find_explorer_primary_tray().map(|h| h.0 as isize);
        let shared = Arc::new(TrayShared {
            icons: Mutex::new(Vec::new()),
            index: Mutex::new(HashMap::new()),
            generation: AtomicU64::new(0),
            explorer_tray: Mutex::new(explorer_hwnd),
            notify_hwnd: Mutex::new(notify_hwnd),
            notify_msg,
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

                    // Allow elevated apps to deliver WM_COPYDATA to our non-elevated tray host.
                    let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);

                    // Copy key Explorer properties (TaskbandHWND, etc.) so ITaskbarList3 keeps working.
                    if let Some(exp) = *sh_bg.explorer_tray.lock() {
                        let exp_h = HWND(exp as *mut c_void);
                        for prop_name in ["TaskbandHWND", "AllowConsentToStealFocus"] {
                            let w = to_wide(prop_name);
                            let val = GetPropW(exp_h, PCWSTR(w.as_ptr()));
                            if !val.0.is_null() {
                                let _ = SetPropW(hwnd, PCWSTR(w.as_ptr()), Some(val));
                            }
                        }
                    }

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
                    while run_bg.load(Ordering::Relaxed) && GetMessageW(&mut msg, None, 0, 0).as_bool() {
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

    pub fn generation(&self) -> u64 {
        self.shared.generation.load(Ordering::Relaxed)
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
        unsafe {
            if !IsWindow(Some(hwnd)).as_bool() {
                self.shared.sweep_dead();
                return;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if entry.owner_pid != 0 && pid != entry.owner_pid {
                self.shared.sweep_dead();
                return;
            }
            if pid != 0 {
                let _ = AllowSetForegroundWindow(pid);
            }
            let callbacks = build_click_callbacks(entry.uid, entry.version, click, cursor_x, cursor_y);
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
            unsafe {
                let _ = PostMessageW(Some(HWND(h as *mut c_void)), 0x0010 /* WM_CLOSE */, WPARAM(0), LPARAM(0));
            }
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
