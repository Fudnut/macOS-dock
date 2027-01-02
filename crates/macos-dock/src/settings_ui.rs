//! Native Windows 11 Settings window with DPI-aware layout, crisp non-truncated labels,
//! clean themed trackbars, and instant live updates to the running dock.

use std::cell::RefCell;

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_win::monitors::{MonitorInfo, primary_monitor};
use dock_win::to_wide;
use windows::Win32::Foundation::{COLORREF, HMODULE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    CreateFontW, CreateSolidBrush, DeleteObject, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HFONT, HGDIOBJ,
    OPAQUE, SetBkColor, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TBM_SETPOS, TBM_SETRANGE,
    TBS_HORZ, TBS_NOTICKS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_GROUPBOX,
    BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, DestroyWindow, GetDlgItem, HMENU, IDC_ARROW,
    IsWindow, LoadCursorW, PostMessageW, RegisterClassW, SW_SHOW, SendMessageW, SetWindowTextW,
    ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_CLOSE, WM_COMMAND, WM_CTLCOLORBTN,
    WM_CTLCOLORDLG, WM_CTLCOLORSTATIC, WM_DESTROY, WM_HSCROLL, WM_SETFONT, WNDCLASSW, WS_CAPTION,
    WS_CHILD, WS_GROUP, WS_OVERLAPPED, WS_SYSMENU, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::{BOOL, PCWSTR, w};

const TBM_GETPOS: u32 = 0x0400; // WM_USER

/// Messages posted back to the main dock window when settings change.
pub const WM_SETTINGS_CHANGED: u32 = 0x8000 + 101;
pub const WM_SETTINGS_REIMPORT_PINS: u32 = 0x8000 + 102;
pub const WM_SETTINGS_QUIT: u32 = 0x8000 + 103;

const BG_COLOR: COLORREF = COLORREF(0x00F4F4F4);
const TEXT_COLOR: COLORREF = COLORREF(0x001A1A1A);

const ID_EDGE_TOP: usize = 101;
const ID_EDGE_BOTTOM: usize = 102;
const ID_EDGE_LEFT: usize = 103;
const ID_EDGE_RIGHT: usize = 104;

const ID_STYLE_UNIFIED: usize = 110;
const ID_STYLE_ISLANDS: usize = 111;

const ID_MAG_OFF: usize = 120;
const ID_MAG_SUBTLE: usize = 121;
const ID_MAG_FULL: usize = 122;

const ID_SLIDER_ICON: usize = 130;
const ID_SLIDER_GAP: usize = 131;
const ID_SLIDER_RADIUS: usize = 132;
const ID_LBL_ICON: usize = 135;
const ID_LBL_GAP: usize = 136;
const ID_LBL_RADIUS: usize = 137;

const ID_CHK_HIDE_TASKBAR: usize = 140;
const ID_CHK_RESERVE: usize = 141;
const ID_CHK_AUTOHIDE: usize = 142;
const ID_CHK_FULLSCREEN: usize = 143;
const ID_CHK_START_SEARCH: usize = 144;
const ID_CHK_TRAY_CLOCK: usize = 145;
const ID_CHK_PLACES: usize = 146;
const ID_CHK_PREVIEWS: usize = 147;
const ID_CHK_CLOCK_24H: usize = 148;
const ID_CHK_SHIMMER: usize = 149;
const ID_CHK_STARTUP: usize = 150;

const ID_BTN_REIMPORT: usize = 160;
const ID_BTN_QUIT: usize = 161;

struct SettingsWindowState {
    dock_hwnd: HWND,
    hwnd: Option<HWND>,
    config: DockConfig,
    font: HFONT,
    bold_font: HFONT,
    bg_brush: HBRUSH,
    lbl_icon: HWND,
    lbl_gap: HWND,
    lbl_radius: HWND,
    slider_icon: HWND,
    slider_gap: HWND,
    slider_radius: HWND,
}

thread_local! {
    static SETTINGS_STATE: RefCell<Option<SettingsWindowState>> = const { RefCell::new(None) };
    // Brush initialized BEFORE CreateWindowExW so initial WM_CTLCOLORSTATIC/BTN calls never return NULL (black)!
    static ACTIVE_BG_BRUSH: RefCell<Option<HBRUSH>> = const { RefCell::new(None) };
}

pub fn take_updated_config() -> Option<DockConfig> {
    SETTINGS_STATE.with(|s| s.borrow().as_ref().map(|st| st.config.clone()))
}

fn is_checked(parent: HWND, id: usize) -> bool {
    // SAFETY: `ctrl` is the checkbox that `GetDlgItem` just found in `parent`. `BM_GETCHECK` has
    // zero parameters and returns the state as a value.
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(parent), id as i32) else {
            return false;
        };
        SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
    }
}

fn set_checked(ctrl: HWND, on: bool) {
    // SAFETY: `BM_SETCHECK` takes the state as a number and no pointer. If `ctrl` is null because
    // its creation failed, the send fails.
    unsafe {
        let _ = SendMessageW(
            ctrl,
            BM_SETCHECK,
            Some(WPARAM(if on { 1 } else { 0 })),
            Some(LPARAM(0)),
        );
    }
}

unsafe fn set_ctrl_font(ctrl: HWND, font: HFONT) {
    // SAFETY: `WM_SETFONT` takes the font handle as a number. The fonts of the caller stay alive
    // until the settings window gets `WM_DESTROY`, and a null font selects the system font.
    unsafe {
        let _ = SendMessageW(
            ctrl,
            WM_SETFONT,
            Some(WPARAM(font.0 as usize)),
            Some(LPARAM(1)),
        );
    }
}

fn current_bg_brush() -> LRESULT {
    ACTIVE_BG_BRUSH.with(|b| {
        b.try_borrow()
            .ok()
            .and_then(|g| g.map(|h| LRESULT(h.0 as isize)))
            .unwrap_or(LRESULT(0))
    })
}

fn slider_pos(slider: HWND) -> f32 {
    // SAFETY: `TBM_GETPOS` has zero parameters and returns the position as a value. `slider` is a
    // child of the settings window, or null, and then the send fails.
    unsafe { SendMessageW(slider, TBM_GETPOS, Some(WPARAM(0)), Some(LPARAM(0))).0 as f32 }
}

fn post_to_dock(dock: HWND, msg: u32) {
    // SAFETY: The custom messages have zero parameters, so no pointer goes to the dock window.
    // Windows checks `dock`.
    unsafe {
        let _ = PostMessageW(Some(dock), msg, WPARAM(0), LPARAM(0));
    }
}

fn on_command(hwnd: HWND, wparam: WPARAM) {
    let id = wparam.0 & 0xFFFF;
    let notify_hwnd = SETTINGS_STATE.with(|s| {
        let Ok(mut guard) = s.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let mut changed = true;
        match id {
            ID_EDGE_TOP => st.config.edge = DockEdge::Top,
            ID_EDGE_BOTTOM => st.config.edge = DockEdge::Bottom,
            ID_EDGE_LEFT => st.config.edge = DockEdge::Left,
            ID_EDGE_RIGHT => st.config.edge = DockEdge::Right,
            ID_STYLE_UNIFIED => st.config.style = DockStyle::Unified,
            ID_STYLE_ISLANDS => st.config.style = DockStyle::Islands,
            ID_MAG_OFF => st.config.magnification = MagnifyStrength::Off,
            ID_MAG_SUBTLE => st.config.magnification = MagnifyStrength::Subtle,
            ID_MAG_FULL => st.config.magnification = MagnifyStrength::Full,
            ID_CHK_HIDE_TASKBAR => st.config.hide_windows_taskbar = is_checked(hwnd, id),
            ID_CHK_RESERVE => st.config.reserve_space = is_checked(hwnd, id),
            ID_CHK_AUTOHIDE => st.config.auto_hide = is_checked(hwnd, id),
            ID_CHK_FULLSCREEN => st.config.hide_on_fullscreen = is_checked(hwnd, id),
            ID_CHK_START_SEARCH => st.config.show_start_search = is_checked(hwnd, id),
            ID_CHK_TRAY_CLOCK => st.config.show_tray_and_clock = is_checked(hwnd, id),
            ID_CHK_PLACES => st.config.show_places = is_checked(hwnd, id),
            ID_CHK_PREVIEWS => st.config.show_hover_previews = is_checked(hwnd, id),
            ID_CHK_CLOCK_24H => st.config.clock_24h = is_checked(hwnd, id),
            ID_CHK_SHIMMER => st.config.shimmer = is_checked(hwnd, id),
            ID_CHK_STARTUP => st.config.start_with_windows = is_checked(hwnd, id),
            ID_BTN_REIMPORT => {
                changed = false;
                post_to_dock(st.dock_hwnd, WM_SETTINGS_REIMPORT_PINS);
            }
            ID_BTN_QUIT => {
                changed = false;
                post_to_dock(st.dock_hwnd, WM_SETTINGS_QUIT);
            }
            _ => changed = false,
        }
        changed.then_some(st.dock_hwnd)
    });
    if let Some(dock) = notify_hwnd {
        post_to_dock(dock, WM_SETTINGS_CHANGED);
    }
}

fn on_slider_scroll() {
    let dock = SETTINGS_STATE.with(|s| {
        let Ok(mut guard) = s.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let icon = slider_pos(st.slider_icon);
        let gap = slider_pos(st.slider_gap);
        let rad = slider_pos(st.slider_radius);
        st.config.icon_size = icon.clamp(32.0, 72.0);
        st.config.edge_gap = gap.clamp(0.0, 16.0);
        st.config.corner_radius = rad.clamp(8.0, 28.0);
        let t1 = to_wide(&format!("Icon Size: {} px", st.config.icon_size as i32));
        let t2 = to_wide(&format!("Edge Gap: {} px", st.config.edge_gap as i32));
        let t3 = to_wide(&format!(
            "Corner Radius: {} px",
            st.config.corner_radius as i32
        ));
        // SAFETY: `t1`, `t2` and `t3` are NUL-terminated and live until the end of this closure.
        // The labels belong to this thread, so each call copies its text before it returns.
        unsafe {
            let _ = SetWindowTextW(st.lbl_icon, PCWSTR(t1.as_ptr()));
            let _ = SetWindowTextW(st.lbl_gap, PCWSTR(t2.as_ptr()));
            let _ = SetWindowTextW(st.lbl_radius, PCWSTR(t3.as_ptr()));
        }
        Some(st.dock_hwnd)
    });
    if let Some(dock) = dock {
        post_to_dock(dock, WM_SETTINGS_CHANGED);
    }
}

fn on_destroy() {
    ACTIVE_BG_BRUSH.with(|b| {
        *b.borrow_mut() = None;
    });
    SETTINGS_STATE.with(|s| {
        if let Some(st) = s.borrow_mut().take() {
            // SAFETY: `take` removed the state, so each of the three GDI objects is deleted only
            // once. The window class still names the deleted `bg_brush`, but Windows checks a GDI
            // handle on each use, so a later erase cannot reach freed memory.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(st.font.0));
                let _ = DeleteObject(HGDIOBJ(st.bold_font.0));
                let _ = DeleteObject(HGDIOBJ(st.bg_brush.0));
            }
        }
    });
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
            // SAFETY: For these messages `wparam` is the device context of the control, and it is
            // valid until this procedure returns.
            unsafe {
                // OPAQUE + matching BG_COLOR ensures msctls_trackbar32 erases its background & thumb cleanly!
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, BG_COLOR);
                SetTextColor(hdc, TEXT_COLOR);
            }
            current_bg_brush()
        }
        WM_CTLCOLORBTN => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
            // SAFETY: For `WM_CTLCOLORBTN` `wparam` is the device context of the button, and it is
            // valid until this procedure returns.
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, BG_COLOR);
                SetTextColor(hdc, TEXT_COLOR);
            }
            current_bg_brush()
        }
        WM_COMMAND => {
            on_command(hwnd, wparam);
            LRESULT(0)
        }
        WM_HSCROLL => {
            on_slider_scroll();
            LRESULT(0)
        }
        WM_CLOSE => {
            // SAFETY: `hwnd` is the settings window that is processing `WM_CLOSE`, so this is the
            // thread that created it.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            on_destroy();
            LRESULT(0)
        }
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn dp(v: i32, scale: f32) -> i32 {
    ((v as f32) * scale).round() as i32
}

struct ControlFactory {
    parent: HWND,
    hinst: HMODULE,
    font: HFONT,
    bold_font: HFONT,
    scale: f32,
}

impl ControlFactory {
    fn ctrl(
        &self,
        class: &str,
        text: &str,
        style: WINDOW_STYLE,
        (x, y, w_, h_): (i32, i32, i32, i32),
        id: usize,
        bold: bool,
    ) -> HWND {
        let cw = to_wide(class);
        let tw = to_wide(text);
        // SAFETY: `cw` and `tw` are NUL-terminated and outlive the creation call. `id` is a control
        // ID and not a pointer, because the style has `WS_CHILD`. The fonts live until the settings
        // window is destroyed.
        unsafe {
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cw.as_ptr()),
                PCWSTR(tw.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                dp(x, self.scale),
                dp(y, self.scale),
                dp(w_, self.scale),
                dp(h_, self.scale),
                Some(self.parent),
                Some(HMENU(id as *mut _)),
                Some(self.hinst.into()),
                None,
            )
            .unwrap_or_default();
            set_ctrl_font(c, if bold { self.bold_font } else { self.font });
            c
        }
    }

    fn group_box(&self, text: &str, rect: (i32, i32, i32, i32)) {
        self.ctrl(
            "BUTTON",
            text,
            WINDOW_STYLE(BS_GROUPBOX as u32),
            rect,
            0,
            true,
        );
    }

    fn radio(&self, text: &str, starts_group: bool, rect: (i32, i32, i32, i32), id: usize) -> HWND {
        let mut style = WINDOW_STYLE(BS_AUTORADIOBUTTON as u32);
        if starts_group {
            style |= WS_GROUP | WS_TABSTOP;
        }
        self.ctrl("BUTTON", text, style, rect, id, false)
    }

    fn checkbox(&self, label: &str, rect: (i32, i32, i32, i32), id: usize, on: bool) {
        let c = self.ctrl(
            "BUTTON",
            label,
            WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
            rect,
            id,
            false,
        );
        set_checked(c, on);
    }

    fn slider(&self, rect: (i32, i32, i32, i32), id: usize, range: isize, pos: isize) -> HWND {
        let slider = self.ctrl(
            "msctls_trackbar32",
            "",
            WINDOW_STYLE(TBS_HORZ | TBS_NOTICKS) | WS_TABSTOP,
            rect,
            id,
            false,
        );
        // SAFETY: `TBM_SETRANGE` and `TBM_SETPOS` take packed numbers and no pointers.
        unsafe {
            let _ = SendMessageW(slider, TBM_SETRANGE, Some(WPARAM(1)), Some(LPARAM(range)));
            let _ = SendMessageW(slider, TBM_SETPOS, Some(WPARAM(1)), Some(LPARAM(pos)));
        }
        slider
    }
}

fn add_position_section(ui: &ControlFactory, edge: DockEdge) {
    // --- Screen Position Group ---
    ui.group_box("Screen Position", (16, 12, 488, 60));
    let r_top = ui.radio("Top", true, (34, 36, 96, 24), ID_EDGE_TOP);
    let r_bot = ui.radio("Bottom", false, (152, 36, 100, 24), ID_EDGE_BOTTOM);
    let r_left = ui.radio("Left", false, (278, 36, 96, 24), ID_EDGE_LEFT);
    let r_right = ui.radio("Right", false, (394, 36, 96, 24), ID_EDGE_RIGHT);
    set_checked(r_top, edge == DockEdge::Top);
    set_checked(r_bot, edge == DockEdge::Bottom);
    set_checked(r_left, edge == DockEdge::Left);
    set_checked(r_right, edge == DockEdge::Right);
}

fn add_style_section(ui: &ControlFactory, style: DockStyle) {
    ui.group_box("Layout Style", (16, 82, 238, 76));
    let r_uni = ui.radio(
        "Unified Pill (macOS)",
        true,
        (32, 106, 206, 22),
        ID_STYLE_UNIFIED,
    );
    let r_isl = ui.radio(
        "3 Floating Islands",
        false,
        (32, 130, 206, 22),
        ID_STYLE_ISLANDS,
    );
    set_checked(r_uni, style == DockStyle::Unified);
    set_checked(r_isl, style == DockStyle::Islands);
}

fn add_magnification_section(ui: &ControlFactory, magnification: MagnifyStrength) {
    ui.group_box("Magnification", (266, 82, 238, 76));
    let r_m0 = ui.radio("Off", true, (282, 106, 68, 22), ID_MAG_OFF);
    let r_m1 = ui.radio("Subtle", false, (358, 106, 96, 22), ID_MAG_SUBTLE);
    let r_m2 = ui.radio("Full (macOS)", false, (282, 130, 160, 22), ID_MAG_FULL);
    set_checked(r_m0, magnification == MagnifyStrength::Off);
    set_checked(r_m1, magnification == MagnifyStrength::Subtle);
    set_checked(r_m2, magnification == MagnifyStrength::Full);
}

fn add_slider_section(ui: &ControlFactory, config: &DockConfig) -> ([HWND; 3], [HWND; 3]) {
    // --- Sliders (clean TBS_NOTICKS with OPAQUE background brush) ---
    let lbl_icon = ui.ctrl(
        "STATIC",
        &format!("Icon Size: {} px", config.icon_size as i32),
        WINDOW_STYLE(0),
        (20, 174, 176, 22),
        ID_LBL_ICON,
        false,
    );
    let slider_icon = ui.slider(
        (204, 168, 300, 30),
        ID_SLIDER_ICON,
        (32 | (72 << 16)) as isize,
        config.icon_size as isize,
    );

    let lbl_gap = ui.ctrl(
        "STATIC",
        &format!("Edge Gap: {} px", config.edge_gap as i32),
        WINDOW_STYLE(0),
        (20, 208, 176, 22),
        ID_LBL_GAP,
        false,
    );
    let slider_gap = ui.slider(
        (204, 202, 300, 30),
        ID_SLIDER_GAP,
        (16 << 16) as isize,
        config.edge_gap as isize,
    );

    let lbl_radius = ui.ctrl(
        "STATIC",
        &format!("Corner Radius: {} px", config.corner_radius as i32),
        WINDOW_STYLE(0),
        (20, 242, 176, 22),
        ID_LBL_RADIUS,
        false,
    );
    let slider_radius = ui.slider(
        (204, 236, 300, 30),
        ID_SLIDER_RADIUS,
        (8 | (28 << 16)) as isize,
        config.corner_radius as isize,
    );
    (
        [lbl_icon, lbl_gap, lbl_radius],
        [slider_icon, slider_gap, slider_radius],
    )
}

fn add_behavior_section(ui: &ControlFactory, config: &DockConfig) {
    // --- Behavior & Windows 11 Integration (full-width rows, zero truncation!) ---
    ui.group_box("Behavior && Windows 11 Integration", (16, 276, 488, 274));
    let full_checks: &[(usize, &str, bool, i32)] = &[
        (
            ID_CHK_HIDE_TASKBAR,
            "Hide Windows 11 taskbar (with crash guard)",
            config.hide_windows_taskbar,
            302,
        ),
        (
            ID_CHK_RESERVE,
            "Reserve screen space along dock edge",
            config.reserve_space,
            328,
        ),
        (
            ID_CHK_AUTOHIDE,
            "Auto-hide dock (reveal when cursor hits edge)",
            config.auto_hide,
            354,
        ),
        (
            ID_CHK_FULLSCREEN,
            "Hide automatically in fullscreen apps/games",
            config.hide_on_fullscreen,
            380,
        ),
        (
            ID_CHK_START_SEARCH,
            "Show Start && Search buttons",
            config.show_start_search,
            406,
        ),
        (
            ID_CHK_TRAY_CLOCK,
            "Show System Tray, Volume, Network && Clock",
            config.show_tray_and_clock,
            432,
        ),
        (
            ID_CHK_PLACES,
            "Show Downloads && Recycle Bin shortcuts",
            config.show_places,
            458,
        ),
        (
            ID_CHK_PREVIEWS,
            "Show live window hover previews",
            config.show_hover_previews,
            484,
        ),
    ];
    for &(id, label, on, y) in full_checks {
        ui.checkbox(label, (32, y, 458, 22), id, on);
    }
}

fn add_row_checks(ui: &ControlFactory, config: &DockConfig) {
    // Bottom 3 short toggles arranged cleanly across one row (no overlap with full-width rows!)
    let row_checks: &[(usize, &str, bool, i32, i32)] = &[
        (ID_CHK_CLOCK_24H, "24-hour clock", config.clock_24h, 32, 148),
        (ID_CHK_SHIMMER, "Glass shimmer", config.shimmer, 192, 148),
        (
            ID_CHK_STARTUP,
            "Start on login",
            config.start_with_windows,
            352,
            142,
        ),
    ];
    for &(id, label, on, x, w_) in row_checks {
        ui.checkbox(label, (x, 514, w_, 22), id, on);
    }
}

fn add_action_section(ui: &ControlFactory) {
    // --- Action Buttons ---
    ui.ctrl(
        "BUTTON",
        "Re-import Windows Taskbar Pins",
        WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
        (16, 562, 238, 34),
        ID_BTN_REIMPORT,
        false,
    );
    ui.ctrl(
        "BUTTON",
        "Restore Taskbar && Quit",
        WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
        (266, 562, 238, 34),
        ID_BTN_QUIT,
        false,
    );

    // --- Version & Build Footer ---
    let ver_text = format!(
        "macOS Dock v{}  •  {}",
        env!("CARGO_PKG_VERSION"),
        env!("DOCK_BUILD_LABEL")
    );
    // SS_CENTER = 0x0001
    ui.ctrl(
        "STATIC",
        &ver_text,
        WINDOW_STYLE(0x0001),
        (16, 606, 488, 20),
        0,
        false,
    );
}

fn create_ui_font(height: i32, weight: i32) -> HFONT {
    // SAFETY: All arguments are numbers, except the face name, which is a static NUL-terminated
    // string.
    unsafe {
        CreateFontW(
            height,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Segoe UI"),
        )
    }
}

fn create_settings_window(
    hinst: HMODULE,
    bg_brush: HBRUSH,
    mon: Option<MonitorInfo>,
    scale: f32,
) -> windows::core::Result<HWND> {
    // SAFETY: The class name is static, and `settings_wndproc` has the `WNDPROC` signature and
    // lives as long as the process. `cls`, `adj` and `title_w` are live locals for the calls that
    // use them.
    unsafe {
        let cls = WNDCLASSW {
            lpfnWndProc: Some(settings_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: w!("MacosDockSettingsWindow"),
            ..Default::default()
        };
        let _ = RegisterClassW(&cls);

        let client_w = dp(520, scale);
        let client_h = dp(636, scale);
        let win_style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut adj = RECT {
            left: 0,
            top: 0,
            right: client_w,
            bottom: client_h,
        };
        let _ = AdjustWindowRectEx(&mut adj, win_style, false, WINDOW_EX_STYLE(0));
        let win_w = adj.right - adj.left;
        let win_h = adj.bottom - adj.top;

        // Center nicely on the primary monitor
        let (pos_x, pos_y) = if let Some(m) = mon {
            (
                m.work.left + (m.work.width() - win_w) / 2,
                m.work.top + (m.work.height() - win_h) / 2,
            )
        } else {
            (220, 140)
        };

        let title_w = to_wide(&format!(
            "macOS Dock Settings — v{}",
            env!("CARGO_PKG_VERSION")
        ));
        // Create hidden first so controls & SETTINGS_STATE are fully ready before first paint!
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("MacosDockSettingsWindow"),
            PCWSTR(title_w.as_ptr()),
            win_style,
            pos_x,
            pos_y,
            win_w,
            win_h,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    }
}

/// Opens (or brings to front) the native Dock Settings window.
pub fn open_settings_window(dock_hwnd: HWND, config: &DockConfig, light_theme: bool) {
    let existing = SETTINGS_STATE.with(|s| s.borrow().as_ref().and_then(|st| st.hwnd));
    if let Some(h) = existing
        // SAFETY: `h` is passed by value, and the call only asks if it is a window.
        && unsafe { IsWindow(Some(h)).as_bool() }
    {
        // SAFETY: `h` was created on this thread and is passed by value, so a window that is gone
        // only makes the call fail.
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
        }
        dock_win::actions::focus_window(h.0 as isize);
        return;
    }

    let mon = primary_monitor();
    let scale = mon.as_ref().map(|m| m.scale()).unwrap_or(1.0).max(1.0);

    // SAFETY: `icc` and `dark` are live locals, each passed with its true size. If the window
    // creation fails, `bg_brush` is deleted once and removed from `ACTIVE_BG_BRUSH`. If not,
    // `SETTINGS_STATE` takes the brush and both fonts, and `on_destroy` deletes them.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(None).unwrap_or_default();
        let bg_brush = CreateSolidBrush(BG_COLOR);
        // Store brush BEFORE CreateWindowExW so every initial WM_CTLCOLORSTATIC returns a valid brush!
        ACTIVE_BG_BRUSH.with(|b| {
            *b.borrow_mut() = Some(bg_brush);
        });

        let Ok(hwnd) = create_settings_window(hinst, bg_brush, mon, scale) else {
            ACTIVE_BG_BRUSH.with(|b| {
                *b.borrow_mut() = None;
            });
            let _ = DeleteObject(HGDIOBJ(bg_brush.0));
            return;
        };

        let dark = BOOL::from(!light_theme);
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&raw const dark).cast(),
            size_of_val(&dark) as u32,
        );

        let font_px = -dp(14, scale);
        let font = create_ui_font(font_px, FW_NORMAL.0 as i32);
        let bold_font = create_ui_font(font_px, FW_SEMIBOLD.0 as i32);

        let ui = ControlFactory {
            parent: hwnd,
            hinst,
            font,
            bold_font,
            scale,
        };
        add_position_section(&ui, config.edge);
        // --- Layout Style & Magnification ---
        add_style_section(&ui, config.style);
        add_magnification_section(&ui, config.magnification);
        let ([lbl_icon, lbl_gap, lbl_radius], [slider_icon, slider_gap, slider_radius]) =
            add_slider_section(&ui, config);
        add_behavior_section(&ui, config);
        add_row_checks(&ui, config);
        add_action_section(&ui);

        SETTINGS_STATE.with(|s| {
            *s.borrow_mut() = Some(SettingsWindowState {
                dock_hwnd,
                hwnd: Some(hwnd),
                config: config.clone(),
                font,
                bold_font,
                bg_brush,
                lbl_icon,
                lbl_gap,
                lbl_radius,
                slider_icon,
                slider_gap,
                slider_radius,
            });
        });

        let _ = ShowWindow(hwnd, SW_SHOW);
        dock_win::actions::focus_window(hwnd.0 as isize);
    }
}
