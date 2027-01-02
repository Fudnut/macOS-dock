//! Native Windows 11 Settings window with DPI-aware layout, crisp non-truncated labels,
//! clean themed trackbars, and instant live updates to the running dock.

use std::cell::RefCell;

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_win::monitors::primary_monitor;
use dock_win::to_wide;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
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
    unsafe {
        let Ok(ctrl) = GetDlgItem(Some(parent), id as i32) else {
            return false;
        };
        SendMessageW(ctrl, BM_GETCHECK, Some(WPARAM(0)), Some(LPARAM(0))).0 == 1
    }
}

fn set_checked(ctrl: HWND, on: bool) {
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

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORDLG => {
            let hdc = windows::Win32::Graphics::Gdi::HDC(wparam.0 as *mut _);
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
            unsafe {
                SetBkMode(hdc, TRANSPARENT);
                SetBkColor(hdc, BG_COLOR);
                SetTextColor(hdc, TEXT_COLOR);
            }
            current_bg_brush()
        }
        WM_COMMAND => {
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
                        unsafe {
                            let _ = PostMessageW(
                                Some(st.dock_hwnd),
                                WM_SETTINGS_REIMPORT_PINS,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    ID_BTN_QUIT => {
                        changed = false;
                        unsafe {
                            let _ = PostMessageW(
                                Some(st.dock_hwnd),
                                WM_SETTINGS_QUIT,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                    }
                    _ => changed = false,
                }
                changed.then_some(st.dock_hwnd)
            });
            if let Some(dock) = notify_hwnd {
                unsafe {
                    let _ = PostMessageW(Some(dock), WM_SETTINGS_CHANGED, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_HSCROLL => {
            let dock = SETTINGS_STATE.with(|s| {
                let Ok(mut guard) = s.try_borrow_mut() else {
                    return None;
                };
                let st = guard.as_mut()?;
                let icon = unsafe {
                    SendMessageW(st.slider_icon, TBM_GETPOS, Some(WPARAM(0)), Some(LPARAM(0))).0
                        as f32
                };
                let gap = unsafe {
                    SendMessageW(st.slider_gap, TBM_GETPOS, Some(WPARAM(0)), Some(LPARAM(0))).0
                        as f32
                };
                let rad = unsafe {
                    SendMessageW(
                        st.slider_radius,
                        TBM_GETPOS,
                        Some(WPARAM(0)),
                        Some(LPARAM(0)),
                    )
                    .0 as f32
                };
                st.config.icon_size = icon.clamp(32.0, 72.0);
                st.config.edge_gap = gap.clamp(0.0, 16.0);
                st.config.corner_radius = rad.clamp(8.0, 28.0);
                let t1 = to_wide(&format!("Icon Size: {} px", st.config.icon_size as i32));
                let t2 = to_wide(&format!("Edge Gap: {} px", st.config.edge_gap as i32));
                let t3 = to_wide(&format!(
                    "Corner Radius: {} px",
                    st.config.corner_radius as i32
                ));
                unsafe {
                    let _ = SetWindowTextW(st.lbl_icon, PCWSTR(t1.as_ptr()));
                    let _ = SetWindowTextW(st.lbl_gap, PCWSTR(t2.as_ptr()));
                    let _ = SetWindowTextW(st.lbl_radius, PCWSTR(t3.as_ptr()));
                }
                Some(st.dock_hwnd)
            });
            if let Some(dock) = dock {
                unsafe {
                    let _ = PostMessageW(Some(dock), WM_SETTINGS_CHANGED, WPARAM(0), LPARAM(0));
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            ACTIVE_BG_BRUSH.with(|b| {
                *b.borrow_mut() = None;
            });
            SETTINGS_STATE.with(|s| {
                if let Some(st) = s.borrow_mut().take() {
                    unsafe {
                        let _ = DeleteObject(HGDIOBJ(st.font.0));
                        let _ = DeleteObject(HGDIOBJ(st.bold_font.0));
                        let _ = DeleteObject(HGDIOBJ(st.bg_brush.0));
                    }
                }
            });
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Opens (or brings to front) the native Dock Settings window.
pub fn open_settings_window(dock_hwnd: HWND, config: &DockConfig, light_theme: bool) {
    let existing = SETTINGS_STATE.with(|s| s.borrow().as_ref().and_then(|st| st.hwnd));
    if let Some(h) = existing
        && unsafe { IsWindow(Some(h)).as_bool() }
    {
        unsafe {
            let _ = ShowWindow(h, SW_SHOW);
        }
        dock_win::actions::focus_window(h.0 as isize);
        return;
    }

    let mon = primary_monitor();
    let scale = mon.as_ref().map(|m| m.scale()).unwrap_or(1.0).max(1.0);
    let dp = |v: i32| -> i32 { ((v as f32) * scale).round() as i32 };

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

        let cls = WNDCLASSW {
            lpfnWndProc: Some(settings_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: bg_brush,
            lpszClassName: w!("MacosDockSettingsWindow"),
            ..Default::default()
        };
        let _ = RegisterClassW(&cls);

        let client_w = dp(520);
        let client_h = dp(636);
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
        let Ok(hwnd) = CreateWindowExW(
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
        ) else {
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

        let font_px = -dp(14);
        let font = CreateFontW(
            font_px,
            0,
            0,
            0,
            FW_NORMAL.0 as i32,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Segoe UI"),
        );
        let bold_font = CreateFontW(
            font_px,
            0,
            0,
            0,
            FW_SEMIBOLD.0 as i32,
            0,
            0,
            0,
            windows::Win32::Graphics::Gdi::FONT_CHARSET(0),
            windows::Win32::Graphics::Gdi::FONT_OUTPUT_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_CLIP_PRECISION(0),
            windows::Win32::Graphics::Gdi::FONT_QUALITY(5),
            0,
            w!("Segoe UI"),
        );

        let make_ctrl = |class: &str,
                         text: &str,
                         style: WINDOW_STYLE,
                         x: i32,
                         y: i32,
                         w_: i32,
                         h_: i32,
                         id: usize,
                         bold: bool|
         -> HWND {
            let cw = to_wide(class);
            let tw = to_wide(text);
            let c = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                PCWSTR(cw.as_ptr()),
                PCWSTR(tw.as_ptr()),
                WS_CHILD | WS_VISIBLE | style,
                dp(x),
                dp(y),
                dp(w_),
                dp(h_),
                Some(hwnd),
                Some(HMENU(id as *mut _)),
                Some(hinst.into()),
                None,
            )
            .unwrap_or_default();
            set_ctrl_font(c, if bold { bold_font } else { font });
            c
        };

        // --- Screen Position Group ---
        make_ctrl(
            "BUTTON",
            "Screen Position",
            WINDOW_STYLE(BS_GROUPBOX as u32),
            16,
            12,
            488,
            60,
            0,
            true,
        );
        let r_top = make_ctrl(
            "BUTTON",
            "Top",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32) | WS_GROUP | WS_TABSTOP,
            34,
            36,
            96,
            24,
            ID_EDGE_TOP,
            false,
        );
        let r_bot = make_ctrl(
            "BUTTON",
            "Bottom",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            152,
            36,
            100,
            24,
            ID_EDGE_BOTTOM,
            false,
        );
        let r_left = make_ctrl(
            "BUTTON",
            "Left",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            278,
            36,
            96,
            24,
            ID_EDGE_LEFT,
            false,
        );
        let r_right = make_ctrl(
            "BUTTON",
            "Right",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            394,
            36,
            96,
            24,
            ID_EDGE_RIGHT,
            false,
        );
        set_checked(r_top, config.edge == DockEdge::Top);
        set_checked(r_bot, config.edge == DockEdge::Bottom);
        set_checked(r_left, config.edge == DockEdge::Left);
        set_checked(r_right, config.edge == DockEdge::Right);

        // --- Layout Style & Magnification ---
        make_ctrl(
            "BUTTON",
            "Layout Style",
            WINDOW_STYLE(BS_GROUPBOX as u32),
            16,
            82,
            238,
            76,
            0,
            true,
        );
        let r_uni = make_ctrl(
            "BUTTON",
            "Unified Pill (macOS)",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32) | WS_GROUP | WS_TABSTOP,
            32,
            106,
            206,
            22,
            ID_STYLE_UNIFIED,
            false,
        );
        let r_isl = make_ctrl(
            "BUTTON",
            "3 Floating Islands",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            32,
            130,
            206,
            22,
            ID_STYLE_ISLANDS,
            false,
        );
        set_checked(r_uni, config.style == DockStyle::Unified);
        set_checked(r_isl, config.style == DockStyle::Islands);

        make_ctrl(
            "BUTTON",
            "Magnification",
            WINDOW_STYLE(BS_GROUPBOX as u32),
            266,
            82,
            238,
            76,
            0,
            true,
        );
        let r_m0 = make_ctrl(
            "BUTTON",
            "Off",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32) | WS_GROUP | WS_TABSTOP,
            282,
            106,
            68,
            22,
            ID_MAG_OFF,
            false,
        );
        let r_m1 = make_ctrl(
            "BUTTON",
            "Subtle",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            358,
            106,
            96,
            22,
            ID_MAG_SUBTLE,
            false,
        );
        let r_m2 = make_ctrl(
            "BUTTON",
            "Full (macOS)",
            WINDOW_STYLE(BS_AUTORADIOBUTTON as u32),
            282,
            130,
            160,
            22,
            ID_MAG_FULL,
            false,
        );
        set_checked(r_m0, config.magnification == MagnifyStrength::Off);
        set_checked(r_m1, config.magnification == MagnifyStrength::Subtle);
        set_checked(r_m2, config.magnification == MagnifyStrength::Full);

        // --- Sliders (clean TBS_NOTICKS with OPAQUE background brush) ---
        let lbl_icon = make_ctrl(
            "STATIC",
            &format!("Icon Size: {} px", config.icon_size as i32),
            WINDOW_STYLE(0),
            20,
            174,
            176,
            22,
            ID_LBL_ICON,
            false,
        );
        let slider_icon = make_ctrl(
            "msctls_trackbar32",
            "",
            WINDOW_STYLE(TBS_HORZ | TBS_NOTICKS) | WS_TABSTOP,
            204,
            168,
            300,
            30,
            ID_SLIDER_ICON,
            false,
        );
        let _ = SendMessageW(
            slider_icon,
            TBM_SETRANGE,
            Some(WPARAM(1)),
            Some(LPARAM((32 | (72 << 16)) as isize)),
        );
        let _ = SendMessageW(
            slider_icon,
            TBM_SETPOS,
            Some(WPARAM(1)),
            Some(LPARAM(config.icon_size as isize)),
        );

        let lbl_gap = make_ctrl(
            "STATIC",
            &format!("Edge Gap: {} px", config.edge_gap as i32),
            WINDOW_STYLE(0),
            20,
            208,
            176,
            22,
            ID_LBL_GAP,
            false,
        );
        let slider_gap = make_ctrl(
            "msctls_trackbar32",
            "",
            WINDOW_STYLE(TBS_HORZ | TBS_NOTICKS) | WS_TABSTOP,
            204,
            202,
            300,
            30,
            ID_SLIDER_GAP,
            false,
        );
        let _ = SendMessageW(
            slider_gap,
            TBM_SETRANGE,
            Some(WPARAM(1)),
            Some(LPARAM((16 << 16) as isize)),
        );
        let _ = SendMessageW(
            slider_gap,
            TBM_SETPOS,
            Some(WPARAM(1)),
            Some(LPARAM(config.edge_gap as isize)),
        );

        let lbl_radius = make_ctrl(
            "STATIC",
            &format!("Corner Radius: {} px", config.corner_radius as i32),
            WINDOW_STYLE(0),
            20,
            242,
            176,
            22,
            ID_LBL_RADIUS,
            false,
        );
        let slider_radius = make_ctrl(
            "msctls_trackbar32",
            "",
            WINDOW_STYLE(TBS_HORZ | TBS_NOTICKS) | WS_TABSTOP,
            204,
            236,
            300,
            30,
            ID_SLIDER_RADIUS,
            false,
        );
        let _ = SendMessageW(
            slider_radius,
            TBM_SETRANGE,
            Some(WPARAM(1)),
            Some(LPARAM((8 | (28 << 16)) as isize)),
        );
        let _ = SendMessageW(
            slider_radius,
            TBM_SETPOS,
            Some(WPARAM(1)),
            Some(LPARAM(config.corner_radius as isize)),
        );

        // --- Behavior & Windows 11 Integration (full-width rows, zero truncation!) ---
        make_ctrl(
            "BUTTON",
            "Behavior && Windows 11 Integration",
            WINDOW_STYLE(BS_GROUPBOX as u32),
            16,
            276,
            488,
            274,
            0,
            true,
        );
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
            let c = make_ctrl(
                "BUTTON",
                label,
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
                32,
                y,
                458,
                22,
                id,
                false,
            );
            set_checked(c, on);
        }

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
            let c = make_ctrl(
                "BUTTON",
                label,
                WINDOW_STYLE(BS_AUTOCHECKBOX as u32) | WS_TABSTOP,
                x,
                514,
                w_,
                22,
                id,
                false,
            );
            set_checked(c, on);
        }

        // --- Action Buttons ---
        make_ctrl(
            "BUTTON",
            "Re-import Windows Taskbar Pins",
            WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
            16,
            562,
            238,
            34,
            ID_BTN_REIMPORT,
            false,
        );
        make_ctrl(
            "BUTTON",
            "Restore Taskbar && Quit",
            WINDOW_STYLE(BS_PUSHBUTTON as u32) | WS_TABSTOP,
            266,
            562,
            238,
            34,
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
        make_ctrl(
            "STATIC",
            &ver_text,
            WINDOW_STYLE(0x0001),
            16,
            606,
            488,
            20,
            0,
            false,
        );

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
