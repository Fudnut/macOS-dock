//! Live DWM Thumbnail hover preview popup (`DwmRegisterThumbnail`).
//!
//! Displays real, live GPU-composited window previews when hovering a running app on the dock,
//! positioned inward away from whichever edge (Top, Bottom, Left, Right) the dock occupies.
//! Clicking a preview card focuses that window; clicking `×` closes it.

use std::cell::RefCell;
use std::ffi::c_void;

use dock_core::geometry::{DockEdge, Rect, place_popup_inward};
use dock_core::model::RunningWindow;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmSetWindowAttribute, DwmUnregisterThumbnail,
    DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateSolidBrush, DT_END_ELLIPSIS, DT_LEFT, DT_SINGLELINE,
    DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FW_SEMIBOLD, FillRect, HGDIOBJ, InvalidateRect,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, HWND_TOPMOST, IDC_ARROW,
    LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetWindowPos,
    ShowWindow, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, w};

use crate::actions::{close_window, focus_window};
use crate::to_wide;

const CARD_W: i32 = 228;
const CARD_H: i32 = 162;
const CARD_PAD: i32 = 10;
const TITLE_H: i32 = 28;
const MAX_CARDS: usize = 4;

struct CardEntry {
    hwnd: isize,
    title: String,
    card_rect: RECT,
    close_rect: RECT,
    thumb: isize,
}

struct PreviewState {
    light_theme: bool,
    cards: Vec<CardEntry>,
    hover_card: Option<usize>,
    hover_close: Option<usize>,
}

thread_local! {
    static PREVIEW_STATE: RefCell<PreviewState> = const {
        RefCell::new(PreviewState {
            light_theme: false,
            cards: Vec::new(),
            hover_card: None,
            hover_close: None,
        })
    };
}

fn pt_in_rect(r: RECT, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

unsafe extern "system" fn preview_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let changed = PREVIEW_STATE.with(|s| {
                let Ok(mut st) = s.try_borrow_mut() else {
                    return false;
                };
                let mut hc = None;
                let mut hclose = None;
                for (i, c) in st.cards.iter().enumerate() {
                    if pt_in_rect(c.card_rect, x, y) {
                        hc = Some(i);
                        if pt_in_rect(c.close_rect, x, y) {
                            hclose = Some(i);
                        }
                        break;
                    }
                }
                let diff = hc != st.hover_card || hclose != st.hover_close;
                st.hover_card = hc;
                st.hover_close = hclose;
                diff
            });
            if changed {
                unsafe {
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let x = (lparam.0 & 0xFFFF) as i16 as i32;
            let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            let action = PREVIEW_STATE.with(|s| {
                let Ok(st) = s.try_borrow() else {
                    return None;
                };
                for c in &st.cards {
                    if pt_in_rect(c.close_rect, x, y) {
                        return Some((true, c.hwnd));
                    }
                    if pt_in_rect(c.card_rect, x, y) {
                        return Some((false, c.hwnd));
                    }
                }
                None
            });
            if let Some((is_close, target_hwnd)) = action {
                if is_close {
                    close_window(target_hwnd);
                } else {
                    focus_window(target_hwnd);
                }
                unsafe {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        WM_PAINT => {
            unsafe {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                let mut client = RECT::default();
                let _ = GetClientRect(hwnd, &mut client);

                PREVIEW_STATE.with(|s| {
                    let Ok(st) = s.try_borrow() else {
                        return;
                    };
                    let bg_rgb = if st.light_theme { 0x00F3F3F3 } else { 0x00242220 };
                    let card_rgb = if st.light_theme { 0x00FFFFFF } else { 0x002E2C2A };
                    let card_hover_rgb = if st.light_theme { 0x00EAEAEA } else { 0x003D3A37 };
                    let close_hover_rgb = 0x003A3AE0; // red in BGR
                    let fg_rgb = if st.light_theme { 0x001A1A1A } else { 0x00F2F2F2 };

                    let bg = CreateSolidBrush(COLORREF(bg_rgb));
                    FillRect(hdc, &client, bg);
                    let _ = DeleteObject(HGDIOBJ(bg.0));

                    let font = CreateFontW(
                        -13,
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
                        windows::Win32::Graphics::Gdi::FONT_QUALITY(5), // CLEARTYPE_QUALITY
                        0,
                        w!("Segoe UI"),
                    );
                    let old_font = SelectObject(hdc, HGDIOBJ(font.0));
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(fg_rgb));

                    for (idx, c) in st.cards.iter().enumerate() {
                        let fill = CreateSolidBrush(COLORREF(if st.hover_card == Some(idx) {
                            card_hover_rgb
                        } else {
                            card_rgb
                        }));
                        FillRect(hdc, &c.card_rect, fill);
                        let _ = DeleteObject(HGDIOBJ(fill.0));

                        if st.hover_close == Some(idx) {
                            let rb = CreateSolidBrush(COLORREF(close_hover_rgb));
                            FillRect(hdc, &c.close_rect, rb);
                            let _ = DeleteObject(HGDIOBJ(rb.0));
                        }

                        let mut title_rc = RECT {
                            left: c.card_rect.left + 8,
                            top: c.card_rect.top + 2,
                            right: c.close_rect.left - 4,
                            bottom: c.card_rect.top + TITLE_H,
                        };
                        let mut title_w = to_wide(&c.title);
                        DrawTextW(
                            hdc,
                            &mut title_w,
                            &mut title_rc,
                            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                        );

                        let mut x_rc = c.close_rect;
                        let mut x_txt = to_wide("×");
                        DrawTextW(hdc, &mut x_txt, &mut x_rc, DT_SINGLELINE | DT_VCENTER | windows::Win32::Graphics::Gdi::DT_CENTER);
                    }

                    SelectObject(hdc, old_font);
                    let _ = DeleteObject(HGDIOBJ(font.0));
                });

                let _ = EndPaint(hwnd, &ps);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Manages a reusable hover-preview popup window with live DWM thumbnails.
pub struct HoverPreview {
    hwnd: HWND,
    visible: bool,
    showing_app_id: Option<String>,
    screen_rect: Rect,
}

impl HoverPreview {
    pub fn new() -> anyhow::Result<Self> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = WNDCLASSW {
                lpfnWndProc: Some(preview_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("MacosDockPreviewPopup"),
                ..Default::default()
            };
            let _ = RegisterClassW(&cls);

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("MacosDockPreviewPopup"),
                w!(""),
                WS_POPUP,
                0,
                0,
                10,
                10,
                None,
                None,
                Some(hinst.into()),
                None,
            )?;

            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner).cast(),
                size_of_val(&corner) as u32,
            );

            Ok(Self {
                hwnd,
                visible: false,
                showing_app_id: None,
                screen_rect: Rect::default(),
            })
        }
    }

    pub fn is_visible(&self) -> bool {
        self.visible
    }

    pub fn contains_screen_point(&self, x: i32, y: i32) -> bool {
        self.visible && self.screen_rect.contains(x, y)
    }

    fn unregister_all(&self) {
        PREVIEW_STATE.with(|s| {
            let mut st = s.borrow_mut();
            for c in st.cards.drain(..) {
                if c.thumb != 0 {
                    unsafe {
                        let _ = DwmUnregisterThumbnail(c.thumb);
                    }
                }
            }
            st.hover_card = None;
            st.hover_close = None;
        });
    }

    pub fn show(
        &mut self,
        app_id: &str,
        windows: &[RunningWindow],
        anchor_screen: Rect,
        edge: DockEdge,
        monitor: Rect,
        light_theme: bool,
    ) {
        if windows.is_empty() {
            self.hide();
            return;
        }
        if self.visible && self.showing_app_id.as_deref() == Some(app_id) {
            return;
        }

        self.unregister_all();

        let count = windows.len().min(MAX_CARDS);
        let popup_w = CARD_PAD + count as i32 * (CARD_W + CARD_PAD);
        let popup_h = CARD_H + CARD_PAD * 2;
        let rect = place_popup_inward(anchor_screen, popup_w, popup_h, 12, edge, monitor);

        unsafe {
            let dark = BOOL::from(!light_theme);
            let _ = DwmSetWindowAttribute(
                self.hwnd,
                DWMWA_USE_IMMERSIVE_DARK_MODE,
                (&raw const dark).cast(),
                size_of_val(&dark) as u32,
            );
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE,
            );

            let mut cards = Vec::with_capacity(count);
            for (i, w) in windows.iter().take(count).enumerate() {
                let cx = CARD_PAD + i as i32 * (CARD_W + CARD_PAD);
                let cy = CARD_PAD;
                let card_rect = RECT {
                    left: cx,
                    top: cy,
                    right: cx + CARD_W,
                    bottom: cy + CARD_H,
                };
                let close_rect = RECT {
                    left: card_rect.right - 24,
                    top: card_rect.top + 3,
                    right: card_rect.right - 4,
                    bottom: card_rect.top + 23,
                };

                let thumb_area = RECT {
                    left: card_rect.left + 6,
                    top: card_rect.top + TITLE_H + 2,
                    right: card_rect.right - 6,
                    bottom: card_rect.bottom - 6,
                };

                let mut thumb = 0isize;
                if let Ok(t) = DwmRegisterThumbnail(self.hwnd, HWND(w.hwnd as *mut c_void)) {
                    let src_size = DwmQueryThumbnailSourceSize(t).unwrap_or(SIZE { cx: 16, cy: 9 });
                    let dest = fit_aspect(thumb_area, src_size.cx.max(1), src_size.cy.max(1));
                    let props = DWM_THUMBNAIL_PROPERTIES {
                        dwFlags: DWM_TNP_RECTDESTINATION
                            | DWM_TNP_VISIBLE
                            | DWM_TNP_OPACITY
                            | DWM_TNP_SOURCECLIENTAREAONLY,
                        rcDestination: dest,
                        opacity: 255,
                        fVisible: BOOL(1),
                        fSourceClientAreaOnly: BOOL(0),
                        ..Default::default()
                    };
                    if DwmUpdateThumbnailProperties(t, &props).is_ok() {
                        thumb = t;
                    } else {
                        let _ = DwmUnregisterThumbnail(t);
                    }
                }

                cards.push(CardEntry {
                    hwnd: w.hwnd,
                    title: if w.title.is_empty() {
                        "Window".into()
                    } else {
                        w.title.clone()
                    },
                    card_rect,
                    close_rect,
                    thumb,
                });
            }

            PREVIEW_STATE.with(|s| {
                let mut st = s.borrow_mut();
                st.light_theme = light_theme;
                st.cards = cards;
            });

            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }

        self.visible = true;
        self.showing_app_id = Some(app_id.to_string());
        self.screen_rect = rect;
        let _ = POINT::default();
    }

    pub fn hide(&mut self) {
        if !self.visible {
            return;
        }
        self.unregister_all();
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
        self.visible = false;
        self.showing_app_id = None;
    }
}

fn fit_aspect(area: RECT, src_w: i32, src_h: i32) -> RECT {
    let aw = (area.right - area.left).max(1) as f32;
    let ah = (area.bottom - area.top).max(1) as f32;
    let scale = (aw / src_w as f32).min(ah / src_h as f32);
    let dw = (src_w as f32 * scale).round() as i32;
    let dh = (src_h as f32 * scale).round() as i32;
    let left = area.left + ((area.right - area.left) - dw) / 2;
    let top = area.top + ((area.bottom - area.top) - dh) / 2;
    RECT {
        left,
        top,
        right: left + dw,
        bottom: top + dh,
    }
}

impl Drop for HoverPreview {
    fn drop(&mut self) {
        self.unregister_all();
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
