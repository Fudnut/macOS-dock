//! Main interactive dock window, 4-edge layout & hit-testing, animations, drag-to-reorder,
//! tray interaction, auto-hide, fullscreen detection, and Win32 message loop.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::{
    DockEdge, DockSurfaceLayout, LayoutParams, Rect, RectF, at_dock_edge, compute_surface_layout,
    point_in_preview_corridor,
};
use dock_core::magnify::{
    SlotKind, Spring, launch_bounce_offset, lift_offset, magnified_spans, rest_spans,
};
use dock_core::model::{
    ClickDecision, DockItem, IconSource, LaunchTarget, app_to_pinned_entry, decide_left_click,
    merge_items, move_app_to_pin, reorder_pins,
};
use dock_core::tray_wire::{TrayClick, TrayKey};
use dock_win::actions::{
    close_window, focus_window, launch, minimize_window, open_file_location, open_place,
    open_task_manager, trigger_notifications_calendar, trigger_quick_settings, trigger_search,
    trigger_start_menu,
};
use dock_win::appbar::{AppBarBand, WM_APPBAR_NOTIFY};
use dock_win::icons::{IconCache, is_recycle_bin_full, place_icon_source};
use dock_win::monitors::{MonitorInfo, cursor_pos, primary_monitor};
use dock_win::pins::{import_windows_taskbar_pins, pinned_entry_from_file};
use dock_win::preview::HoverPreview;
use dock_win::sysinfo::{
    SystemStatus, read_system_status, set_start_with_windows, step_audio_volume, toggle_audio_mute,
};
use dock_win::taskbar::TaskbarController;
use dock_win::tray_host::{TrayHost, TrayIconEntry};
use dock_win::windows_enum::{foreground_app_hwnd, is_fullscreen_on_monitor, list_running_windows};
use dock_win::{lparam_point, track_mouse_leave};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CombineRgn, CreateRectRgn, DeleteObject, RGN_OR, ScreenToClient, SetWindowRgn,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, HTCLIENT,
    HTTRANSPARENT, HWND_TOPMOST, IDC_ARROW, LoadCursorW, MA_NOACTIVATE, MSG, PostMessageW,
    PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SW_HIDE, SW_SHOWNOACTIVATE,
    SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetTimer, SetWindowPos, ShowWindow, TranslateMessage,
    WM_CAPTURECHANGED, WM_DESTROY, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_DROPFILES, WM_ENDSESSION,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_NCHITTEST, WM_QUERYENDSESSION, WM_RBUTTONUP, WM_SETTINGCHANGE, WM_TIMER,
    WM_USER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Owned, w};

use crate::gfx::{DockRenderer, FrameDraw};
use crate::menu::{AppMenuAction, DockAction, TrayMenuItem, show_app_menu, show_dock_menu};
use crate::settings_ui::open_settings_window;
use crate::tray_popup::TrayOverflowPopup;

const WM_TRAY_UPDATED: u32 = WM_USER + 0x77;
const WM_BIN_UPDATED: u32 = WM_USER + 0x78;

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

#[derive(Clone, Copy, Default)]
pub struct Controls {
    pub start: Option<RectF>,
    pub search: Option<RectF>,
    pub tray_overflow: Option<RectF>,
    pub volume: Option<RectF>,
    pub network: Option<RectF>,
    pub clock: Option<RectF>,
    pub settings: Option<RectF>,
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
    file_values: FileValues,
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
    controls: Controls,
    slots: Vec<RenderedSlot>,
    tray_rects: Vec<RectF>,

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
    double_click: bool,
    bounce: Option<BounceAnim>,
    menu_open: bool,
    applied_start_with_windows: Option<bool>,
    recycle_bin_full: bool,
    _bin_poller: mpsc::Sender<()>,
    window_shown: bool,
    applied_region_rects: Vec<Rect>,
}

fn spawn_recycle_bin_poller(hwnd: HWND) -> mpsc::Sender<()> {
    let hwnd = hwnd.0 as isize;
    let (sender, receiver) = mpsc::channel();
    let _ = std::thread::Builder::new()
        .name("macos-dock-bin-poller".into())
        .spawn(move || {
            let Ok(_com) = dock_win::initialize_com() else {
                log::warn!("Could not initialize COM for Recycle Bin monitoring");
                return;
            };
            loop {
                let full = WPARAM(usize::from(is_recycle_bin_full()));
                // SAFETY: `hwnd` is the handle value of the dock window. The message goes to the
                // thread that owns it and carries only a number, so no pointer crosses threads. If
                // the window is gone, the post fails.
                unsafe {
                    let _ =
                        PostMessageW(Some(HWND(hwnd as *mut _)), WM_BIN_UPDATED, full, LPARAM(0));
                }
                let stop = receiver.recv_timeout(Duration::from_secs(10));
                if stop != Err(mpsc::RecvTimeoutError::Timeout) {
                    return;
                }
            }
        });
    sender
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
        let mut config = load_config()?;

        let _com = dock_win::initialize_com().context("Initialize shell COM apartment")?;
        if !config.pins_imported && config.pinned_apps.is_empty() {
            config.pinned_apps = import_windows_taskbar_pins();
            config.pins_imported = true;
            let _ = config.save();
        }

        let file_values = FileValues::replace_in(
            &mut config,
            edge_override,
            style_override,
            disable_hide_taskbar,
        );
        let mut app = DockApp::new(config, file_values)?;
        app.refresh_windows();
        app.refresh_tray();
        app.apply_shell_integrations();
        app.relayout_and_render(true);

        for (id, interval_ms) in [
            (TIMER_ANIM, 16),
            (TIMER_REFRESH, 250),
            (TIMER_STATUS, 2000),
            (TIMER_EDGE_SENSOR, 60),
        ] {
            // SAFETY: `app.hwnd` is the live dock window of this thread. No timer has a callback,
            // so Windows only sends `WM_TIMER` messages to it.
            unsafe { SetTimer(Some(app.hwnd), id, interval_ms, None) };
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
        APP_CELL.set(Some(app));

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
        if let Some(mut app) = APP_CELL.take() {
            app.shutdown();
        }
        Ok(())
    }

    fn new(config: DockConfig, file_values: FileValues) -> Result<Self> {
        let monitor = primary_monitor().context("No active display monitor found")?;
        let hwnd = create_dock_window()?;
        // SAFETY: The message name is a static NUL-terminated string, and the call returns a
        // number.
        let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
        let renderer = DockRenderer::new(hwnd)
            .context("Failed to initialize Windows 11 Composition renderer")?;
        let initial_hide = if config.auto_hide { 1.0 } else { 0.0 };

        Ok(DockApp {
            hwnd,
            taskbar_created_msg,
            monitor,
            renderer,
            appbar: AppBarBand::new(hwnd),
            taskbar: TaskbarController::new(DockConfig::config_dir()),
            tray_host: TrayHost::start(Some(hwnd.0 as isize), WM_TRAY_UPDATED),
            preview: HoverPreview::new().ok(),
            tray_popup: TrayOverflowPopup::new().ok(),
            icons: IconCache::default(),
            status: read_system_status(config.clock_24h),
            config,
            file_values,
            items: Vec::new(),
            tray_icons: Vec::new(),
            tray_overflow: Vec::new(),
            tray_gen: 0,
            foreground_hwnd: 0,
            fullscreen_active: false,
            surface: DockSurfaceLayout {
                window_rect: Rect::from_xywh(0, 0, 100, 100),
                reserved_thickness: 72,
                left_pill: None,
                middle_pill: RectF::new(0.0, 0.0, 100.0, 72.0),
                right_pill: None,
            },
            controls: Controls::default(),
            slots: Vec::new(),
            tray_rects: Vec::new(),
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
            double_click: false,
            bounce: None,
            menu_open: false,
            applied_start_with_windows: None,
            recycle_bin_full: false,
            _bin_poller: spawn_recycle_bin_poller(hwnd),
            window_shown: false,
            applied_region_rects: Vec::new(),
        })
    }

    fn shutdown(&mut self) {
        self.hide_popups();
        self.appbar.remove();
        self.taskbar.restore();
        self.tray_host.set_notify_hwnd(None);
    }

    fn hide_popups(&mut self) {
        if let Some(preview) = &mut self.preview {
            preview.hide();
        }
        if let Some(popup) = &self.tray_popup {
            popup.hide();
        }
    }

    fn apply_shell_integrations(&mut self) {
        // 1. Windows 11 Taskbar hiding
        if !self.config.hide_windows_taskbar {
            self.taskbar.restore();
        } else if let Err(e) = self.taskbar.engage() {
            log::warn!("Taskbar hide engage failed: {e}");
        }

        // 2. Refresh monitor geometry after taskbar hide/autohide change
        if let Some(monitor) = primary_monitor() {
            self.monitor = monitor;
        }

        // 3. Reserve edge band with Win32 AppBar when reserve_space is on and not auto-hiding.
        self.appbar.apply(
            self.config.reserve_space && !self.config.auto_hide,
            self.monitor.rect,
            self.config.edge,
            self.surface_for((0.0, 0.0), 0.0).reserved_thickness,
        );

        // Re-enforce taskbar hide right after SHAppBarMessage, because Explorer may re-show Shell_TrayWnd on ABM_SETPOS.
        self.taskbar.re_enforce();

        // 4. Start-with-Windows registry toggle (only write when changed)
        let start = self.config.start_with_windows;
        if self.applied_start_with_windows != Some(start) && set_start_with_windows(start).is_ok() {
            self.applied_start_with_windows = Some(start);
        }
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
        let fs = self.config.hide_on_fullscreen && is_fullscreen_on_monitor(self.monitor.rect);
        let fs_changed = std::mem::replace(&mut self.fullscreen_active, fs) != fs;
        if fs_changed && fs {
            self.hide_popups();
            self.hide_window();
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

    fn side_lengths(&self) -> (f32, f32) {
        let vert = self.config.edge.is_vertical();
        let left = match (self.config.show_start_search, vert) {
            (false, _) => 0.0,
            (true, true) => 82.0,
            (true, false) => 88.0,
        };
        if !self.config.show_tray_and_clock {
            // Even if clock/tray is hidden, keep a compact settings gear button.
            return (left, 36.0);
        }
        let icons = self.tray_icons.len();
        let overflow = !self.tray_overflow.is_empty();
        let cells = if vert { icons.div_ceil(2) } else { icons };
        let chevron = if overflow { 20.0 } else { 0.0 };
        let gap = if icons > 0 || overflow { 10.0 } else { 0.0 };
        // Volume, network, clock/date, settings gear and padding
        let fixed = if vert { 114.0 } else { 180.0 };
        (left, cells as f32 * 24.0 + chevron + gap + fixed)
    }

    fn active_drag(&self) -> Option<(usize, &DragState)> {
        let d = self.drag.as_ref().filter(|d| d.active)?;
        let idx = self
            .items
            .iter()
            .position(|i| matches!(i, DockItem::App(a) if a.id == d.app_id))?;
        Some((idx, d))
    }

    fn dragged_rect(&self) -> Option<(usize, RectF)> {
        let (idx, drag) = self.active_drag()?;
        let RectF { w, h, .. } = self.slots.get(idx)?.rect;
        let rect = RectF::new(drag.cur_x - w * 0.5, drag.cur_y - h * 0.5, w, h);
        Some((idx, rect))
    }

    /// Applies a tight kernel-level Win32 `SetWindowRgn` covering ONLY the visible glass pill(s),
    /// any currently magnified/protruding icons, and the hover caption. Everything outside this
    /// region passes mouse hover, browser tab close (`×`), and window controls (`— ☐ ×`) straight
    /// through to underlying processes with zero occlusion.
    fn update_window_region(&mut self) {
        let width = self.surface.window_rect.width().max(1);
        let height = self.surface.window_rect.height().max(1);
        let mp = self.surface.middle_pill;

        // Include magnified/bouncing slots that protrude outside middle_pill.
        let protruding = self
            .items
            .iter()
            .zip(&self.slots)
            .filter(|(item, _)| !matches!(item, DockItem::Separator))
            .map(|(_, slot)| slot.rect)
            .filter(|r| {
                r.x < mp.x || r.y < mp.y || r.right() > mp.right() || r.bottom() > mp.bottom()
            })
            .reduce(union);

        let rects: Vec<Rect> = [
            (self.surface.left_pill, 3),
            (Some(mp), 3),
            (self.surface.right_pill, 3),
            (protruding, 5),
            (self.dragged_rect().map(|(_, rect)| rect), 5),
            (self.renderer.caption_bounds(), 3),
        ]
        .into_iter()
        .filter_map(|(rect, pad)| {
            let r = rect?;
            let left = (r.x.floor() as i32 - pad).clamp(0, width);
            let top = (r.y.floor() as i32 - pad).clamp(0, height);
            let right = (r.right().ceil() as i32 + pad).clamp(0, width);
            let bottom = (r.bottom().ceil() as i32 + pad).clamp(0, height);
            (right > left && bottom > top).then(|| Rect::new(left, top, right, bottom))
        })
        .collect();

        if rects.is_empty() || rects == self.applied_region_rects {
            return;
        }

        // SAFETY: This function creates each region. `next` is deleted once, when it goes out of
        // scope after `CombineRgn` copied it. `combined` belongs to Windows after `SetWindowRgn`
        // succeeds, and is deleted here only if that call fails.
        unsafe {
            let combined = CreateRectRgn(0, 0, 0, 0);
            if combined.is_invalid() {
                return;
            }
            for r in &rects {
                let next = Owned::new(CreateRectRgn(r.left, r.top, r.right, r.bottom));
                let _ = CombineRgn(Some(combined), Some(combined), Some(*next), RGN_OR);
            }
            // On success, Windows takes ownership of `combined` (must NOT delete it).
            if SetWindowRgn(self.hwnd, Some(combined), false) == 0 {
                let _ = DeleteObject(combined.into());
            } else {
                self.applied_region_rects = rects;
            }
        }
    }

    fn relayout_and_render(&mut self, force_window_move: bool) {
        if self.fullscreen_active || self.hide_spring.value >= 0.99 {
            self.hide_window();
            return;
        }

        let sides = self.side_lengths();
        let icon_size = self.config.icon_size;
        let slot_kinds: Vec<SlotKind> = self.items.iter().map(|i| i.slot_kind()).collect();

        // Compute rest strip geometry FIRST so `rest_start` is 100% invariant while magnifying.
        let max_len = Some(self.max_middle_len(sides));
        let (rest_spans, rest_len) = rest_spans(&slot_kinds, icon_size, max_len);
        let rest_pill = self.surface_for(sides, rest_len).middle_pill;
        let rest_start = self.strip_start(rest_pill, sides, rest_len);

        // Update pointer_along_rest BEFORE computing magnified_spans (zero lag, zero drift!).
        if let Some((x, y)) = self.pointer_local
            && self.pointer_in_dock
        {
            let along = if self.config.edge.is_vertical() { y } else { x };
            self.pointer_along_rest = Some((along - rest_start) / self.monitor.scale());
        }

        let presence = self.presence.value.clamp(0.0, 1.0);
        let (spans, len) = magnified_spans(
            &slot_kinds,
            icon_size,
            self.config.magnification,
            self.pointer_along_rest,
            presence,
            max_len,
        );
        self.apply_surface(self.surface_for(sides, len), force_window_move);

        // Lay out Left, Middle, and Right sub-controls inside the glass pill(s).
        // Center the strip inside the allocated middle span (important when Unified pill is clamped).
        let strip_start = self.strip_start(self.surface.middle_pill, sides, len);
        self.layout_slots(strip_start, &spans, &rest_spans, presence);
        let (left_box, right_box) = self.side_boxes(sides);
        self.controls = Controls::default();
        self.layout_left_buttons(left_box);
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

    fn surface_for(&self, (left_len, right_len): (f32, f32), middle_len: f32) -> DockSurfaceLayout {
        compute_surface_layout(&LayoutParams {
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
            hide_progress: self.hide_spring.value.clamp(0.0, 1.0),
        })
    }

    fn max_middle_len(&self, sides: (f32, f32)) -> f32 {
        let s = self.monitor.scale();
        let monitor = self.monitor.rect;
        let full_len = monitor.width().max(monitor.height()) as f32 / s;
        let pill = self.surface_for(sides, full_len).middle_pill;
        self.middle_span(pill, sides).1 / s
    }

    fn middle_span(&self, pill: RectF, (left, right): (f32, f32)) -> (f32, f32) {
        let (start, len) = axis_span(pill, self.config.edge.is_vertical());
        if self.config.style == DockStyle::Islands {
            return (start, len);
        }
        let s = self.monitor.scale();
        let cut = |side: f32| if side > 0.0 { (side + 14.0) * s } else { 0.0 };
        (start + cut(left), (len - cut(left) - cut(right)).max(40.0))
    }

    fn strip_start(&self, pill: RectF, sides: (f32, f32), strip_len: f32) -> f32 {
        let (start, len) = self.middle_span(pill, sides);
        start + ((len - strip_len * self.monitor.scale()) * 0.5).max(0.0)
    }

    fn apply_surface(&mut self, surface: DockSurfaceLayout, force_window_move: bool) {
        let wr = surface.window_rect;
        let moved = force_window_move || wr != self.surface.window_rect;
        self.surface = surface;
        if moved {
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

    fn side_boxes(&self, (left, right): (f32, f32)) -> (Option<RectF>, Option<RectF>) {
        if self.config.style == DockStyle::Islands {
            return (self.surface.left_pill, self.surface.right_pill);
        }
        let s = self.monitor.scale();
        let mp = self.surface.middle_pill;
        let (left, right) = (left * s, right * s);
        let (left_box, right_box) = if self.config.edge.is_vertical() {
            (
                RectF::new(mp.x, mp.y, mp.w, left),
                RectF::new(mp.x, mp.bottom() - right, mp.w, right),
            )
        } else {
            (
                RectF::new(mp.x, mp.y, left, mp.h),
                RectF::new(mp.right() - right, mp.y, right, mp.h),
            )
        };
        ((left > 0.0).then_some(left_box), Some(right_box))
    }

    fn layout_left_buttons(&mut self, left_box: Option<RectF>) {
        // --- Left section buttons (Start + Search) ---
        let Some(lb) = left_box else {
            return;
        };
        let s = self.monitor.scale();
        let vert = self.config.edge.is_vertical();
        let size = 34.0 * s;
        let button = |offset: f32| {
            let (x, y) = if vert {
                (lb.center_x() - size * 0.5, lb.y + offset)
            } else {
                (lb.x + offset, lb.center_y() - size * 0.5)
            };
            Some(RectF::new(x, y, size, size))
        };
        let first = if vert { 6.0 * s } else { 8.0 * s };
        self.controls.start = button(first);
        self.controls.search = button(first + size + 4.0 * s);
    }

    fn layout_slots(
        &mut self,
        strip_start: f32,
        spans: &[(f32, f32)],
        rest_spans: &[(f32, f32)],
        presence: f32,
    ) {
        let s = self.monitor.scale();
        let edge = self.config.edge;
        let mp = self.surface.middle_pill;
        let elapsed = |b: &BounceAnim| b.started.elapsed().as_secs_f32();
        self.bounce = self.bounce.take().filter(|b| elapsed(b) < 1.05);
        let bounce = self
            .bounce
            .as_ref()
            .map(|b| (b.app_id.as_str(), launch_bounce_offset(elapsed(b)) * s));

        self.slots = spans
            .iter()
            .zip(rest_spans)
            .zip(&self.items)
            .map(|((&(offset, size), &(rest_offset, rest_size)), item)| {
                let bounce = match (item, bounce) {
                    (DockItem::App(app), Some((id, offset))) if app.id == id => offset,
                    _ => 0.0,
                };
                let lift = match (item, self.pointer_along_rest) {
                    (DockItem::Separator, _) | (_, None) => 0.0,
                    (_, Some(pointer)) => {
                        let distance = pointer - (rest_offset + rest_size * 0.5);
                        lift_offset(distance, rest_size, self.config.magnification, presence) * s
                    }
                };
                // 8 px from the outer glass edge leave room for the running dot.
                let inset = 8.0 * s + lift + bounce;
                let rect = slot_rect(edge, mp, strip_start + offset * s, size * s, inset);
                let hit_rect = slot_hit_rect(edge, mp, rect, 3.0 * s);
                RenderedSlot { rect, hit_rect }
            })
            .collect();
    }

    fn layout_right_section(&mut self, right_box: Option<RectF>) {
        // --- Right section: Live System Tray, Volume, Network, Clock & Date, Settings Gear ---
        self.tray_rects.clear();
        let Some(rb) = right_box else {
            return;
        };
        if !self.config.show_tray_and_clock {
            let size = 24.0 * self.monitor.scale();
            let (x, y) = (rb.center_x() - size * 0.5, rb.center_y() - size * 0.5);
            self.controls.settings = Some(RectF::new(x, y, size, size));
        } else if self.config.edge.is_vertical() {
            self.layout_tray_vertical(rb);
        } else {
            self.layout_tray_horizontal(rb);
        }
    }

    fn layout_tray_vertical(&mut self, rb: RectF) {
        let s = self.monitor.scale();
        let cell = 24.0 * s;
        let cx = rb.center_x();
        let icons = self.tray_icons.len();
        let has_overflow = !self.tray_overflow.is_empty();

        let mut y = rb.y + 8.0 * s;
        for i in 0..icons {
            let x = cx + ((i % 2) as f32 - 1.0) * cell;
            let row = y + (i / 2) as f32 * cell;
            self.tray_rects.push(RectF::new(x, row, cell, cell));
        }
        if icons > 0 || has_overflow {
            y += icons.div_ceil(2) as f32 * cell + 2.0 * s;
            if has_overflow {
                self.controls.tray_overflow = Some(RectF::new(cx - 12.0 * s, y, cell, 18.0 * s));
                y += 20.0 * s;
            }
            y += 6.0 * s;
        }
        self.controls.volume = Some(RectF::new(cx - 27.0 * s, y, 26.0 * s, cell));
        self.controls.network = Some(RectF::new(cx + s, y, 26.0 * s, cell));
        y += 28.0 * s;
        self.controls.clock = Some(RectF::new(rb.x + 3.0 * s, y, rb.w - 6.0 * s, 40.0 * s));
        y += 42.0 * s;
        self.controls.settings = Some(RectF::new(cx - 12.0 * s, y, cell, cell));
    }

    fn layout_tray_horizontal(&mut self, rb: RectF) {
        let s = self.monitor.scale();
        let cell = 24.0 * s;
        let cy = rb.center_y();

        let mut x = rb.x + 8.0 * s;
        for _ in &self.tray_icons {
            self.tray_rects
                .push(RectF::new(x, cy - cell * 0.5, cell, cell));
            x += cell;
        }
        if !self.tray_overflow.is_empty() {
            self.controls.tray_overflow = Some(RectF::new(x, cy - 11.0 * s, 18.0 * s, 22.0 * s));
            x += 20.0 * s;
        }
        if !(self.tray_icons.is_empty() && self.tray_overflow.is_empty()) {
            x += 6.0 * s;
        }
        self.controls.volume = Some(RectF::new(x, cy - 14.0 * s, 26.0 * s, 28.0 * s));
        x += 28.0 * s;
        self.controls.network = Some(RectF::new(x, cy - 14.0 * s, cell, 28.0 * s));
        x += 26.0 * s;
        let gear_x = rb.right() - 32.0 * s;
        let clock_w = (gear_x - 4.0 * s - x).max(60.0 * s);
        self.controls.clock = Some(RectF::new(x, cy - 19.0 * s, clock_w, 38.0 * s));
        self.controls.settings = Some(RectF::new(gear_x, cy - 12.0 * s, cell, cell));
    }

    /// Caption of the hovered item, tray icon or button, if no popup covers it.
    fn hover_caption(&self) -> Option<(String, RectF)> {
        let dragging = self.drag.as_ref().is_some_and(|d| d.active);
        if dragging || self.tray_popup.as_ref().is_some_and(|t| t.is_visible()) {
            return None;
        }
        let (text, rect) = match self.hovered? {
            HitTarget::Item(idx) => {
                if self.preview.as_ref().is_some_and(|p| p.is_visible()) {
                    return None;
                }
                let label = self.items.get(idx)?.label().to_string();
                (label, self.slots.get(idx)?.rect)
            }
            HitTarget::TrayIcon(idx) => {
                let tip = self.tray_icons.get(idx)?.tip.lines().next();
                let tip = tip.unwrap_or("Tray App").to_string();
                (tip, *self.tray_rects.get(idx)?)
            }
            HitTarget::TrayOverflow => ("Hidden Tray Icons".into(), self.controls.tray_overflow?),
            HitTarget::StartButton => ("Start".into(), self.controls.start?),
            HitTarget::SearchButton => ("Search".into(), self.controls.search?),
            HitTarget::Volume => (self.volume_label(), self.controls.volume?),
            HitTarget::Network => {
                let online = self.status.online;
                let state = if online { "Connected" } else { "Offline" };
                (format!("Network: {state}"), self.controls.network?)
            }
            HitTarget::Settings => ("Dock Settings".into(), self.controls.settings?),
            HitTarget::Clock | HitTarget::GlassBackground => return None,
        };
        (!text.is_empty()).then_some((text, rect))
    }

    fn volume_label(&self) -> String {
        if self.status.muted {
            "Volume: Muted (scroll to adjust)".into()
        } else {
            format!("Volume: {}% (scroll to adjust)", self.status.volume_percent)
        }
    }

    fn render_frame(&mut self, left_box: Option<RectF>, right_box: Option<RectF>) {
        // Ensure all icon bitmaps are cached before borrowing for render.
        let mut item_keys = Vec::with_capacity(self.items.len());
        for item in &self.items {
            let (key, fallback) = match item {
                DockItem::App(a) => (a.icon.clone(), a.fallback_icon.as_ref()),
                DockItem::Place(p) => (place_icon_source(*p, self.recycle_bin_full), None),
                DockItem::Separator => (IconSource::Window(0), None),
            };
            if !matches!(item, DockItem::Separator) {
                let _ = self.icons.get_or_load(&key, fallback);
            }
            item_keys.push(key);
        }
        let item_bitmaps: Vec<_> = item_keys.iter().map(|key| self.icons.get(key)).collect();
        let tray_rects = self.tray_rects.iter().copied();
        let tray_icons: Vec<_> = tray_rects.zip(&self.tray_icons).collect();
        let hover_caption = self.hover_caption();

        let frame = FrameDraw {
            width: self.surface.window_rect.width().max(1) as f32,
            height: self.surface.window_rect.height().max(1) as f32,
            scale: self.monitor.scale(),
            edge: self.config.edge,
            light_theme: self.status.light_theme,
            corner_radius: self.config.corner_radius,
            shimmer: self.config.shimmer,
            visible: self.hide_spring.value < 0.98,
            left_pill: self.surface.left_pill,
            middle_pill: self.surface.middle_pill,
            right_pill: self.surface.right_pill,
            left_box,
            right_box,
            controls: self.controls,
            slots: &self.slots,
            items: &self.items,
            item_keys: &item_keys,
            item_bitmaps: &item_bitmaps,
            dragged: self.dragged_rect(),
            tray_gen: self.tray_gen,
            tray_icons: &tray_icons,
            status: &self.status,
            hovered: self.hovered,
            hover_caption: hover_caption.as_ref().map(|(t, r)| (t.as_str(), *r)),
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
                let flags = SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
                let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, flags);
            }
            self.window_shown = true;
        }
    }

    fn hit_test_local(&self, x: f32, y: f32) -> Option<HitTarget> {
        let (controls, surface) = (&self.controls, &self.surface);
        let left = [
            (controls.start, HitTarget::StartButton),
            (controls.search, HitTarget::SearchButton),
        ];
        let items = self.items.iter().zip(&self.slots).enumerate();
        let items = items
            .filter(|(_, (item, _))| !matches!(item, DockItem::Separator))
            .map(|(i, (_, slot))| (Some(slot.hit_rect), HitTarget::Item(i)));
        let tray = self.tray_rects.iter().enumerate();
        let tray = tray.map(|(i, rect)| (Some(*rect), HitTarget::TrayIcon(i)));
        let right = [
            (controls.tray_overflow, HitTarget::TrayOverflow),
            (controls.volume, HitTarget::Volume),
            (controls.network, HitTarget::Network),
            (controls.clock, HitTarget::Clock),
            (controls.settings, HitTarget::Settings),
            (Some(surface.middle_pill), HitTarget::GlassBackground),
            (surface.left_pill, HitTarget::GlassBackground),
            (surface.right_pill, HitTarget::GlassBackground),
        ];
        left.into_iter()
            .chain(items)
            .chain(tray)
            .chain(right)
            .find(|(rect, _)| rect.is_some_and(|r| r.contains(x, y)))
            .map(|(_, target)| target)
    }

    fn is_over_app_strip(&self, x: f32, y: f32) -> bool {
        let (Some(first), Some(last)) = (self.slots.first(), self.slots.last()) else {
            return false;
        };
        let halo = if self.presence.target > 0.5 {
            10.0 * self.monitor.scale()
        } else {
            0.0
        };
        let strip = union(first.hit_rect, last.hit_rect);
        let slots = self.slots.iter().map(|slot| slot.rect);
        let band = slots.fold(self.surface.middle_pill, union);
        let vert = self.config.edge.is_vertical();
        let (along, across) = if vert { (y, x) } else { (x, y) };
        let within =
            |(start, len): (f32, f32), pos: f32| (start - halo..=start + len + halo).contains(&pos);
        within(axis_span(strip, vert), along) && within(axis_span(band, !vert), across)
    }

    fn clear_hover(&mut self) -> bool {
        let changed = self.pointer_in_dock || self.hovered.is_some() || self.presence.target > 0.0;
        self.pointer_in_dock = false;
        self.pointer_local = None;
        self.hovered = None;
        self.hover_started = None;
        self.presence.set_target(0.0);
        changed
    }

    fn hover_at(&mut self, x: f32, y: f32) -> bool {
        let hit = self.hit_test_local(x, y);
        let over_apps = self.is_over_app_strip(x, y);
        if hit.is_none() && !over_apps {
            return self.clear_hover();
        }
        let moved = self
            .pointer_local
            .is_none_or(|(px, py)| (px - x).abs() > 0.4 || (py - y).abs() > 0.4);
        self.pointer_local = Some((x, y));
        self.pointer_in_dock = true;
        let mut changed = moved && (over_apps || self.presence.value > 0.001);
        let presence = if over_apps { 1.0 } else { 0.0 };
        if (self.presence.target - presence).abs() > 0.01 {
            self.presence.set_target(presence);
            changed = true;
        }
        if hit != self.hovered {
            self.hovered = hit;
            self.hover_started = hit.map(|_| Instant::now());
            changed = true;
        }
        changed
    }

    /// Directly polls the real hardware cursor at 60 fps inside `on_anim_tick` so hover
    /// magnification never stalls on `WS_EX_NOREDIRECTIONBITMAP | WS_EX_NOACTIVATE` windows.
    fn sync_cursor_hover(&mut self) -> bool {
        let dragging = self.drag.as_ref().is_some_and(|d| d.active);
        if self.fullscreen_active || self.menu_open || dragging {
            return false;
        }
        let Some((cx, cy)) = cursor_pos() else {
            return false;
        };
        // When the cursor is actively over the hover preview popup selecting a window card,
        // keep the dock calm without firing spurious hover switches underneath the popup.
        let preview = self.preview.as_ref();
        let over_preview = preview.is_some_and(|p| p.contains_screen_point(cx, cy));
        let wr = self.surface.window_rect;
        if over_preview || !wr.contains(cx, cy) {
            return self.clear_hover();
        }
        self.hover_at((cx - wr.left) as f32, (cy - wr.top) as f32)
    }

    fn hovered_running(&self) -> Option<(&dock_core::model::DockApp, Rect, Instant)> {
        let (HitTarget::Item(idx), started) = (self.hovered?, self.hover_started?) else {
            return None;
        };
        let DockItem::App(app) = self.items.get(idx)? else {
            return None;
        };
        let wr = self.surface.window_rect;
        let anchor = self.slots.get(idx)?.rect.to_screen_rect(wr.left, wr.top);
        app.is_running().then_some((app, anchor, started))
    }

    fn update_hover_preview(&mut self, now: Instant) -> bool {
        let Some(mut preview) = self.preview.take() else {
            return false;
        };
        let changed = self.update_preview(&mut preview, now);
        self.preview = Some(preview);
        changed
    }

    fn update_preview(&mut self, preview: &mut HoverPreview, now: Instant) -> bool {
        let visible = preview.is_visible();
        if !self.config.show_hover_previews || self.menu_open || self.drag.is_some() {
            preview.hide();
            self.preview_leave_at = None;
            return visible;
        }
        preview.sync_visible();
        let Some((cx, cy)) = cursor_pos() else {
            return false;
        };
        let in_popup = visible && preview.contains_screen_point(cx, cy);
        let target = self.hovered_running();
        let on_same_app = visible
            && target.is_some_and(|(app, ..)| preview.showing_app_id() == Some(app.id.as_str()));

        // 1. Open the preview after 300 ms hover over a running app icon. If the user rests on a
        //    *different* running app icon (not while inside the popup), switch after 320 ms.
        let delay_ms = if visible { 320 } else { 300 };
        if let Some((app, anchor, started)) = target
            && !in_popup
            && !on_same_app
            && now.duration_since(started).as_millis() >= delay_ms
        {
            preview.show(
                &app.id,
                &app.windows,
                anchor,
                self.config.edge,
                self.monitor.rect,
                self.monitor.scale(),
                self.status.light_theme,
            );
            self.preview_leave_at = None;
            return true;
        }

        // 2. Keep the preview locked open while the cursor is inside the popup halo,
        //    on the anchored icon, crossing the gap bridge, or moving diagonally through
        //    the safe aiming corridor toward any multi-window card.
        let (anchor, popup) = (preview.anchor_rect(), preview.screen_rect());
        if !visible
            || in_popup
            || on_same_app
            || point_in_preview_corridor(anchor, popup, self.config.edge, cx, cy)
        {
            self.preview_leave_at = None;
            return false;
        }
        // 3. Grace timer (450 ms) before dismissing once cursor genuinely leaves safe zone.
        let left_at = *self.preview_leave_at.get_or_insert(now);
        let dismiss = now.duration_since(left_at).as_millis() >= 450;
        if dismiss {
            preview.hide();
            self.preview_leave_at = None;
        }
        dismiss
    }

    fn on_anim_tick(&mut self) {
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;

        let cursor_changed = self.sync_cursor_hover();
        let presence_moving = self.presence.step(dt);
        let hide_moving = self.hide_spring.step(dt);
        let preview_changed = self.update_hover_preview(now);
        if cursor_changed
            || presence_moving
            || hide_moving
            || preview_changed
            || self.bounce.is_some()
        {
            self.relayout_and_render(hide_moving);
        }
    }

    fn on_edge_sensor_tick(&mut self) {
        let Some((cx, cy)) = cursor_pos() else {
            return;
        };
        let keep_open = self.pointer_in_dock
            || self.menu_open
            || self.drag.is_some()
            || self.preview.as_ref().is_some_and(|p| p.is_visible())
            || self.tray_popup.as_ref().is_some_and(|t| t.is_visible())
            || at_dock_edge(self.monitor.rect, self.config.edge, cx, cy);
        let hide = self.config.auto_hide && !self.fullscreen_active && !keep_open;
        self.hide_spring.set_target(if hide { 1.0 } else { 0.0 });
    }

    fn dragged_is_pinned(&self) -> Option<bool> {
        let (idx, _) = self.active_drag()?;
        let DockItem::App(app) = self.items.get(idx)? else {
            return None;
        };
        Some(app.pin_index.is_some())
    }

    fn pin_index_under(&self, x: f32, y: f32) -> Option<usize> {
        let vert = self.config.edge.is_vertical();
        let along = if vert { y } else { x };
        self.slots.iter().zip(&self.items).find_map(|(slot, item)| {
            let DockItem::App(app) = item else {
                return None;
            };
            let (start, len) = axis_span(slot.rect, vert);
            app.pin_index
                .filter(|_| (start..start + len).contains(&along))
        })
    }

    fn drag_to_pin_under(&mut self, x: f32, y: f32) {
        let (Some((idx, _)), Some(pin)) = (self.active_drag(), self.pin_index_under(x, y)) else {
            return;
        };
        if let Some(DockItem::App(app)) = self.items.get(idx)
            && app.pin_index != Some(pin)
            && let Some(id) = move_app_to_pin(&mut self.config.pinned_apps, app, pin)
        {
            if let Some(drag) = &mut self.drag {
                drag.app_id = id;
            }
            self.save_config();
            self.refresh_windows();
        }
    }

    fn save_config(&self) {
        if let Err(e) = self.file_values.restored_in(&self.config).save() {
            log::warn!("Could not save the dock settings: {e}");
        }
    }

    fn save_pins(&mut self) {
        self.save_config();
        self.refresh_windows();
        self.relayout_and_render(false);
    }

    fn reload_status(&mut self) {
        self.status = read_system_status(self.config.clock_24h);
        self.relayout_and_render(false);
    }

    fn to_screen(&self, x: f32, y: f32) -> (i32, i32) {
        let wr = self.surface.window_rect;
        (wr.left + x.round() as i32, wr.top + y.round() as i32)
    }

    fn click_tray(&self, idx: usize, click: TrayClick, x: f32, y: f32) {
        if let Some(entry) = self.tray_icons.get(idx) {
            let (x, y) = self.to_screen(x, y);
            self.tray_host.click_icon(entry.key, click, x, y);
        }
    }

    fn launch_with_bounce(&mut self, app_id: String, target: &LaunchTarget) {
        let started = Instant::now();
        self.bounce = Some(BounceAnim { app_id, started });
        launch(target);
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        track_mouse_leave(self.hwnd);
        if let Some(drag) = &mut self.drag {
            (drag.cur_x, drag.cur_y) = (x, y);
            drag.active |= (x - drag.start_x).hypot(y - drag.start_y) > 8.0;
            if drag.active {
                self.pointer_local = Some((x, y));
                if self.dragged_is_pinned() == Some(true) {
                    self.drag_to_pin_under(x, y);
                }
                self.relayout_and_render(false);
                return;
            }
        }
        self.hover_at(x, y);
        self.relayout_and_render(false);
    }

    fn on_mouse_leave(&mut self) {
        self.clear_hover();
        self.relayout_and_render(false);
    }

    fn on_left_down(&mut self, x: f32, y: f32, double_click: bool) {
        self.double_click = double_click;
        self.hide_popups();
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

    fn on_capture_lost(&mut self) {
        if self.drag.take().is_some() {
            self.relayout_and_render(false);
        }
    }

    fn on_left_up(&mut self, x: f32, y: f32) -> Option<PendingMenu> {
        let double_click = std::mem::take(&mut self.double_click);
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

        match self.hit_test_local(x, y)? {
            HitTarget::StartButton => trigger_start_menu(),
            HitTarget::SearchButton => trigger_search(),
            HitTarget::Volume | HitTarget::Network => trigger_quick_settings(),
            HitTarget::Clock => trigger_notifications_calendar(),
            HitTarget::Settings => return Some(PendingMenu::Settings),
            HitTarget::TrayIcon(idx) => {
                let click = if double_click {
                    TrayClick::DoubleClick
                } else {
                    TrayClick::LeftClick
                };
                self.click_tray(idx, click, x, y);
            }
            HitTarget::TrayOverflow => self.toggle_tray_popup(),
            HitTarget::Item(idx) => match self.items.get(idx)?.clone() {
                DockItem::App(app) => self.left_click_app(&app),
                DockItem::Place(place) => open_place(place),
                DockItem::Separator => {}
            },
            HitTarget::GlassBackground => {}
        }
        None
    }

    fn toggle_tray_popup(&mut self) {
        if let (Some(popup), Some(button)) = (&self.tray_popup, self.controls.tray_overflow) {
            let wr = self.surface.window_rect;
            let toggled = popup.toggle(
                self.tray_overflow.clone(),
                button.to_screen_rect(wr.left, wr.top),
                self.config.edge,
                self.monitor.rect,
                self.monitor.scale(),
                self.status.light_theme,
            );
            if let Err(e) = toggled {
                log::warn!("Could not show the tray popup: {e}");
            }
        }
        self.relayout_and_render(false);
    }

    fn left_click_app(&mut self, app: &dock_core::model::DockApp) {
        match decide_left_click(app, self.foreground_hwnd) {
            ClickDecision::Launch(target) => self.launch_with_bounce(app.id.clone(), &target),
            ClickDecision::Focus(h) => focus_window(h),
            ClickDecision::Minimize(h) => minimize_window(h),
            ClickDecision::None => {}
        }
        self.refresh_windows();
        self.relayout_and_render(false);
    }

    fn on_middle_down(&mut self, x: f32, y: f32) {
        match self.hit_test_local(x, y) {
            Some(HitTarget::Item(idx)) => {
                if let Some(DockItem::App(app)) = self.items.get(idx)
                    && let Some(target) = app.launch.clone()
                {
                    self.launch_with_bounce(app.id.clone(), &target);
                }
            }
            Some(HitTarget::Volume) => {
                toggle_audio_mute();
                self.reload_status();
            }
            Some(HitTarget::TrayIcon(idx)) => self.click_tray(idx, TrayClick::MiddleClick, x, y),
            _ => {}
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16, x: f32, y: f32) {
        if self.hit_test_local(x, y) == Some(HitTarget::Volume) {
            step_audio_volume(if delta > 0 { 5 } else { -5 });
            self.reload_status();
        }
    }

    fn on_right_up(&mut self, x: f32, y: f32) -> Option<PendingMenu> {
        self.hide_popups();
        let target = self.hit_test_local(x, y);
        if let Some(HitTarget::TrayIcon(idx)) = target {
            self.click_tray(idx, TrayClick::RightClick, x, y);
            return None;
        }
        self.menu_open = true;
        let at = self.to_screen(x, y);
        if let Some(HitTarget::Item(idx)) = target
            && let Some(DockItem::App(app)) = self.items.get(idx)
        {
            return Some(PendingMenu::App {
                app: app.clone(),
                edge: self.config.edge,
                pins: self.config.pinned_apps.len(),
                at,
            });
        }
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
        Some(PendingMenu::Dock {
            config: self.config.clone(),
            tray: shown.chain(overflow).filter(|i| !i.id.is_empty()).collect(),
            at,
        })
    }

    fn apply_app_menu_action(&mut self, app: &dock_core::model::DockApp, action: AppMenuAction) {
        match action {
            AppMenuAction::OpenOrFocus => match decide_left_click(app, self.foreground_hwnd) {
                ClickDecision::Launch(target) => launch(&target),
                ClickDecision::Focus(h) | ClickDecision::Minimize(h) => focus_window(h),
                ClickDecision::None => {}
            },
            AppMenuAction::NewInstance => {
                if let Some(target) = &app.launch {
                    launch(target);
                }
            }
            AppMenuAction::TogglePin => {
                let pins = &mut self.config.pinned_apps;
                match app.pin_index {
                    Some(pin) if pin < pins.len() => drop(pins.remove(pin)),
                    Some(_) => {}
                    None => pins.extend(app_to_pinned_entry(app)),
                }
                self.save_pins();
            }
            AppMenuAction::MoveTo(to) => {
                if let Some(from) = app.pin_index
                    && reorder_pins(&mut self.config.pinned_apps, from, to)
                {
                    self.save_pins();
                }
            }
            AppMenuAction::OpenFileLocation => {
                if let Some(exe) = &app.exe {
                    open_file_location(Path::new(exe));
                }
            }
            AppMenuAction::CloseAll => {
                for window in &app.windows {
                    close_window(window.hwnd);
                }
            }
        }
    }

    fn apply(&mut self, action: DockAction) {
        match action {
            DockAction::SetEdge(edge) => {
                self.config.edge = edge;
                self.file_values.edge = None;
            }
            DockAction::SetStyle(style) => {
                self.config.style = style;
                self.file_values.style = None;
            }
            DockAction::SetMagnify(strength) => self.config.magnification = strength,
            DockAction::SetFlag(field, on) => {
                let hide_taskbar = self.config.hide_windows_taskbar;
                *field(&mut self.config) = on;
                if self.config.hide_windows_taskbar != hide_taskbar {
                    self.file_values.hide_windows_taskbar = None;
                }
            }
            DockAction::SetSize(field, size) => *field(&mut self.config) = size,
            DockAction::SetTrayIcon { id, shown } => {
                let icons = self.tray_host.snapshot();
                let present: Vec<&str> = icons.iter().map(|t| t.id.as_str()).collect();
                self.config.choose_tray_icon(&present, &id, shown);
                self.refresh_tray();
            }
            DockAction::ReimportPins => {
                self.config.pinned_apps = import_windows_taskbar_pins();
                self.config.pins_imported = true;
                self.icons.clear();
                self.renderer.clear_icon_brushes();
            }
            DockAction::OpenTaskManager | DockAction::OpenSettings | DockAction::Quit => return,
        }
        self.save_config();
        self.refresh_windows();
        self.on_display_changed();
    }

    fn on_drop_files(&mut self, hdrop: HDROP) {
        let mut paths = Vec::new();
        // SAFETY: The only caller is the `WM_DROPFILES` handler, and the `HDROP` of that message
        // stays valid until the one `DragFinish` below. `buf` is passed as a slice with its length,
        // which includes the final NUL.
        unsafe {
            for i in 0..DragQueryFileW(hdrop, u32::MAX, None) {
                let mut buf = vec![0u16; DragQueryFileW(hdrop, i, None) as usize + 1];
                let len = DragQueryFileW(hdrop, i, Some(&mut buf)) as usize;
                paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..len])));
            }
            DragFinish(hdrop);
        }
        let pins = &mut self.config.pinned_apps;
        let before = pins.len();
        for entry in paths.iter().filter_map(|path| pinned_entry_from_file(path)) {
            if !pins.iter().any(|p| p.id == entry.id) {
                pins.push(entry);
            }
        }
        if pins.len() > before {
            self.save_pins();
        }
    }

    fn on_taskbar_created(&mut self) {
        self.appbar.remove();
        self.apply_shell_integrations();
        self.relayout_and_render(true);
    }

    fn on_bin_updated(&mut self, full: bool) {
        if std::mem::replace(&mut self.recycle_bin_full, full) != full {
            self.relayout_and_render(false);
        }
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
                if next != self.status {
                    self.status = next;
                    self.relayout_and_render(false);
                }
            }
            _ => {}
        }
    }

    fn on_display_changed(&mut self) {
        self.status = read_system_status(self.config.clock_24h);
        self.apply_shell_integrations();
        self.relayout_and_render(true);
    }
}

struct FileValues {
    edge: Option<DockEdge>,
    style: Option<DockStyle>,
    hide_windows_taskbar: Option<bool>,
}

impl FileValues {
    fn replace_in(
        config: &mut DockConfig,
        edge: Option<DockEdge>,
        style: Option<DockStyle>,
        show_taskbar: bool,
    ) -> Self {
        use std::mem::replace;
        Self {
            edge: edge.map(|edge| replace(&mut config.edge, edge)),
            style: style.map(|style| replace(&mut config.style, style)),
            hide_windows_taskbar: show_taskbar
                .then(|| replace(&mut config.hide_windows_taskbar, false)),
        }
    }

    fn restored_in(&self, config: &DockConfig) -> DockConfig {
        DockConfig {
            edge: self.edge.unwrap_or(config.edge),
            style: self.style.unwrap_or(config.style),
            hide_windows_taskbar: self
                .hide_windows_taskbar
                .unwrap_or(config.hide_windows_taskbar),
            ..config.clone()
        }
    }
}

#[test]
fn command_line_options_do_not_change_the_saved_settings() {
    let file = DockConfig {
        edge: DockEdge::Left,
        ..Default::default()
    };
    let mut config = file.clone();
    let (edge, style) = (Some(DockEdge::Top), Some(DockStyle::Islands));
    let file_values = FileValues::replace_in(&mut config, edge, style, true);
    assert!(config.edge == DockEdge::Top && !config.hide_windows_taskbar);
    assert!(file_values.restored_in(&config) == file);
}

fn load_config() -> Result<DockConfig> {
    DockConfig::load().map_err(|reason| {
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
    })
}

fn axis_span(rect: RectF, vertical: bool) -> (f32, f32) {
    if vertical {
        (rect.y, rect.h)
    } else {
        (rect.x, rect.w)
    }
}

fn union(a: RectF, b: RectF) -> RectF {
    let (x, y) = (a.x.min(b.x), a.y.min(b.y));
    let (right, bottom) = (a.right().max(b.right()), a.bottom().max(b.bottom()));
    RectF::new(x, y, right - x, bottom - y)
}

/// Icons swell and pop out of the glass pill, away from the screen edge.
fn slot_rect(edge: DockEdge, pill: RectF, pos: f32, size: f32, inset: f32) -> RectF {
    let (x, y) = match edge {
        DockEdge::Bottom => (pos, pill.bottom() - inset - size),
        DockEdge::Top => (pos, pill.y + inset),
        DockEdge::Left => (pill.x + inset, pos),
        DockEdge::Right => (pill.right() - inset - size, pos),
    };
    RectF::new(x, y, size, size)
}

/// Covers both the icon and the band back to the glass edge.
fn slot_hit_rect(edge: DockEdge, pill: RectF, icon: RectF, margin: f32) -> RectF {
    let RectF { x, y, w, h } = icon;
    let (wide, high) = (w + 2.0 * margin, h + 2.0 * margin);
    match edge {
        DockEdge::Bottom => RectF::new(x - margin, y, wide, pill.bottom() - y),
        DockEdge::Top => RectF::new(x - margin, pill.y, wide, icon.bottom() - pill.y),
        DockEdge::Left => RectF::new(pill.x, y - margin, icon.right() - pill.x, high),
        DockEdge::Right => RectF::new(x, y - margin, pill.right() - x, high),
    }
}

/// Deferred modal menu / window request executed AFTER dropping the `APP_CELL` borrow
/// so nested Win32 messages during `TrackPopupMenuEx` can never trigger `RefCell` re-entrancy.
enum PendingMenu {
    App {
        app: Box<dock_core::model::DockApp>,
        edge: DockEdge,
        pins: usize,
        at: (i32, i32),
    },
    Dock {
        config: DockConfig,
        tray: Vec<TrayMenuItem>,
        at: (i32, i32),
    },
    Settings,
}

fn run_pending_menu(hwnd: HWND, pending: PendingMenu) {
    match pending {
        PendingMenu::App {
            app,
            edge,
            pins,
            at,
        } => {
            let action = show_app_menu(hwnd, &app, edge, pins, at);
            with_app(|dock| {
                dock.menu_open = false;
                if let Some(action) = action {
                    dock.apply_app_menu_action(&app, action);
                }
            });
        }
        PendingMenu::Dock { config, tray, at } => {
            let action = show_dock_menu(hwnd, config, tray, at);
            with_app(|dock| dock.menu_open = false);
            if let Some(action) = action {
                apply_dock_action(action);
            }
        }
        PendingMenu::Settings => apply_dock_action(DockAction::OpenSettings),
    }
}

pub fn apply_dock_action(action: DockAction) {
    match action {
        DockAction::OpenTaskManager => open_task_manager(),
        DockAction::OpenSettings => {
            let state = with_app(|app| (app.config.clone(), app.status.light_theme));
            if let Some((config, light_theme)) = state {
                open_settings_window(config, light_theme);
            }
        }
        // SAFETY: The call takes only an exit code, and this thread runs the message loop that
        // gets `WM_QUIT`.
        DockAction::Quit => unsafe { PostQuitMessage(0) },
        action => {
            with_app(|app| app.apply(action));
        }
    }
}

pub fn click_tray_icon(key: TrayKey, click: TrayClick, x: i32, y: i32) {
    with_app(|app| app.tray_host.click_icon(key, click, x, y));
}

fn create_dock_window() -> Result<HWND> {
    // SAFETY: The class name is static, and `dock_wndproc` has the `WNDPROC` signature and lives as
    // long as the process. `cls` is a live local for the registration, and `hwnd` is the new window
    // of this thread.
    unsafe {
        let hinst = GetModuleHandleW(None)?;
        let cls = WNDCLASSW {
            style: CS_DBLCLKS,
            lpfnWndProc: Some(dock_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: w!("MacosDockMainWindow"),
            ..Default::default()
        };
        let _ = RegisterClassW(&cls);

        let hwnd = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
            cls.lpszClassName,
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

fn with_app<R>(f: impl FnOnce(&mut DockApp) -> R) -> Option<R> {
    APP_CELL.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

fn client_point(hwnd: HWND, lparam: LPARAM) -> (f32, f32) {
    let (x, y) = lparam_point(lparam);
    let mut pt = POINT { x, y };
    // SAFETY: `pt` is a live local that receives the result, and `hwnd` is the window that is
    // processing this message.
    unsafe {
        let _ = ScreenToClient(hwnd, &mut pt);
    }
    (pt.x as f32, pt.y as f32)
}

unsafe extern "system" fn dock_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Check registered TaskbarCreated broadcast (Explorer restarted).
    // Ignore our own initial TrayHost startup broadcast during the first 3 seconds.
    let taskbar_created = with_app(|app| {
        let created =
            msg == app.taskbar_created_msg && app.started_at.elapsed() >= Duration::from_secs(3);
        if created {
            app.on_taskbar_created();
        }
        created
    });
    if taskbar_created == Some(true) {
        return LRESULT(0);
    }

    let (x, y) = lparam_point(lparam);
    let (x, y) = (x as f32, y as f32);
    match msg {
        WM_MOUSEMOVE => {
            with_app(|app| app.on_mouse_move(x, y));
        }
        WM_MOUSELEAVE => {
            with_app(DockApp::on_mouse_leave);
        }
        WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
            with_app(|app| app.on_left_down(x, y, msg == WM_LBUTTONDBLCLK));
        }
        WM_LBUTTONUP | WM_RBUTTONUP => {
            let pending = with_app(|app| {
                if msg == WM_LBUTTONUP {
                    app.on_left_up(x, y)
                } else {
                    app.on_right_up(x, y)
                }
            });
            if let Some(pending) = pending.flatten() {
                run_pending_menu(hwnd, pending);
            }
        }
        WM_MBUTTONDOWN => {
            with_app(|app| app.on_middle_down(x, y));
        }
        WM_CAPTURECHANGED => {
            with_app(DockApp::on_capture_lost);
        }
        WM_MOUSEWHEEL => {
            let delta = (wparam.0 >> 16) as i16;
            let (x, y) = client_point(hwnd, lparam);
            with_app(|app| app.on_mouse_wheel(delta, x, y));
        }
        WM_DROPFILES => {
            with_app(|app| app.on_drop_files(HDROP(wparam.0 as *mut _)));
        }
        WM_TRAY_UPDATED => {
            with_app(|app| {
                app.refresh_tray();
                app.relayout_and_render(false);
            });
        }
        WM_BIN_UPDATED => {
            with_app(|app| app.on_bin_updated(wparam.0 != 0));
        }
        WM_TIMER => {
            with_app(|app| app.on_timer(wparam.0));
        }
        WM_DISPLAYCHANGE | WM_DPICHANGED | WM_SETTINGCHANGE | WM_APPBAR_NOTIFY => {
            with_app(DockApp::on_display_changed);
        }
        WM_ENDSESSION if wparam.0 != 0 => {
            with_app(DockApp::shutdown);
        }
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_NCHITTEST => {
            let (x, y) = client_point(hwnd, lparam);
            let hit = with_app(|app| app.hit_test_local(x, y)).flatten();
            return LRESULT(hit.map_or(HTTRANSPARENT as isize, |_| HTCLIENT as isize));
        }
        WM_QUERYENDSESSION => return LRESULT(1),
        // SAFETY: The call takes only an exit code. This thread created the window that is being
        // destroyed, and it runs the message loop that gets `WM_QUIT`.
        WM_DESTROY => unsafe { PostQuitMessage(0) },
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}
