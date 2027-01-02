//! Main interactive dock window, 4-edge layout & hit-testing, animations, drag-to-reorder,
//! tray interaction, auto-hide, fullscreen detection, and Win32 message loop.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::{
    DockEdge, DockSurfaceLayout, LayoutParams, Rect, RectF, compute_surface_layout,
    point_in_preview_corridor,
};
use dock_core::magnify::{
    SlotKind, Spring, launch_bounce_offset, lift_offset, magnified_spans, rest_spans,
};
use dock_core::model::{
    ClickDecision, DockItem, IconSource, app_to_pinned_entry, decide_left_click, merge_items,
    move_app_to_pin, reorder_pins,
};
use dock_core::tray_wire::TrayClick;
use dock_win::actions::{
    close_window, focus_window, launch, minimize_window, open_file_location, open_place,
    open_task_manager, trigger_notifications_calendar, trigger_quick_settings, trigger_search,
    trigger_start_menu,
};
use dock_win::appbar::{AppBarBand, WM_APPBAR_NOTIFY};
use dock_win::icons::{IconBitmap, IconCache, is_recycle_bin_full, place_icon_source_with_bin};
use dock_win::monitors::{MonitorInfo, cursor_pos, primary_monitor};
use dock_win::pins::{import_windows_taskbar_pins, pinned_entry_from_file};
use dock_win::preview::HoverPreview;
use dock_win::sysinfo::{
    SystemStatus, read_system_status, set_start_with_windows, step_audio_volume, toggle_audio_mute,
};
use dock_win::taskbar::TaskbarController;
use dock_win::tray_host::{TrayHost, TrayIconEntry};
use dock_win::windows_enum::{foreground_app_hwnd, is_fullscreen_on_monitor, list_running_windows};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, HGDIOBJ, RGN_OR, ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};

const WM_MOUSELEAVE: u32 = 0x02A3;
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HTCLIENT,
    HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MSG, PostQuitMessage, RegisterClassW,
    RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetTimer, SetWindowPos,
    ShowWindow, TranslateMessage, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED,
    WM_DROPFILES, WM_ENDSESSION, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_NCHITTEST, WM_QUERYENDSESSION, WM_RBUTTONUP,
    WM_SETTINGCHANGE, WM_TIMER, WM_USER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::gfx::{DockRenderer, FrameDraw};
use crate::menu::{AppMenuAction, DockMenuAction, TrayMenuItem, show_app_menu, show_dock_menu};
use crate::settings_ui::{
    WM_SETTINGS_CHANGED, WM_SETTINGS_QUIT, WM_SETTINGS_REIMPORT_PINS, open_settings_window,
    take_updated_config,
};
use crate::tray_popup::{TrayOverflowPopup, WM_TRAY_POPUP_ACTION, take_pending_tray_action};

const WM_TRAY_UPDATED: u32 = WM_USER + 0x77;
const WM_BIN_UPDATED: u32 = WM_USER + 0x78;
const MA_NOACTIVATE: isize = 3;

const TIMER_ANIM: usize = 1;
const TIMER_REFRESH: usize = 2;
const TIMER_STATUS: usize = 3;
const TIMER_EDGE_SENSOR: usize = 4;

/// Interactive target hit-tested under the pointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HitTarget {
    StartButton,
    SearchButton,
    Item(usize),
    TrayIcon(usize),
    TrayOverflow,
    Volume,
    Network,
    Clock,
    Settings,
    GlassBackground,
}

/// Computed visual rect for one dock item slot (in window-local device pixels).
#[derive(Clone, Copy, Debug)]
pub struct RenderedSlot {
    pub rect: RectF,
    pub hit_rect: RectF,
}

struct DragState {
    app_id: String,
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    active: bool,
}

struct BounceAnim {
    app_id: String,
    started: Instant,
}

pub struct DockApp {
    hwnd: HWND,
    taskbar_created_msg: u32,
    config: DockConfig,
    monitor: MonitorInfo,
    renderer: DockRenderer,
    appbar: AppBarBand,
    taskbar: TaskbarController,
    tray_host: TrayHost,
    preview: Option<HoverPreview>,
    tray_popup: Option<TrayOverflowPopup>,
    icons: IconCache,
    status: SystemStatus,

    items: Vec<DockItem>,
    tray_icons: Vec<TrayIconEntry>,
    tray_overflow: Vec<TrayIconEntry>,
    tray_gen: u64,
    foreground_hwnd: isize,
    fullscreen_active: bool,

    // Cached current frame geometry (window-local device px)
    surface: DockSurfaceLayout,
    start_btn: Option<RectF>,
    search_btn: Option<RectF>,
    slots: Vec<RenderedSlot>,
    tray_rects: Vec<RectF>,
    tray_overflow_btn: Option<RectF>,
    volume_btn: Option<RectF>,
    network_btn: Option<RectF>,
    clock_rect: Option<RectF>,
    settings_btn: Option<RectF>,

    // Animation & interaction state
    started_at: Instant,
    pointer_local: Option<(f32, f32)>,
    pointer_along_rest: Option<f32>,
    pointer_in_dock: bool,
    presence: Spring,
    hide_spring: Spring,
    last_frame: Instant,
    hovered: Option<HitTarget>,
    hover_started: Option<Instant>,
    preview_leave_at: Option<Instant>,
    drag: Option<DragState>,
    bounce: Option<BounceAnim>,
    menu_open: bool,
    tracking_mouse: bool,
    applied_start_with_windows: Option<bool>,
    recycle_bin_full: bool,
    bin_poller_full: Arc<AtomicBool>,
    bin_poller_stop: Arc<(Mutex<bool>, Condvar)>,
    window_shown: bool,
    applied_region_rects: Vec<Rect>,
}

fn spawn_recycle_bin_poller(
    notify_hwnd: isize,
    full_flag: Arc<AtomicBool>,
    stop: Arc<(Mutex<bool>, Condvar)>,
) {
    let _ = std::thread::Builder::new()
        .name("macos-dock-bin-poller".into())
        .spawn(move || {
            let Ok(_com) = dock_win::initialize_com() else {
                log::warn!("Could not initialize COM for Recycle Bin monitoring");
                return;
            };
            let mut last = false;
            loop {
                let now_full = is_recycle_bin_full();
                full_flag.store(now_full, Ordering::Relaxed);
                if now_full != last {
                    last = now_full;
                    // SAFETY: `notify_hwnd` is the handle value of the dock window. The message
                    // goes to the thread that owns it and has zero parameters, so no pointer
                    // crosses threads. If the window is gone, the post fails.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                            Some(HWND(notify_hwnd as *mut std::ffi::c_void)),
                            WM_BIN_UPDATED,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
                let (lock, cvar) = &*stop;
                let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
                let (guard, _) = cvar
                    .wait_timeout(guard, Duration::from_secs(10))
                    .unwrap_or_else(|e| e.into_inner());
                if *guard {
                    break;
                }
            }
        });
}

thread_local! {
    static APP_CELL: RefCell<Option<DockApp>> = const { RefCell::new(None) };
}

impl DockApp {
    pub fn run(
        edge_override: Option<DockEdge>,
        style_override: Option<DockStyle>,
        disable_hide_taskbar: bool,
    ) -> Result<()> {
        let mut config = load_config(edge_override, style_override, disable_hide_taskbar)?;

        let _com = dock_win::initialize_com().context("Initialize shell COM apartment")?;
        if !config.pins_imported && config.pinned_apps.is_empty() {
            config.pinned_apps = import_windows_taskbar_pins();
            config.pins_imported = true;
            let _ = config.save();
        }

        let mut app = DockApp::new(config)?;

        spawn_recycle_bin_poller(
            app.hwnd.0 as isize,
            app.bin_poller_full.clone(),
            app.bin_poller_stop.clone(),
        );

        app.refresh_windows();
        app.refresh_tray();
        app.apply_shell_integrations();
        app.relayout_and_render(true);

        // SAFETY: `app.hwnd` is the live dock window of this thread. No timer has a callback, so
        // Windows only sends `WM_TIMER` messages to it.
        unsafe {
            let _ = SetTimer(Some(app.hwnd), TIMER_ANIM, 16, None);
            let _ = SetTimer(Some(app.hwnd), TIMER_REFRESH, 250, None);
            let _ = SetTimer(Some(app.hwnd), TIMER_STATUS, 2000, None);
            let _ = SetTimer(Some(app.hwnd), TIMER_EDGE_SENSOR, 60, None);
        }

        log::info!(
            "Dock loop starting: win_rect={:?} mid_pill=({:.0},{:.0},{:.0}x{:.0}) slots={} mag={:?} fs={}",
            app.surface.window_rect,
            app.surface.middle_pill.x,
            app.surface.middle_pill.y,
            app.surface.middle_pill.w,
            app.surface.middle_pill.h,
            app.slots.len(),
            app.config.magnification,
            app.fullscreen_active,
        );

        APP_CELL.with(|cell| {
            *cell.borrow_mut() = Some(app);
        });

        // Main Win32 message loop.
        let mut msg = MSG::default();
        // SAFETY: `msg` is a live local that `GetMessageW` fills before each dispatch. That call
        // fails only for a bad window or pointer, and neither is passed here.
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        // Clean shutdown: restore Windows 11 taskbar, remove AppBar, stop tray proxy.
        APP_CELL.with(|cell| {
            if let Some(mut app) = cell.borrow_mut().take() {
                app.shutdown();
            }
        });
        Ok(())
    }

    fn new(config: DockConfig) -> Result<Self> {
        let monitor = primary_monitor().context("No active display monitor found")?;
        let status = read_system_status(config.clock_24h);

        let hwnd = create_dock_window()?;
        // SAFETY: The message name is a static NUL-terminated string, and the call returns a
        // number.
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

        let renderer = DockRenderer::new(
            hwnd,
            status.light_theme,
            config.edge,
            config.corner_radius * monitor.scale(),
            config.shimmer,
        )
        .context("Failed to initialize Windows 11 Composition renderer")?;

        let appbar = AppBarBand::new(hwnd);
        let mut taskbar = TaskbarController::new(DockConfig::config_dir());
        if config.hide_windows_taskbar
            && let Err(e) = taskbar.engage()
        {
            log::warn!("Could not hide Windows taskbar: {e}");
        }

        let tray_host = TrayHost::start(Some(hwnd.0 as isize), WM_TRAY_UPDATED);
        let preview = HoverPreview::new().ok();
        let tray_popup = TrayOverflowPopup::new(hwnd).ok();

        let initial_hide = if config.auto_hide { 1.0 } else { 0.0 };
        let dummy_surface = DockSurfaceLayout {
            window_rect: Rect::from_xywh(0, 0, 100, 100),
            reserved_thickness: 72,
            left_pill: None,
            middle_pill: RectF::new(0.0, 0.0, 100.0, 72.0),
            right_pill: None,
            headroom_px: 60.0,
        };

        Ok(DockApp {
            hwnd,
            taskbar_created_msg,
            config,
            monitor,
            renderer,
            appbar,
            taskbar,
            tray_host,
            preview,
            tray_popup,
            icons: IconCache::default(),
            status,
            items: Vec::new(),
            tray_icons: Vec::new(),
            tray_overflow: Vec::new(),
            tray_gen: 0,
            foreground_hwnd: 0,
            fullscreen_active: false,
            surface: dummy_surface,
            start_btn: None,
            search_btn: None,
            slots: Vec::new(),
            tray_rects: Vec::new(),
            tray_overflow_btn: None,
            volume_btn: None,
            network_btn: None,
            clock_rect: None,
            settings_btn: None,
            started_at: Instant::now(),
            pointer_local: None,
            pointer_along_rest: None,
            pointer_in_dock: false,
            presence: Spring::new(0.0, 24.0, 0.92),
            hide_spring: Spring::new(initial_hide, 20.0, 1.0),
            last_frame: Instant::now(),
            hovered: None,
            hover_started: None,
            preview_leave_at: None,
            drag: None,
            bounce: None,
            menu_open: false,
            tracking_mouse: false,
            applied_start_with_windows: None,
            recycle_bin_full: false,
            bin_poller_full: Arc::new(AtomicBool::new(false)),
            bin_poller_stop: Arc::new((Mutex::new(false), Condvar::new())),
            window_shown: false,
            applied_region_rects: Vec::new(),
        })
    }

    fn shutdown(&mut self) {
        {
            let (lock, cvar) = &*self.bin_poller_stop;
            if let Ok(mut stop) = lock.lock() {
                *stop = true;
                cvar.notify_all();
            }
        }
        if let Some(ref mut p) = self.preview {
            p.hide();
        }
        if let Some(ref mut tp) = self.tray_popup {
            tp.hide();
        }
        self.appbar.remove();
        self.taskbar.restore();
        self.tray_host.set_notify_hwnd(None);
    }

    fn apply_shell_integrations(&mut self) {
        // 1. Windows 11 Taskbar hiding
        if self.config.hide_windows_taskbar {
            if !self.taskbar.is_active()
                && let Err(e) = self.taskbar.engage()
            {
                log::warn!("Taskbar hide engage failed: {e}");
            }
        } else if self.taskbar.is_active() {
            self.taskbar.restore();
        }

        // 2. Refresh monitor geometry after taskbar hide/autohide change
        if let Some(mon) = primary_monitor() {
            self.monitor = mon;
        }

        // 3. Reserve edge band with Win32 AppBar when reserve_space is on, not auto-hiding, and not fullscreen.
        let should_reserve =
            self.config.reserve_space && !self.config.auto_hide && !self.fullscreen_active;
        let thickness = self.compute_reserved_thickness();
        self.appbar.apply(
            should_reserve,
            self.monitor.rect,
            self.config.edge,
            thickness,
        );

        // Re-enforce taskbar hide right after SHAppBarMessage, because Explorer may re-show Shell_TrayWnd on ABM_SETPOS.
        if self.config.hide_windows_taskbar && self.taskbar.is_active() {
            self.taskbar.re_enforce();
        }

        // 4. Start-with-Windows registry toggle (only write when changed)
        if self.applied_start_with_windows != Some(self.config.start_with_windows)
            && set_start_with_windows(self.config.start_with_windows).is_ok()
        {
            self.applied_start_with_windows = Some(self.config.start_with_windows);
        }
    }

    fn compute_reserved_thickness(&self) -> i32 {
        let s = self.monitor.scale();
        let pill_l = dock_core::geometry::pill_thickness(self.config.icon_size);
        let gap_px = dock_core::geometry::px(self.config.edge_gap, s);
        dock_core::geometry::px(pill_l, s) + gap_px * 2
    }

    fn refresh_windows(&mut self) -> bool {
        let wins = list_running_windows();
        let next_fg = foreground_app_hwnd();
        let next_items = merge_items(
            &self.config.pinned_apps,
            &wins,
            next_fg,
            self.config.show_places,
        );
        let items_changed = next_fg != self.foreground_hwnd || next_items != self.items;
        self.foreground_hwnd = next_fg;
        self.items = next_items;

        // Update fullscreen status
        let fs = if self.config.hide_on_fullscreen {
            is_fullscreen_on_monitor(self.monitor.rect)
        } else {
            false
        };
        let fs_changed = fs != self.fullscreen_active;
        if fs_changed {
            self.fullscreen_active = fs;
            if fs {
                if let Some(ref mut p) = self.preview {
                    p.hide();
                }
                if let Some(ref mut tp) = self.tray_popup {
                    tp.hide();
                }
                self.hide_window();
            }
        }
        items_changed || fs_changed
    }

    fn refresh_tray(&mut self) {
        let (shown, overflow): (Vec<_>, Vec<_>) = self
            .tray_host
            .snapshot()
            .into_iter()
            .enumerate()
            .partition(|(i, t)| self.config.shows_tray_icon(&t.id, *i));
        self.tray_icons = shown.into_iter().map(|(_, t)| t).collect();
        self.tray_overflow = overflow.into_iter().map(|(_, t)| t).collect();
        self.tray_gen = self.tray_gen.wrapping_add(1);
    }

    fn section_lengths_logical(&self, middle_len_logical: f32) -> (f32, f32, f32) {
        let vert = self.config.edge.is_vertical();
        let left_len = if self.config.show_start_search {
            if vert { 82.0 } else { 88.0 }
        } else {
            0.0
        };

        let right_len = if self.config.show_tray_and_clock {
            let visible_tray = self.tray_icons.len();
            let has_overflow = !self.tray_overflow.is_empty();
            let has_tray = visible_tray > 0 || has_overflow;
            if vert {
                let tray_rows = visible_tray.div_ceil(2) as f32;
                let tray_h = if has_tray {
                    tray_rows * 24.0 + if has_overflow { 20.0 } else { 0.0 } + 10.0
                } else {
                    0.0
                };
                // Vertical right section: tray grid + vol/net row + clock/date + settings gear
                tray_h + 28.0 + 44.0 + 26.0 + 16.0
            } else {
                let tray_w = visible_tray as f32 * 24.0
                    + if has_overflow { 20.0 } else { 0.0 }
                    + if has_tray { 10.0 } else { 0.0 };
                // Horizontal right section: tray strip + vol + net + clock + settings gear + padding
                tray_w + 28.0 + 26.0 + 82.0 + 28.0 + 16.0
            }
        } else {
            // Even if clock/tray is hidden, keep a compact settings gear button.
            36.0
        };

        (left_len, middle_len_logical, right_len)
    }

    fn active_drag(&self) -> Option<(usize, &DragState)> {
        let d = self.drag.as_ref().filter(|d| d.active)?;
        let idx = self
            .items
            .iter()
            .position(|i| matches!(i, DockItem::App(a) if a.id == d.app_id))?;
        Some((idx, d))
    }

    /// Applies a tight kernel-level Win32 `SetWindowRgn` covering ONLY the visible glass pill(s),
    /// any currently magnified/protruding icons, and the hover caption. Everything outside this
    /// region passes mouse hover, browser tab close (`×`), and window controls (`— ☐ ×`) straight
    /// through to underlying processes with zero occlusion.
    fn update_window_region(&mut self) {
        let win_w = self.surface.window_rect.width().max(1);
        let win_h = self.surface.window_rect.height().max(1);
        let pad = 3;

        let mut rects: Vec<Rect> = Vec::with_capacity(6);
        let mut push_rect = |r: RectF, extra: i32| {
            let l = (r.x.floor() as i32 - extra).clamp(0, win_w);
            let t = (r.y.floor() as i32 - extra).clamp(0, win_h);
            let rr = (r.right().ceil() as i32 + extra).clamp(0, win_w);
            let b = (r.bottom().ceil() as i32 + extra).clamp(0, win_h);
            if rr > l && b > t {
                rects.push(Rect::new(l, t, rr, b));
            }
        };

        if let Some(lp) = self.surface.left_pill {
            push_rect(lp, pad);
        }
        push_rect(self.surface.middle_pill, pad);
        if let Some(rp) = self.surface.right_pill {
            push_rect(rp, pad);
        }

        // Include magnified/bouncing slots that protrude outside middle_pill.
        if self.presence.value > 0.001 || self.bounce.is_some() {
            let mp = self.surface.middle_pill;
            let mut min_x = f32::INFINITY;
            let mut min_y = f32::INFINITY;
            let mut max_x = f32::NEG_INFINITY;
            let mut max_y = f32::NEG_INFINITY;
            let mut any = false;
            for (slot, item) in self.slots.iter().zip(&self.items) {
                if matches!(item, DockItem::Separator) {
                    continue;
                }
                let r = slot.rect;
                if r.x < mp.x || r.y < mp.y || r.right() > mp.right() || r.bottom() > mp.bottom() {
                    min_x = min_x.min(r.x);
                    min_y = min_y.min(r.y);
                    max_x = max_x.max(r.right());
                    max_y = max_y.max(r.bottom());
                    any = true;
                }
            }
            if any {
                push_rect(
                    RectF::new(min_x, min_y, max_x - min_x, max_y - min_y),
                    pad + 2,
                );
            }
        }

        if let Some((idx, d)) = self.active_drag()
            && let Some(slot) = self.slots.get(idx)
        {
            push_rect(
                RectF::new(
                    d.cur_x - slot.rect.w * 0.5,
                    d.cur_y - slot.rect.h * 0.5,
                    slot.rect.w,
                    slot.rect.h,
                ),
                pad + 2,
            );
        }

        if let Some(cap) = self.renderer.caption_bounds() {
            push_rect(cap, pad);
        }

        if rects.is_empty() || rects == self.applied_region_rects {
            return;
        }

        // SAFETY: This function creates each region. `next` is deleted once, after `CombineRgn`
        // copied it. `combined` belongs to Windows after `SetWindowRgn` succeeds, and is deleted
        // here only if that call fails.
        unsafe {
            let first = rects[0];
            let combined = CreateRectRgn(first.left, first.top, first.right, first.bottom);
            if combined.is_invalid() {
                return;
            }
            for r in rects.iter().skip(1) {
                let next = CreateRectRgn(r.left, r.top, r.right, r.bottom);
                if !next.is_invalid() {
                    let _ = CombineRgn(Some(combined), Some(combined), Some(next), RGN_OR);
                    let _ = DeleteObject(HGDIOBJ(next.0));
                }
            }
            // On success, Windows takes ownership of `combined` (must NOT delete it).
            if SetWindowRgn(self.hwnd, Some(combined), false) == 0 {
                let _ = DeleteObject(HGDIOBJ(combined.0));
            } else {
                self.applied_region_rects = rects;
            }
        }
    }

    fn relayout_and_render(&mut self, force_window_move: bool) {
        let should_show = !self.fullscreen_active && self.hide_spring.value < 0.99;
        if !should_show {
            self.hide_window();
            return;
        }

        let s = self.monitor.scale();
        let edge = self.config.edge;
        let vert = edge.is_vertical();
        let slot_kinds: Vec<SlotKind> = self.items.iter().map(|i| i.slot_kind()).collect();

        // Compute rest strip geometry FIRST so `rest_strip_start` is 100% invariant while magnifying.
        let max_mid_l = self.max_middle_len();
        let (rest_slots_l, rest_mid_l) =
            rest_spans(&slot_kinds, self.config.icon_size, Some(max_mid_l));
        let rest_strip_start = self.rest_strip_start(rest_mid_l);

        // Update pointer_along_rest BEFORE computing magnified_spans (zero lag, zero drift!).
        if let Some((px_x, px_y)) = self.pointer_local
            && self.pointer_in_dock
        {
            let p_along = if vert { px_y } else { px_x };
            self.pointer_along_rest = Some((p_along - rest_strip_start) / s);
        }

        let presence_val = self.presence.value.clamp(0.0, 1.0);
        let (mag_spans_l, mag_mid_l) = magnified_spans(
            &slot_kinds,
            self.config.icon_size,
            self.config.magnification,
            self.pointer_along_rest,
            presence_val,
            Some(max_mid_l),
        );

        let (left_l, mid_l, right_l) = self.section_lengths_logical(mag_mid_l);

        let new_surface = compute_surface_layout(&self.surface_params(left_l, mid_l, right_l));
        self.apply_surface(new_surface, force_window_move);

        // Lay out Left, Middle, and Right sub-controls inside the glass pill(s).
        let (left_box, right_box) = self.side_boxes(left_l, right_l);
        self.layout_left_buttons(left_box);

        // --- Middle app & place icons ---
        // Center the strip inside the allocated middle span (important when Unified pill is clamped).
        let strip_start = self.strip_start(self.surface.middle_pill, left_l, right_l, mag_mid_l);
        let bounce_info = self.active_bounce();
        self.layout_slots(
            strip_start,
            &mag_spans_l,
            &rest_slots_l,
            bounce_info,
            presence_val,
        );
        self.layout_right_section(right_box);
        self.render_frame(left_box, right_box);
        self.update_window_region();
        self.show_window();
    }

    fn hide_window(&mut self) {
        if self.window_shown {
            // SAFETY: `self.hwnd` is the dock window of this thread and is passed by value. Hiding
            // it involves no pointer.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.window_shown = false;
        }
    }

    fn max_middle_len(&self) -> f32 {
        let s = self.monitor.scale();
        let monitor = self.monitor.rect;
        let full_len = monitor.width().max(monitor.height()) as f32 / s;
        let (left_l, mid_l, right_l) = self.section_lengths_logical(full_len);
        let surface = compute_surface_layout(&self.surface_params(left_l, mid_l, right_l));
        let (_, avail_px) = self.middle_span(surface.middle_pill, left_l, right_l);
        avail_px / s
    }

    fn surface_params(&self, left_len: f32, middle_len: f32, right_len: f32) -> LayoutParams {
        LayoutParams {
            monitor: self.monitor.rect,
            scale: self.monitor.scale(),
            edge: self.config.edge,
            style: self.config.style,
            icon_size: self.config.icon_size,
            peak_factor: self.config.magnification.peak(),
            edge_gap: self.config.edge_gap,
            left_len,
            middle_len,
            right_len,
            growth_pad: 44.0,
            hide_progress: self.hide_spring.value.clamp(0.0, 1.0),
        }
    }

    fn middle_span(&self, pill: RectF, left_l: f32, right_l: f32) -> (f32, f32) {
        let s = self.monitor.scale();
        let vert = self.config.edge.is_vertical();
        let sep_px = 14.0 * s;
        let mid_origin_along = match self.config.style {
            DockStyle::Islands => {
                if vert {
                    pill.y
                } else {
                    pill.x
                }
            }
            DockStyle::Unified => {
                let left_px = left_l * s;
                if vert {
                    pill.y + if left_l > 0.0 { left_px + sep_px } else { 0.0 }
                } else {
                    pill.x + if left_l > 0.0 { left_px + sep_px } else { 0.0 }
                }
            }
        };
        let avail_mid_px = match self.config.style {
            DockStyle::Islands => {
                if vert {
                    pill.h
                } else {
                    pill.w
                }
            }
            DockStyle::Unified => {
                let total = if vert { pill.h } else { pill.w };
                let l_take = if left_l > 0.0 {
                    left_l * s + sep_px
                } else {
                    0.0
                };
                let r_take = right_l * s + sep_px;
                (total - l_take - r_take).max(40.0)
            }
        };
        (mid_origin_along, avail_mid_px)
    }

    fn strip_start(&self, pill: RectF, left_l: f32, right_l: f32, strip_l: f32) -> f32 {
        let (origin, avail_px) = self.middle_span(pill, left_l, right_l);
        origin + ((avail_px - strip_l * self.monitor.scale()) * 0.5).max(0.0)
    }

    fn rest_strip_start(&self, rest_mid_l: f32) -> f32 {
        let (rest_left_l, rest_mid_l, rest_right_l) = self.section_lengths_logical(rest_mid_l);
        let rest_surface =
            compute_surface_layout(&self.surface_params(rest_left_l, rest_mid_l, rest_right_l));
        self.strip_start(
            rest_surface.middle_pill,
            rest_left_l,
            rest_right_l,
            rest_mid_l,
        )
    }

    fn apply_surface(&mut self, new_surface: DockSurfaceLayout, force_window_move: bool) {
        let moved = force_window_move || new_surface.window_rect != self.surface.window_rect;
        self.surface = new_surface;

        if moved {
            let wr = self.surface.window_rect;
            // SAFETY: `self.hwnd` is the dock window of this thread. The position is passed as
            // numbers, and `HWND_TOPMOST` is a constant.
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    wr.left,
                    wr.top,
                    wr.width().max(1),
                    wr.height().max(1),
                    SWP_NOACTIVATE,
                );
            }
        }
    }

    fn side_boxes(&self, left_l: f32, right_l: f32) -> (Option<RectF>, Option<RectF>) {
        let s = self.monitor.scale();
        let vert = self.config.edge.is_vertical();
        let mp = self.surface.middle_pill;
        match self.config.style {
            DockStyle::Islands => (self.surface.left_pill, self.surface.right_pill),
            DockStyle::Unified => {
                let left_px = left_l * s;
                let right_px = right_l * s;
                if vert {
                    let lb = (left_l > 0.0).then_some(RectF::new(mp.x, mp.y, mp.w, left_px));
                    let rb = Some(RectF::new(mp.x, mp.bottom() - right_px, mp.w, right_px));
                    (lb, rb)
                } else {
                    let lb = (left_l > 0.0).then_some(RectF::new(mp.x, mp.y, left_px, mp.h));
                    let rb = Some(RectF::new(mp.right() - right_px, mp.y, right_px, mp.h));
                    (lb, rb)
                }
            }
        }
    }

    fn layout_left_buttons(&mut self, left_box: Option<RectF>) {
        let s = self.monitor.scale();
        let vert = self.config.edge.is_vertical();
        // --- Left section buttons (Start + Search) ---
        if let Some(lb) = left_box {
            let btn_sz = 34.0 * s;
            if vert {
                let cx = lb.center_x() - btn_sz * 0.5;
                self.start_btn = Some(RectF::new(cx, lb.y + 6.0 * s, btn_sz, btn_sz));
                self.search_btn = Some(RectF::new(
                    cx,
                    lb.y + 6.0 * s + btn_sz + 4.0 * s,
                    btn_sz,
                    btn_sz,
                ));
            } else {
                let cy = lb.center_y() - btn_sz * 0.5;
                self.start_btn = Some(RectF::new(lb.x + 8.0 * s, cy, btn_sz, btn_sz));
                self.search_btn = Some(RectF::new(
                    lb.x + 8.0 * s + btn_sz + 4.0 * s,
                    cy,
                    btn_sz,
                    btn_sz,
                ));
            }
        } else {
            self.start_btn = None;
            self.search_btn = None;
        }
    }

    fn active_bounce(&mut self) -> Option<(String, f32)> {
        let s = self.monitor.scale();
        let now = Instant::now();
        let bounce_info = self.bounce.as_ref().and_then(|b| {
            let elapsed = now.duration_since(b.started).as_secs_f32();
            if elapsed < 1.05 {
                Some((b.app_id.clone(), launch_bounce_offset(elapsed) * s))
            } else {
                None
            }
        });
        if bounce_info.is_none() {
            self.bounce = None;
        }
        bounce_info
    }

    fn layout_slots(
        &mut self,
        strip_start: f32,
        mag_spans_l: &[(f32, f32)],
        rest_slots_l: &[(f32, f32)],
        bounce_info: Option<(String, f32)>,
        presence_val: f32,
    ) {
        let s = self.monitor.scale();
        let edge = self.config.edge;
        let mp = self.surface.middle_pill;
        let icon_pad_outer = 8.0 * s; // baseline offset from outer glass edge (leaves room for running dot)

        self.slots.clear();
        for ((&(off_l, size_l), &(r_off_l, r_w_l)), item) in
            mag_spans_l.iter().zip(rest_slots_l).zip(&self.items)
        {
            let pos = strip_start + off_l * s;
            let sz = size_l * s;
            let bounce_px = match (item, bounce_info.as_ref()) {
                (DockItem::App(a), Some((bid, boff))) if a.id == *bid => *boff,
                _ => 0.0,
            };
            let lift_px = if matches!(item, DockItem::Separator) {
                0.0
            } else if let Some(ptr) = self.pointer_along_rest {
                let rest_center = r_off_l + r_w_l * 0.5;
                lift_offset(
                    ptr - rest_center,
                    r_w_l,
                    self.config.magnification,
                    presence_val,
                ) * s
            } else {
                0.0
            };

            let rect = slot_rect(edge, mp, pos, sz, icon_pad_outer, lift_px, bounce_px);
            // Hit rect covers both the icon and the band back to the glass edge.
            let hit_rect = slot_hit_rect(edge, mp, rect, s);
            self.slots.push(RenderedSlot { rect, hit_rect });
        }
    }

    fn layout_right_section(&mut self, right_box: Option<RectF>) {
        // --- Right section: Live System Tray, Volume, Network, Clock & Date, Settings Gear ---
        self.tray_rects.clear();
        self.tray_overflow_btn = None;
        self.volume_btn = None;
        self.network_btn = None;
        self.clock_rect = None;
        self.settings_btn = None;

        if let Some(rb) = right_box {
            if self.config.show_tray_and_clock {
                let visible_tray = self.tray_icons.len();
                let has_overflow = !self.tray_overflow.is_empty();

                if self.config.edge.is_vertical() {
                    self.layout_tray_vertical(rb, visible_tray, has_overflow);
                } else {
                    self.layout_tray_horizontal(rb, visible_tray, has_overflow);
                }
            } else {
                let s = self.monitor.scale();
                let sz = 24.0 * s;
                self.settings_btn = Some(RectF::new(
                    rb.center_x() - sz * 0.5,
                    rb.center_y() - sz * 0.5,
                    sz,
                    sz,
                ));
            }
        }
    }

    fn layout_tray_vertical(&mut self, rb: RectF, visible_tray: usize, has_overflow: bool) {
        let s = self.monitor.scale();
        let cell = 24.0 * s;

        let mut y = rb.y + 8.0 * s;
        if visible_tray > 0 || has_overflow {
            let col0 = rb.center_x() - cell;
            for i in 0..visible_tray {
                let cx = col0 + (i % 2) as f32 * cell;
                let cy = y + (i / 2) as f32 * cell;
                self.tray_rects.push(RectF::new(cx, cy, cell, cell));
            }
            y += visible_tray.div_ceil(2) as f32 * cell + 2.0 * s;
            if has_overflow {
                self.tray_overflow_btn =
                    Some(RectF::new(rb.center_x() - 12.0 * s, y, 24.0 * s, 18.0 * s));
                y += 20.0 * s;
            }
            y += 6.0 * s;
        }
        let btn_w = 26.0 * s;
        self.volume_btn = Some(RectF::new(
            rb.center_x() - btn_w - 1.0 * s,
            y,
            btn_w,
            24.0 * s,
        ));
        self.network_btn = Some(RectF::new(rb.center_x() + 1.0 * s, y, btn_w, 24.0 * s));
        y += 28.0 * s;
        self.clock_rect = Some(RectF::new(rb.x + 3.0 * s, y, rb.w - 6.0 * s, 40.0 * s));
        y += 42.0 * s;
        self.settings_btn = Some(RectF::new(rb.center_x() - 12.0 * s, y, 24.0 * s, 24.0 * s));
    }

    fn layout_tray_horizontal(&mut self, rb: RectF, visible_tray: usize, has_overflow: bool) {
        let s = self.monitor.scale();
        let cell = 24.0 * s;

        let cy = rb.center_y();
        let mut x = rb.x + 8.0 * s;
        for _ in 0..visible_tray {
            self.tray_rects
                .push(RectF::new(x, cy - cell * 0.5, cell, cell));
            x += cell;
        }
        if has_overflow {
            self.tray_overflow_btn = Some(RectF::new(x, cy - 11.0 * s, 18.0 * s, 22.0 * s));
            x += 20.0 * s;
        }
        if visible_tray > 0 || has_overflow {
            x += 6.0 * s;
        }
        self.volume_btn = Some(RectF::new(x, cy - 14.0 * s, 26.0 * s, 28.0 * s));
        x += 28.0 * s;
        self.network_btn = Some(RectF::new(x, cy - 14.0 * s, 24.0 * s, 28.0 * s));
        x += 26.0 * s;
        let gear_w = 24.0 * s;
        let clock_w = (rb.right() - 8.0 * s - gear_w - 4.0 * s - x).max(60.0 * s);
        self.clock_rect = Some(RectF::new(x, cy - 19.0 * s, clock_w, 38.0 * s));
        self.settings_btn = Some(RectF::new(
            rb.right() - 8.0 * s - gear_w,
            cy - 12.0 * s,
            gear_w,
            24.0 * s,
        ));
    }

    fn cache_icons(&mut self) -> Vec<IconSource> {
        let icon_keys: Vec<(IconSource, Option<IconSource>)> = self
            .items
            .iter()
            .map(|item| match item {
                DockItem::App(a) => (a.icon.clone(), a.fallback_icon.clone()),
                DockItem::Place(p) => (place_icon_source_with_bin(*p, self.recycle_bin_full), None),
                DockItem::Separator => (IconSource::Window(0), None),
            })
            .collect();
        for (i, (primary, fallback)) in icon_keys.iter().enumerate() {
            if !matches!(self.items[i], DockItem::Separator) {
                let _ = self.icons.get_or_load(primary, fallback.as_ref());
            }
        }
        icon_keys.iter().map(|(p, _)| p.clone()).collect()
    }

    fn hover_caption(&self) -> Option<(String, RectF)> {
        // Build hover caption if pointer hovers an item, tray icon, or button (and popups aren't showing).
        let preview_vis = self.preview.as_ref().is_some_and(|p| p.is_visible());
        let tray_popup_vis = self.tray_popup.as_ref().is_some_and(|t| t.is_visible());
        if self.drag.as_ref().is_some_and(|d| d.active) || tray_popup_vis {
            None
        } else {
            match self.hovered {
                Some(HitTarget::Item(idx)) if !preview_vis => self
                    .items
                    .get(idx)
                    .zip(self.slots.get(idx))
                    .and_then(|(it, sl)| {
                        let lbl = it.label();
                        (!lbl.is_empty()).then(|| (lbl.to_string(), sl.rect))
                    }),
                Some(HitTarget::TrayIcon(idx)) => self
                    .tray_icons
                    .get(idx)
                    .zip(self.tray_rects.get(idx))
                    .map(|(t, r)| {
                        let tip = t.tip.lines().next().unwrap_or("Tray App");
                        (tip.to_string(), *r)
                    }),
                Some(HitTarget::TrayOverflow) => self
                    .tray_overflow_btn
                    .map(|r| ("Hidden Tray Icons".into(), r)),
                Some(HitTarget::StartButton) => self.start_btn.map(|r| ("Start".into(), r)),
                Some(HitTarget::SearchButton) => self.search_btn.map(|r| ("Search".into(), r)),
                Some(HitTarget::Volume) => self.volume_btn.map(|r| (self.volume_label(), r)),
                Some(HitTarget::Network) => self.network_btn.map(|r| {
                    (
                        if self.status.online {
                            "Network: Connected".into()
                        } else {
                            "Network: Offline".into()
                        },
                        r,
                    )
                }),
                Some(HitTarget::Settings) => self.settings_btn.map(|r| ("Dock Settings".into(), r)),
                _ => None,
            }
        }
    }

    fn volume_label(&self) -> String {
        if self.status.muted {
            "Volume: Muted (scroll to adjust)".into()
        } else {
            format!("Volume: {}% (scroll to adjust)", self.status.volume_percent)
        }
    }

    fn render_frame(&mut self, left_box: Option<RectF>, right_box: Option<RectF>) {
        let s = self.monitor.scale();
        let edge = self.config.edge;
        // Ensure all icon bitmaps are cached before borrowing for render.
        let item_key_list = self.cache_icons();
        let item_bitmaps: Vec<Option<&IconBitmap>> = item_key_list
            .iter()
            .enumerate()
            .map(|(i, primary)| {
                if matches!(self.items[i], DockItem::Separator) {
                    None
                } else {
                    self.icons.get(primary)
                }
            })
            .collect();

        let tray_draw: Vec<(RectF, &TrayIconEntry)> = self
            .tray_rects
            .iter()
            .copied()
            .zip(self.tray_icons.iter())
            .collect();

        let hover_caption_owned = self.hover_caption();

        let dragging_slot = self.active_drag().map(|(idx, d)| (idx, d.cur_x, d.cur_y));

        let frame = FrameDraw {
            width: self.surface.window_rect.width().max(1) as u32,
            height: self.surface.window_rect.height().max(1) as u32,
            scale: s,
            edge,
            light_theme: self.status.light_theme,
            corner_radius: self.config.corner_radius,
            shimmer: self.config.shimmer,
            visible: !self.fullscreen_active && self.hide_spring.value < 0.98,
            left_pill: self.surface.left_pill,
            middle_pill: self.surface.middle_pill,
            right_pill: self.surface.right_pill,
            left_box,
            right_box,
            start_btn: self.start_btn,
            search_btn: self.search_btn,
            slots: &self.slots,
            items: &self.items,
            item_keys: &item_key_list,
            item_bitmaps: &item_bitmaps,
            dragging_slot,
            tray_gen: self.tray_gen,
            tray_icons: &tray_draw,
            tray_overflow_btn: self.tray_overflow_btn,
            volume_btn: self.volume_btn,
            network_btn: self.network_btn,
            clock_rect: self.clock_rect,
            settings_btn: self.settings_btn,
            show_tray_clock: self.config.show_tray_and_clock,
            status: &self.status,
            hovered: self.hovered,
            hover_caption: hover_caption_owned.as_ref().map(|(t, r)| (t.as_str(), *r)),
        };

        if let Err(e) = self.renderer.render(&frame) {
            log::error!("Render error: {e}");
        }
    }

    fn show_window(&mut self) {
        if !self.window_shown {
            // SAFETY: `self.hwnd` is the dock window of this thread. `SWP_NOMOVE` and `SWP_NOSIZE`
            // make Windows ignore the zero position and size.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOACTIVATE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOMOVE
                        | windows::Win32::UI::WindowsAndMessaging::SWP_NOSIZE,
                );
            }
            self.window_shown = true;
        }
    }

    fn hit_test_local(&self, x: f32, y: f32) -> Option<HitTarget> {
        if self.start_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::StartButton);
        }
        if self.search_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::SearchButton);
        }
        for (i, slot) in self.slots.iter().enumerate() {
            if !matches!(self.items.get(i), Some(DockItem::Separator))
                && slot.hit_rect.contains(x, y)
            {
                return Some(HitTarget::Item(i));
            }
        }
        for (i, r) in self.tray_rects.iter().enumerate() {
            if r.contains(x, y) {
                return Some(HitTarget::TrayIcon(i));
            }
        }
        if self.tray_overflow_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::TrayOverflow);
        }
        if self.volume_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::Volume);
        }
        if self.network_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::Network);
        }
        if self.clock_rect.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::Clock);
        }
        if self.settings_btn.is_some_and(|r| r.contains(x, y)) {
            return Some(HitTarget::Settings);
        }
        if self.surface.middle_pill.contains(x, y)
            || self.surface.left_pill.is_some_and(|r| r.contains(x, y))
            || self.surface.right_pill.is_some_and(|r| r.contains(x, y))
        {
            return Some(HitTarget::GlassBackground);
        }
        None
    }

    fn is_over_app_strip(&self, x: f32, y: f32) -> bool {
        let (Some(first), Some(last)) = (self.slots.first(), self.slots.last()) else {
            return false;
        };
        let (first, last) = (first.hit_rect, last.hit_rect);
        let halo = if self.presence.target > 0.5 {
            10.0 * self.monitor.scale()
        } else {
            0.0
        };
        let mp = self.surface.middle_pill;
        if self.config.edge.is_vertical() {
            let min_y = first.y - halo;
            let max_y = last.bottom() + halo;
            let in_along = y >= min_y && y <= max_y;
            let in_across = match self.config.edge {
                DockEdge::Left => {
                    x >= mp.x - halo
                        && x <= self
                            .slots
                            .iter()
                            .map(|s| s.rect.right())
                            .fold(mp.right(), f32::max)
                            + halo
                }
                DockEdge::Right => {
                    x <= mp.right() + halo
                        && x >= self.slots.iter().map(|s| s.rect.x).fold(mp.x, f32::min) - halo
                }
                _ => false,
            };
            in_along && in_across
        } else {
            let min_x = first.x - halo;
            let max_x = last.right() + halo;
            let in_along = x >= min_x && x <= max_x;
            let in_across = match self.config.edge {
                DockEdge::Top => {
                    y >= mp.y - halo
                        && y <= self
                            .slots
                            .iter()
                            .map(|s| s.rect.bottom())
                            .fold(mp.bottom(), f32::max)
                            + halo
                }
                DockEdge::Bottom => {
                    y <= mp.bottom() + halo
                        && y >= self.slots.iter().map(|s| s.rect.y).fold(mp.y, f32::min) - halo
                }
                _ => false,
            };
            in_along && in_across
        }
    }

    /// Directly polls the real hardware cursor at 60 fps inside `on_anim_tick` so hover
    /// magnification never stalls on `WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE` windows.
    fn sync_cursor_hover(&mut self) -> bool {
        if self.fullscreen_active || self.menu_open || self.drag.as_ref().is_some_and(|d| d.active)
        {
            return false;
        }
        let Some((cx, cy)) = cursor_pos() else {
            return false;
        };
        // When the cursor is actively over the hover preview popup selecting a window card,
        // keep the dock calm without firing spurious hover switches underneath the popup.
        if self
            .preview
            .as_ref()
            .is_some_and(|p| p.contains_screen_point(cx, cy))
        {
            if self.pointer_in_dock || self.hovered.is_some() || self.presence.target > 0.0 {
                self.pointer_in_dock = false;
                self.pointer_local = None;
                self.hovered = None;
                self.hover_started = None;
                self.presence.set_target(0.0);
                return true;
            }
            return false;
        }
        let wr = self.surface.window_rect;
        let lx = (cx - wr.left) as f32;
        let ly = (cy - wr.top) as f32;

        let in_window = wr.contains(cx, cy);
        let hit = if in_window {
            self.hit_test_local(lx, ly)
        } else {
            None
        };
        let over_apps = in_window && self.is_over_app_strip(lx, ly);

        let mut changed = false;
        if hit.is_some() || over_apps {
            let prev_pt = self.pointer_local;
            let moved =
                prev_pt.is_none_or(|(px, py)| (px - lx).abs() > 0.4 || (py - ly).abs() > 0.4);
            self.pointer_local = Some((lx, ly));
            self.pointer_in_dock = true;
            let want_presence = if over_apps { 1.0 } else { 0.0 };
            if (self.presence.target - want_presence).abs() > 0.01 {
                self.presence.set_target(want_presence);
                changed = true;
            }
            if moved && (over_apps || self.presence.value > 0.001) {
                changed = true;
            }
            if hit != self.hovered {
                self.hovered = hit;
                self.hover_started = hit.map(|_| Instant::now());
                changed = true;
            }
        } else if self.pointer_in_dock || self.hovered.is_some() || self.presence.target > 0.0 {
            self.pointer_in_dock = false;
            self.pointer_local = None;
            self.hovered = None;
            self.hover_started = None;
            self.presence.set_target(0.0);
            changed = true;
        }
        changed
    }

    fn update_hover_preview(&mut self, now: Instant) -> bool {
        let was_vis = self.preview.as_ref().is_some_and(|p| p.is_visible());
        if !self.config.show_hover_previews || self.menu_open || self.drag.is_some() {
            if let Some(ref mut prev) = self.preview {
                prev.hide();
            }
            self.preview_leave_at = None;
            return was_vis;
        }
        if let Some(ref mut prev) = self.preview {
            prev.sync_visible();
        }

        let Some((cx, cy)) = cursor_pos() else {
            return was_vis != self.preview.as_ref().is_some_and(|p| p.is_visible());
        };

        let hovered_running = match (self.hovered, self.hover_started) {
            (Some(HitTarget::Item(idx)), Some(started)) => {
                if let (Some(DockItem::App(app)), Some(slot)) =
                    (self.items.get(idx), self.slots.get(idx))
                    && app.is_running()
                {
                    Some((
                        app.id.clone(),
                        app.windows.clone(),
                        slot.rect.to_screen_rect(
                            self.surface.window_rect.left,
                            self.surface.window_rect.top,
                        ),
                        started,
                    ))
                } else {
                    None
                }
            }
            _ => None,
        };

        if let Some(p) = self.preview.as_ref().filter(|p| p.is_visible()) {
            let (showing_id, anchor_rc, popup_rc, in_popup) = (
                p.showing_app_id().map(str::to_string),
                p.anchor_rect(),
                p.screen_rect(),
                p.contains_screen_point(cx, cy),
            );

            // 1. If the user deliberately rests on a *different* running app icon (not while
            //    actively inside the preview popup), switch cleanly after 320 ms.
            if !in_popup
                && let Some((ref app_id, ref windows, anchor, started)) = hovered_running
                && showing_id.as_deref() != Some(app_id.as_str())
                && now.duration_since(started).as_millis() >= 320
            {
                if let Some(ref mut prev) = self.preview {
                    prev.show(
                        app_id,
                        windows,
                        anchor,
                        self.config.edge,
                        self.monitor.rect,
                        self.monitor.scale(),
                        self.status.light_theme,
                    );
                }
                self.preview_leave_at = None;
                return true;
            }

            // 2. Keep the preview locked open while the cursor is inside the popup halo,
            //    on the anchored icon, crossing the gap bridge, or moving diagonally through
            //    the safe aiming corridor toward any multi-window card.
            let on_same_app = hovered_running
                .as_ref()
                .is_some_and(|(id, _, _, _)| showing_id.as_deref() == Some(id.as_str()));
            let in_corridor =
                point_in_preview_corridor(anchor_rc, popup_rc, self.config.edge, cx, cy);

            if in_popup || on_same_app || in_corridor {
                self.preview_leave_at = None;
            } else {
                // 3. Grace timer (450 ms) before dismissing once cursor genuinely leaves safe zone.
                let left_at = *self.preview_leave_at.get_or_insert(now);
                if now.duration_since(left_at).as_millis() >= 450 {
                    if let Some(ref mut prev) = self.preview {
                        prev.hide();
                    }
                    self.preview_leave_at = None;
                    return true;
                }
            }
        } else {
            self.preview_leave_at = None;
            // Open preview after 300 ms hover over any running app icon.
            if let Some((ref app_id, ref windows, anchor, started)) = hovered_running
                && now.duration_since(started).as_millis() >= 300
                && let Some(ref mut prev) = self.preview
            {
                prev.show(
                    app_id,
                    windows,
                    anchor,
                    self.config.edge,
                    self.monitor.rect,
                    self.monitor.scale(),
                    self.status.light_theme,
                );
                return true;
            }
        }

        was_vis != self.preview.as_ref().is_some_and(|p| p.is_visible())
    }

    fn on_anim_tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;

        let cursor_changed = self.sync_cursor_hover();
        let p_moving = self.presence.step(dt);
        let h_moving = self.hide_spring.step(dt);
        let bouncing = self.bounce.is_some();

        let preview_changed = self.update_hover_preview(now);

        if cursor_changed || p_moving || h_moving || bouncing || preview_changed {
            self.relayout_and_render(h_moving);
        }
    }

    fn on_edge_sensor_tick(&mut self) {
        let Some((cx, cy)) = cursor_pos() else {
            return;
        };

        if !self.config.auto_hide || self.fullscreen_active {
            if self.hide_spring.target != 0.0 {
                self.hide_spring.set_target(0.0);
            }
            return;
        }

        let m = self.monitor.rect;
        let trigger = 4;
        let at_edge = match self.config.edge {
            DockEdge::Bottom => cy >= m.bottom - trigger && cx >= m.left && cx < m.right,
            DockEdge::Top => cy <= m.top + trigger && cx >= m.left && cx < m.right,
            DockEdge::Left => cx <= m.left + trigger && cy >= m.top && cy < m.bottom,
            DockEdge::Right => cx >= m.right - trigger && cy >= m.top && cy < m.bottom,
        };
        let keep_open = self.pointer_in_dock
            || self.menu_open
            || self.drag.is_some()
            || self.preview.as_ref().is_some_and(|p| p.is_visible())
            || self.tray_popup.as_ref().is_some_and(|t| t.is_visible());

        if at_edge || keep_open {
            self.hide_spring.set_target(0.0);
        } else {
            self.hide_spring.set_target(1.0);
        }
    }

    fn dragged_is_pinned(&self) -> Option<bool> {
        let (idx, _) = self.active_drag()?;
        match self.items.get(idx)? {
            DockItem::App(a) => Some(a.pin_index.is_some()),
            _ => None,
        }
    }

    fn pin_index_under(&self, x: f32, y: f32) -> Option<usize> {
        let vert = self.config.edge.is_vertical();
        let cursor_along = if vert { y } else { x };
        self.slots.iter().zip(&self.items).find_map(|(slot, item)| {
            let DockItem::App(a) = item else {
                return None;
            };
            let c = if vert {
                slot.rect.center_y()
            } else {
                slot.rect.center_x()
            };
            let half = (if vert { slot.rect.h } else { slot.rect.w }) * 0.5;
            a.pin_index.filter(|_| (cursor_along - c).abs() < half)
        })
    }

    fn drag_to_pin_under(&mut self, x: f32, y: f32) {
        let Some(target) = self.pin_index_under(x, y) else {
            return;
        };
        let Some(d) = self.drag.as_mut() else {
            return;
        };
        let Some(app) = self.items.iter().find_map(|i| match i {
            DockItem::App(a) if a.id == d.app_id => Some(a),
            _ => None,
        }) else {
            return;
        };
        if app.pin_index == Some(target) {
            return;
        }
        if let Some(id) = move_app_to_pin(&mut self.config.pinned_apps, app, target) {
            d.app_id = id;
            let _ = self.config.save();
            self.refresh_windows();
        }
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: `tme` is a live local with its true `cbSize`, and `self.hwnd` is the dock
            // window that is processing this mouse message.
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking_mouse = true;
        }

        self.pointer_local = Some((x, y));

        if let Some(ref mut d) = self.drag {
            d.cur_x = x;
            d.cur_y = y;
            let dist = ((x - d.start_x).powi(2) + (y - d.start_y).powi(2)).sqrt();
            if dist > 8.0 {
                d.active = true;
                if let Some(ref mut p) = self.preview {
                    p.hide();
                }
            }
            if d.active {
                if self.dragged_is_pinned() == Some(true) {
                    self.drag_to_pin_under(x, y);
                }
                self.relayout_and_render(false);
                return;
            }
        }

        let hit = self.hit_test_local(x, y);
        let over_apps = self.is_over_app_strip(x, y);
        self.pointer_in_dock = hit.is_some() || over_apps;

        if over_apps {
            self.presence.set_target(1.0);
        } else {
            self.presence.set_target(0.0);
        }

        if hit != self.hovered {
            self.hovered = hit;
            self.hover_started = hit.map(|_| Instant::now());
        }

        self.relayout_and_render(false);
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        self.pointer_in_dock = false;
        self.pointer_local = None;
        self.hovered = None;
        self.hover_started = None;
        self.presence.set_target(0.0);
        self.relayout_and_render(false);
    }

    fn on_left_down(&mut self, x: f32, y: f32) {
        if let Some(ref mut p) = self.preview {
            p.hide();
        }
        if let Some(ref mut tp) = self.tray_popup {
            tp.hide();
        }
        if let Some(HitTarget::Item(idx)) = self.hit_test_local(x, y)
            && let Some(DockItem::App(a)) = self.items.get(idx)
            && (a.pin_index.is_some() || a.launch.is_some())
        {
            self.drag = Some(DragState {
                app_id: a.id.clone(),
                start_x: x,
                start_y: y,
                cur_x: x,
                cur_y: y,
                active: false,
            });
            // SAFETY: `self.hwnd` is the dock window that is processing this click, so it belongs
            // to this thread, as `SetCapture` requires.
            unsafe {
                SetCapture(self.hwnd);
            }
        }
    }

    fn on_left_up(&mut self, x: f32, y: f32) -> Option<PendingMenu> {
        if self.dragged_is_pinned() == Some(false) && self.is_over_app_strip(x, y) {
            self.drag_to_pin_under(x, y);
        }
        if let Some(d) = self.drag.take() {
            // SAFETY: `ReleaseCapture` takes no arguments and affects only the mouse capture of
            // this thread.
            unsafe {
                let _ = ReleaseCapture();
            }
            if d.active {
                self.relayout_and_render(false);
                return None;
            }
        }

        let screen_x = self.surface.window_rect.left + x.round() as i32;
        let screen_y = self.surface.window_rect.top + y.round() as i32;

        match self.hit_test_local(x, y) {
            Some(HitTarget::StartButton) => trigger_start_menu(),
            Some(HitTarget::SearchButton) => trigger_search(),
            Some(HitTarget::Volume) | Some(HitTarget::Network) => trigger_quick_settings(),
            Some(HitTarget::Clock) => trigger_notifications_calendar(),
            Some(HitTarget::Settings) => {
                return Some(PendingMenu::Settings {
                    hwnd: self.hwnd,
                    config: self.config.clone(),
                    light_theme: self.status.light_theme,
                });
            }
            Some(HitTarget::TrayIcon(idx)) => {
                if let Some(entry) = self.tray_icons.get(idx) {
                    self.tray_host
                        .click_icon(entry.key, TrayClick::LeftClick, screen_x, screen_y);
                }
            }
            Some(HitTarget::TrayOverflow) => {
                if let Some(ref mut p) = self.preview {
                    p.hide();
                }
                let overflow = self.tray_overflow.clone();
                let anchor_local = self.tray_overflow_btn.unwrap_or(self.surface.middle_pill);
                let anchor_screen = anchor_local
                    .to_screen_rect(self.surface.window_rect.left, self.surface.window_rect.top);
                if let Some(ref mut tp) = self.tray_popup {
                    tp.toggle(
                        overflow,
                        anchor_screen,
                        self.config.edge,
                        self.monitor.rect,
                        self.monitor.scale(),
                        self.status.light_theme,
                    );
                }
                self.relayout_and_render(false);
            }
            Some(HitTarget::Item(idx)) => {
                let item = self.items.get(idx).cloned()?;
                match item {
                    DockItem::App(app) => {
                        match decide_left_click(&app, self.foreground_hwnd) {
                            ClickDecision::Launch(target) => {
                                self.bounce = Some(BounceAnim {
                                    app_id: app.id.clone(),
                                    started: Instant::now(),
                                });
                                launch(&target);
                            }
                            ClickDecision::Focus(h) | ClickDecision::CycleFocus(h) => {
                                focus_window(h);
                            }
                            ClickDecision::Minimize(h) => minimize_window(h),
                            ClickDecision::None => {}
                        }
                        self.refresh_windows();
                        self.relayout_and_render(false);
                    }
                    DockItem::Place(place) => open_place(place),
                    DockItem::Separator => {}
                }
            }
            _ => {}
        }
        None
    }

    fn on_left_double_click(&mut self, x: f32, y: f32) {
        let screen_x = self.surface.window_rect.left + x.round() as i32;
        let screen_y = self.surface.window_rect.top + y.round() as i32;
        if let Some(HitTarget::TrayIcon(idx)) = self.hit_test_local(x, y)
            && let Some(entry) = self.tray_icons.get(idx)
        {
            self.tray_host
                .click_icon(entry.key, TrayClick::DoubleClick, screen_x, screen_y);
        }
    }

    fn on_middle_down(&mut self, x: f32, y: f32) {
        let screen_x = self.surface.window_rect.left + x.round() as i32;
        let screen_y = self.surface.window_rect.top + y.round() as i32;
        match self.hit_test_local(x, y) {
            Some(HitTarget::Item(idx)) => {
                if let Some(DockItem::App(app)) = self.items.get(idx)
                    && let Some(ref target) = app.launch
                {
                    self.bounce = Some(BounceAnim {
                        app_id: app.id.clone(),
                        started: Instant::now(),
                    });
                    launch(target);
                }
            }
            Some(HitTarget::Volume) => {
                toggle_audio_mute();
                self.status = read_system_status(self.config.clock_24h);
                self.relayout_and_render(false);
            }
            Some(HitTarget::TrayIcon(idx)) => {
                if let Some(entry) = self.tray_icons.get(idx) {
                    self.tray_host.click_icon(
                        entry.key,
                        TrayClick::MiddleClick,
                        screen_x,
                        screen_y,
                    );
                }
            }
            _ => {}
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16, x: f32, y: f32) {
        if matches!(self.hit_test_local(x, y), Some(HitTarget::Volume)) {
            let step = if delta > 0 { 5 } else { -5 };
            step_audio_volume(step);
            self.status = read_system_status(self.config.clock_24h);
            self.relayout_and_render(false);
        }
    }

    fn on_right_up(&mut self, x: f32, y: f32) -> Option<PendingMenu> {
        if let Some(ref mut p) = self.preview {
            p.hide();
        }
        if let Some(ref mut tp) = self.tray_popup {
            tp.hide();
        }
        let screen_x = self.surface.window_rect.left + x.round() as i32;
        let screen_y = self.surface.window_rect.top + y.round() as i32;

        match self.hit_test_local(x, y) {
            Some(HitTarget::TrayIcon(idx)) => {
                if let Some(entry) = self.tray_icons.get(idx) {
                    self.tray_host
                        .click_icon(entry.key, TrayClick::RightClick, screen_x, screen_y);
                }
                None
            }
            Some(HitTarget::Item(idx)) => {
                let Some(DockItem::App(app)) = self.items.get(idx).cloned() else {
                    self.menu_open = true;
                    return Some(self.pending_dock_menu(screen_x, screen_y));
                };
                let can_earlier = app.pin_index.is_some_and(|i| i > 0);
                let can_later = app
                    .pin_index
                    .is_some_and(|i| i + 1 < self.config.pinned_apps.len());
                self.menu_open = true;
                Some(PendingMenu::App {
                    hwnd: self.hwnd,
                    app,
                    edge: self.config.edge,
                    can_earlier,
                    can_later,
                    screen_x,
                    screen_y,
                })
            }
            _ => {
                self.menu_open = true;
                Some(self.pending_dock_menu(screen_x, screen_y))
            }
        }
    }

    fn pending_dock_menu(&self, screen_x: i32, screen_y: i32) -> PendingMenu {
        let item = |t: &TrayIconEntry, shown: bool| {
            let tip = t.tip.lines().next().map(str::trim).unwrap_or_default();
            TrayMenuItem {
                id: t.id.clone(),
                label: if tip.is_empty() { &t.id } else { tip }.to_string(),
                shown,
            }
        };
        let shown = self.tray_icons.iter().map(|t| item(t, true));
        let overflow = self.tray_overflow.iter().map(|t| item(t, false));
        PendingMenu::Dock {
            hwnd: self.hwnd,
            config: self.config.clone(),
            tray: shown.chain(overflow).filter(|i| !i.id.is_empty()).collect(),
            screen_x,
            screen_y,
        }
    }

    fn apply_app_menu_action(
        &mut self,
        app: dock_core::model::DockApp,
        action: Option<AppMenuAction>,
    ) {
        self.menu_open = false;
        match action {
            Some(AppMenuAction::OpenOrFocus) => {
                match decide_left_click(&app, self.foreground_hwnd) {
                    ClickDecision::Launch(t) => launch(&t),
                    ClickDecision::Focus(h) | ClickDecision::CycleFocus(h) => focus_window(h),
                    ClickDecision::Minimize(h) => focus_window(h),
                    ClickDecision::None => {}
                }
            }
            Some(AppMenuAction::NewInstance) => {
                if let Some(ref t) = app.launch {
                    launch(t);
                }
            }
            Some(AppMenuAction::TogglePin) => {
                if let Some(pidx) = app.pin_index {
                    if pidx < self.config.pinned_apps.len() {
                        self.config.pinned_apps.remove(pidx);
                        let _ = self.config.save();
                    }
                } else if let Some(entry) = app_to_pinned_entry(&app) {
                    self.config.pinned_apps.push(entry);
                    let _ = self.config.save();
                }
                self.refresh_windows();
                self.relayout_and_render(false);
            }
            Some(AppMenuAction::MoveEarlier) => {
                if let Some(pidx) = app.pin_index
                    && pidx > 0
                    && reorder_pins(&mut self.config.pinned_apps, pidx, pidx - 1)
                {
                    let _ = self.config.save();
                    self.refresh_windows();
                    self.relayout_and_render(false);
                }
            }
            Some(AppMenuAction::MoveLater) => {
                if let Some(pidx) = app.pin_index
                    && reorder_pins(&mut self.config.pinned_apps, pidx, pidx + 1)
                {
                    let _ = self.config.save();
                    self.refresh_windows();
                    self.relayout_and_render(false);
                }
            }
            Some(AppMenuAction::OpenFileLocation) => {
                if let Some(ref exe) = app.exe {
                    open_file_location(&PathBuf::from(exe));
                }
            }
            Some(AppMenuAction::CloseAll) => {
                for w in &app.windows {
                    close_window(w.hwnd);
                }
            }
            None => {}
        }
    }

    fn apply_dock_menu_action(&mut self, action: Option<DockMenuAction>) -> Option<PendingMenu> {
        self.menu_open = false;
        let mut changed = false;
        match action {
            Some(DockMenuAction::SetEdge(e)) => {
                self.config.edge = e;
                changed = true;
            }
            Some(DockMenuAction::SetStyle(s)) => {
                self.config.style = s;
                changed = true;
            }
            Some(DockMenuAction::SetMagnify(m)) => {
                self.config.magnification = m;
                changed = true;
            }
            Some(DockMenuAction::ToggleAutoHide) => {
                self.config.auto_hide = !self.config.auto_hide;
                if !self.config.auto_hide {
                    self.hide_spring.set_target(0.0);
                }
                changed = true;
            }
            Some(DockMenuAction::ToggleReserveSpace) => {
                self.config.reserve_space = !self.config.reserve_space;
                changed = true;
            }
            Some(DockMenuAction::ToggleHideTaskbar) => {
                self.config.hide_windows_taskbar = !self.config.hide_windows_taskbar;
                changed = true;
            }
            Some(DockMenuAction::ToggleHideFullscreen) => {
                self.config.hide_on_fullscreen = !self.config.hide_on_fullscreen;
                changed = true;
            }
            Some(DockMenuAction::ToggleTrayAndClock) => {
                self.config.show_tray_and_clock = !self.config.show_tray_and_clock;
                changed = true;
            }
            Some(DockMenuAction::SetTrayIcon { id, shown }) => {
                let icons = self.tray_host.snapshot();
                let present: Vec<&str> = icons.iter().map(|t| t.id.as_str()).collect();
                self.config.choose_tray_icon(&present, &id, shown);
                self.refresh_tray();
                changed = true;
            }
            Some(DockMenuAction::OpenTaskManager) => open_task_manager(),
            Some(DockMenuAction::OpenSettings) => {
                return Some(PendingMenu::Settings {
                    hwnd: self.hwnd,
                    config: self.config.clone(),
                    light_theme: self.status.light_theme,
                });
            }
            // SAFETY: The call takes only an exit code, and this thread runs the message loop that
            // gets `WM_QUIT`.
            Some(DockMenuAction::QuitAndRestore) => unsafe {
                PostQuitMessage(0);
            },
            None => {}
        }

        if changed {
            let _ = self.config.save();
            self.apply_shell_integrations();
            self.refresh_windows();
            self.relayout_and_render(true);
        }
        None
    }

    fn on_drop_files(&mut self, hdrop: HDROP) {
        // SAFETY: The only caller is the `WM_DROPFILES` handler, and the `HDROP` of that message
        // stays valid until the one `DragFinish` below. `buf` is passed as a slice with its length,
        // which includes the final NUL.
        unsafe {
            let count = DragQueryFileW(hdrop, u32::MAX, None);
            let mut added = false;
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; (len + 1) as usize];
                if DragQueryFileW(hdrop, i, Some(&mut buf)) > 0 {
                    let path = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
                    if let Some(entry) = pinned_entry_from_file(&path)
                        && !self.config.pinned_apps.iter().any(|p| p.id == entry.id)
                    {
                        self.config.pinned_apps.push(entry);
                        added = true;
                    }
                }
            }
            DragFinish(hdrop);
            if added {
                let _ = self.config.save();
                self.refresh_windows();
                self.relayout_and_render(false);
            }
        }
    }

    fn on_taskbar_created(&mut self) {
        self.taskbar.re_enforce();
        self.apply_shell_integrations();
        self.relayout_and_render(true);
    }

    fn on_bin_updated(&mut self) {
        let bin_full = self.bin_poller_full.load(Ordering::Relaxed);
        if bin_full != self.recycle_bin_full {
            self.recycle_bin_full = bin_full;
            self.relayout_and_render(false);
        }
    }

    fn on_settings_changed(&mut self, mut updated: DockConfig) {
        updated.pinned_apps = std::mem::take(&mut self.config.pinned_apps);
        updated.pins_imported = self.config.pins_imported;
        updated.tray_icons = std::mem::take(&mut self.config.tray_icons);
        self.config = updated;
        let _ = self.config.save();
        if !self.config.auto_hide {
            self.hide_spring.set_target(0.0);
        }
        self.status = read_system_status(self.config.clock_24h);
        self.apply_shell_integrations();
        self.refresh_windows();
        self.relayout_and_render(true);
    }

    fn on_reimport_pins(&mut self) {
        self.config.pinned_apps = import_windows_taskbar_pins();
        self.config.pins_imported = true;
        let _ = self.config.save();
        self.icons.clear();
        self.renderer.clear_icon_brushes();
        self.refresh_windows();
        self.relayout_and_render(false);
    }

    fn on_timer(&mut self, id: usize) {
        match id {
            TIMER_ANIM => self.on_anim_tick(),
            TIMER_EDGE_SENSOR => self.on_edge_sensor_tick(),
            TIMER_REFRESH => {
                let changed = self.refresh_windows();
                self.taskbar.re_enforce();
                if changed {
                    self.relayout_and_render(false);
                }
            }
            TIMER_STATUS => {
                let next = read_system_status(self.config.clock_24h);
                let bin_full = self.bin_poller_full.load(Ordering::Relaxed);
                if next != self.status || bin_full != self.recycle_bin_full {
                    self.status = next;
                    self.recycle_bin_full = bin_full;
                    self.relayout_and_render(false);
                }
            }
            _ => {}
        }
    }

    fn on_display_changed(&mut self) {
        if let Some(mon) = primary_monitor() {
            self.monitor = mon;
        }
        self.status = read_system_status(self.config.clock_24h);
        self.apply_shell_integrations();
        self.relayout_and_render(true);
    }
}

fn load_config(
    edge_override: Option<DockEdge>,
    style_override: Option<DockStyle>,
    disable_hide_taskbar: bool,
) -> Result<DockConfig> {
    let mut config = DockConfig::load().map_err(|reason| {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MessageBoxW};
        let message = dock_win::to_wide(&format!(
            "{reason}\n\nYour settings were left unchanged. Repair or rename the file and restart the dock."
        ));
        // SAFETY: `message` is NUL-terminated and outlives the modal call, which returns only after
        // the box closes. The title is a static string.
        unsafe {
            MessageBoxW(None, windows::core::PCWSTR(message.as_ptr()), w!("macOS-dock"), MB_ICONWARNING);
        }
        anyhow::Error::msg(reason)
    })?;
    if let Some(e) = edge_override {
        config.edge = e;
    }
    if let Some(s) = style_override {
        config.style = s;
    }
    if disable_hide_taskbar {
        config.hide_windows_taskbar = false;
    }
    Ok(config)
}

fn slot_rect(
    edge: DockEdge,
    mp: RectF,
    pos: f32,
    sz: f32,
    icon_pad_outer: f32,
    lift_px: f32,
    bounce_px: f32,
) -> RectF {
    match edge {
        DockEdge::Bottom => {
            let y = mp.bottom() - icon_pad_outer - sz - lift_px - bounce_px;
            RectF::new(pos, y, sz, sz)
        }
        DockEdge::Top => {
            // Icons swell and pop DOWNWARD out of the top glass pill!
            let y = mp.y + icon_pad_outer + lift_px + bounce_px;
            RectF::new(pos, y, sz, sz)
        }
        DockEdge::Left => {
            // Icons swell and pop RIGHTWARD out of the left glass pill!
            let x = mp.x + icon_pad_outer + lift_px + bounce_px;
            RectF::new(x, pos, sz, sz)
        }
        DockEdge::Right => {
            // Icons swell and pop LEFTWARD out of the right glass pill!
            let x = mp.right() - icon_pad_outer - sz - lift_px - bounce_px;
            RectF::new(x, pos, sz, sz)
        }
    }
}

fn slot_hit_rect(edge: DockEdge, mp: RectF, rect: RectF, s: f32) -> RectF {
    match edge {
        DockEdge::Bottom => RectF::new(
            rect.x - 3.0 * s,
            rect.y,
            rect.w + 6.0 * s,
            mp.bottom() - rect.y,
        ),
        DockEdge::Top => RectF::new(
            rect.x - 3.0 * s,
            mp.y,
            rect.w + 6.0 * s,
            rect.bottom() - mp.y,
        ),
        DockEdge::Left => RectF::new(
            mp.x,
            rect.y - 3.0 * s,
            rect.right() - mp.x,
            rect.h + 6.0 * s,
        ),
        DockEdge::Right => RectF::new(
            rect.x,
            rect.y - 3.0 * s,
            mp.right() - rect.x,
            rect.h + 6.0 * s,
        ),
    }
}

/// Deferred modal menu / window request executed AFTER dropping the `APP_CELL` borrow
/// so nested Win32 messages during `TrackPopupMenuEx` can never trigger `RefCell` re-entrancy.
enum PendingMenu {
    App {
        hwnd: HWND,
        app: Box<dock_core::model::DockApp>,
        edge: DockEdge,
        can_earlier: bool,
        can_later: bool,
        screen_x: i32,
        screen_y: i32,
    },
    Dock {
        hwnd: HWND,
        config: DockConfig,
        tray: Vec<TrayMenuItem>,
        screen_x: i32,
        screen_y: i32,
    },
    Settings {
        hwnd: HWND,
        config: DockConfig,
        light_theme: bool,
    },
}

fn run_pending_menu(pending: PendingMenu) {
    match pending {
        PendingMenu::App {
            hwnd,
            app,
            edge,
            can_earlier,
            can_later,
            screen_x,
            screen_y,
        } => {
            let action =
                show_app_menu(hwnd, &app, edge, can_earlier, can_later, screen_x, screen_y);
            APP_CELL.with(|cell| {
                if let Ok(mut guard) = cell.try_borrow_mut()
                    && let Some(dock) = guard.as_mut()
                {
                    dock.apply_app_menu_action(*app, action);
                }
            });
        }
        PendingMenu::Dock {
            hwnd,
            config,
            tray,
            screen_x,
            screen_y,
        } => {
            let action = show_dock_menu(hwnd, &config, &tray, screen_x, screen_y);
            let next = APP_CELL.with(|cell| {
                cell.try_borrow_mut()
                    .ok()
                    .and_then(|mut g| g.as_mut().and_then(|d| d.apply_dock_menu_action(action)))
            });
            if let Some(n) = next {
                run_pending_menu(n);
            }
        }
        PendingMenu::Settings {
            hwnd,
            config,
            light_theme,
        } => {
            open_settings_window(hwnd, &config, light_theme);
        }
    }
}

fn create_dock_window() -> Result<HWND> {
    // SAFETY: The class name is static, and `dock_wndproc` has the `WNDPROC` signature and lives as
    // long as the process. `cls` is a live local for the registration, and `hwnd` is the new window
    // of this thread.
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cls = WNDCLASSW {
            style: windows::Win32::UI::WindowsAndMessaging::CS_DBLCLKS,
            lpfnWndProc: Some(dock_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("MacosDockMainWindow"),
            ..Default::default()
        };
        let _ = RegisterClassW(&cls);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            w!("MacosDockMainWindow"),
            w!("macOS Dock"),
            WS_POPUP,
            0,
            0,
            200,
            100,
            None,
            None,
            Some(hinst.into()),
            None,
        )
        .context("CreateWindowExW failed for dock window")?;

        DragAcceptFiles(hwnd, true);
        Ok(hwnd)
    }
}

fn unpack_xy(lparam: LPARAM) -> (f32, f32) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    (x, y)
}

fn with_app<R>(f: impl FnOnce(&mut DockApp) -> R) -> Option<R> {
    APP_CELL.with(|cell| {
        cell.try_borrow_mut()
            .ok()
            .and_then(|mut g| g.as_mut().map(f))
    })
}

fn client_point(hwnd: HWND, lparam: LPARAM) -> POINT {
    let mut pt = POINT {
        x: (lparam.0 & 0xFFFF) as i16 as i32,
        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
    };
    // SAFETY: `pt` is a live local that receives the result, and `hwnd` is the window that is
    // processing this message.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    pt
}

fn is_taskbar_created(msg: u32) -> bool {
    APP_CELL.with(|cell| {
        cell.try_borrow()
            .ok()
            .and_then(|g| {
                g.as_ref().map(|a| {
                    a.taskbar_created_msg != 0
                        && msg == a.taskbar_created_msg
                        && a.started_at.elapsed() >= Duration::from_secs(3)
                })
            })
            .unwrap_or(false)
    })
}

fn hit_test_message(hwnd: HWND, lparam: LPARAM) -> LRESULT {
    let pt = client_point(hwnd, lparam);
    let hit = APP_CELL.with(|cell| {
        cell.try_borrow().ok().and_then(|g| {
            g.as_ref()
                .and_then(|app| app.hit_test_local(pt.x as f32, pt.y as f32))
        })
    });
    if hit.is_some() {
        LRESULT(HTCLIENT as isize)
    } else {
        LRESULT(HTTRANSPARENT as isize)
    }
}

fn on_mouse_message(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    match msg {
        WM_MOUSEMOVE => {
            let (x, y) = unpack_xy(lparam);
            with_app(|app| app.on_mouse_move(x, y));
        }
        WM_MOUSELEAVE => {
            with_app(DockApp::on_mouse_leave);
        }
        WM_LBUTTONDOWN => {
            let (x, y) = unpack_xy(lparam);
            with_app(|app| app.on_left_down(x, y));
        }
        WM_LBUTTONUP => {
            let (x, y) = unpack_xy(lparam);
            let pending = with_app(|app| app.on_left_up(x, y)).flatten();
            if let Some(p) = pending {
                run_pending_menu(p);
            }
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = unpack_xy(lparam);
            with_app(|app| app.on_left_double_click(x, y));
        }
        WM_MBUTTONDOWN => {
            let (x, y) = unpack_xy(lparam);
            with_app(|app| app.on_middle_down(x, y));
        }
        WM_RBUTTONUP => {
            let (x, y) = unpack_xy(lparam);
            let pending = with_app(|app| app.on_right_up(x, y)).flatten();
            if let Some(p) = pending {
                run_pending_menu(p);
            }
        }
        WM_MOUSEWHEEL => {
            let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
            let pt = client_point(hwnd, lparam);
            with_app(|app| app.on_mouse_wheel(delta, pt.x as f32, pt.y as f32));
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

fn on_app_message(msg: u32, wparam: WPARAM) -> Option<LRESULT> {
    match msg {
        WM_DROPFILES => {
            with_app(|app| app.on_drop_files(HDROP(wparam.0 as *mut _)));
        }
        WM_TRAY_UPDATED => {
            with_app(|app| {
                app.refresh_tray();
                app.relayout_and_render(false);
            });
        }
        WM_TRAY_POPUP_ACTION => {
            if let Some(act) = take_pending_tray_action() {
                with_app(|app| {
                    app.tray_host
                        .click_icon(act.key, act.click, act.screen_x, act.screen_y);
                });
            }
        }
        WM_BIN_UPDATED => {
            with_app(DockApp::on_bin_updated);
        }
        WM_SETTINGS_CHANGED => {
            if let Some(updated) = take_updated_config() {
                with_app(|app| app.on_settings_changed(updated));
            }
        }
        WM_SETTINGS_REIMPORT_PINS => {
            with_app(DockApp::on_reimport_pins);
        }
        // SAFETY: The call takes only an exit code, and the message loop that gets `WM_QUIT` runs
        // on the thread of this window procedure.
        WM_SETTINGS_QUIT => unsafe {
            PostQuitMessage(0);
        },
        WM_TIMER => {
            with_app(|app| app.on_timer(wparam.0));
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_APPBAR_NOTIFY => {
            with_app(DockApp::on_display_changed);
        }
        _ => return None,
    }
    Some(LRESULT(0))
}

unsafe extern "system" fn dock_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Check registered TaskbarCreated broadcast (Explorer restarted).
    // Ignore our own initial TrayHost startup broadcast during the first 3 seconds.
    if is_taskbar_created(msg) {
        with_app(DockApp::on_taskbar_created);
        return LRESULT(0);
    }
    if let Some(result) = on_mouse_message(hwnd, msg, wparam, lparam) {
        return result;
    }
    if let Some(result) = on_app_message(msg, wparam) {
        return result;
    }

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_NCHITTEST => hit_test_message(hwnd, lparam),
        WM_QUERYENDSESSION => LRESULT(1),
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                with_app(DockApp::shutdown);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: `hwnd` is the dock window that is processing `WM_CLOSE`, so this is the
            // thread that created it.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: The call takes only an exit code. This thread created the window that is
            // being destroyed, and it runs the message loop that gets `WM_QUIT`.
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
