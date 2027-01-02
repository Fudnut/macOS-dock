//! Live DWM Thumbnail hover preview popup (`DwmRegisterThumbnail`).
//!
//! Displays real, live GPU-composited window previews when hovering a running app on the dock,
//! positioned inward away from whichever edge (Top, Bottom, Left, Right) the dock occupies.
//! Clicking a preview card focuses that window; clicking `×` closes it.

use std::cell::RefCell;
use std::ffi::c_void;

use dock_core::geometry::{DockEdge, Rect, place_popup_inward};
use dock_core::model::RunningWindow;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DWM_THUMBNAIL_PROPERTIES, DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION,
    DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmQueryThumbnailSourceSize,
    DwmRegisterThumbnail, DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CreateFontW, CreateSolidBrush, DT_CENTER, DT_END_ELLIPSIS,
    DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, DeleteObject, DrawTextW, EndPaint, FONT_CHARSET,
    FONT_CLIP_PRECISION, FONT_OUTPUT_PRECISION, FW_SEMIBOLD, FillRect, HDC, InvalidateRect,
    PAINTSTRUCT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClientRect, HWND_TOPMOST, IDC_ARROW,
    IsWindowVisible, LoadCursorW, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SetWindowPos, ShowWindow, WM_LBUTTONDOWN, WM_MOUSEMOVE, WM_PAINT, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::w;

use crate::actions::{close_window, focus_window};
use crate::{lparam_point, set_window_attribute, to_wide, track_mouse_leave};

const WM_MOUSELEAVE: u32 = 0x02A3;
const BASE_CARD_W: f32 = 216.0;
const BASE_CARD_H: f32 = 154.0;
const BASE_CARD_PAD: f32 = 10.0;
const BASE_TITLE_H: f32 = 26.0;
const MAX_CARDS: usize = 6;

struct CardEntry {
    hwnd: isize,
    title: String,
    card_rect: Rect,
    close_rect: Rect,
    thumb: Option<isize>,
}

type Hover = Option<(usize, bool)>;

struct PreviewState {
    light_theme: bool,
    scale: f32,
    title_h: i32,
    cards: Vec<CardEntry>,
    hover: Hover,
    tracking_mouse: bool,
}

impl PreviewState {
    fn card_at(&self, lparam: LPARAM) -> Hover {
        let (x, y) = lparam_point(lparam);
        let i = self.cards.iter().position(|c| c.card_rect.contains(x, y))?;
        Some((i, self.cards[i].close_rect.contains(x, y)))
    }
}

thread_local! {
    static PREVIEW_STATE: RefCell<PreviewState> = const {
        RefCell::new(PreviewState {
            light_theme: false,
            scale: 1.0,
            title_h: 26,
            cards: Vec::new(),
            hover: None,
            tracking_mouse: false,
        })
    };
}

fn to_win(r: Rect) -> RECT {
    RECT {
        left: r.left,
        top: r.top,
        right: r.right,
        bottom: r.bottom,
    }
}

fn set_hover(hwnd: HWND, hover: Hover, tracking_mouse: bool) {
    let (changed, was_tracking) = PREVIEW_STATE.with_borrow_mut(|st| {
        (
            std::mem::replace(&mut st.hover, hover) != hover,
            std::mem::replace(&mut st.tracking_mouse, tracking_mouse),
        )
    });
    if tracking_mouse && !was_tracking {
        track_mouse_leave(hwnd);
    }
    if changed {
        // SAFETY: `hwnd` is the popup that is processing a mouse message. The `None` rectangle
        // selects its full client area.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn on_left_button_down(hwnd: HWND, lparam: LPARAM) {
    let clicked = PREVIEW_STATE.with_borrow(|st| {
        st.card_at(lparam)
            .map(|(i, on_close)| (st.cards[i].hwnd, on_close))
    });
    let Some((target, on_close)) = clicked else {
        return;
    };
    if on_close {
        close_window(target);
    } else {
        focus_window(target);
    }
    // SAFETY: `hwnd` is the popup that is processing this click, and the call is on the thread
    // that owns it.
    let _ = unsafe { ShowWindow(hwnd, SW_HIDE) };
}

fn fill(hdc: HDC, rect: Rect, rgb: u32) {
    // SAFETY: `hdc` is the paint context that `on_paint` keeps open during this call. The brush is
    // created here and deleted once after its fill.
    unsafe {
        let brush = CreateSolidBrush(COLORREF(rgb));
        FillRect(hdc, &to_win(rect), brush);
        let _ = DeleteObject(brush.into());
    }
}

fn paint_card(hdc: HDC, st: &PreviewState, c: &CardEntry, hover: Option<bool>) {
    let card_rgb = match (st.light_theme, hover.is_some()) {
        (true, false) => 0x00FFFFFF,
        (true, true) => 0x00EAEAEA,
        (false, false) => 0x002E2C2A,
        (false, true) => 0x003D3A37,
    };
    fill(hdc, c.card_rect, card_rgb);
    if hover == Some(true) {
        fill(hdc, c.close_rect, 0x003A3AE0); // red in BGR
    }
    let mut title_rc = RECT {
        left: c.card_rect.left + 8,
        top: c.card_rect.top + 2,
        right: c.close_rect.left - 4,
        bottom: c.card_rect.top + st.title_h,
    };
    let line = DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX;
    // SAFETY: `hdc` is the paint context that `on_paint` keeps open during this call. The text
    // buffers are live slices, and without `DT_MODIFYSTRING` the ellipsis does not write past them.
    unsafe {
        DrawTextW(
            hdc,
            &mut to_wide(&c.title),
            &mut title_rc,
            line | DT_END_ELLIPSIS,
        );
        DrawTextW(
            hdc,
            &mut to_wide("×"),
            &mut to_win(c.close_rect),
            line | DT_CENTER,
        );
    }
}

fn on_paint(hwnd: HWND) {
    // SAFETY: `hwnd` is the popup that is processing `WM_PAINT`. `BeginPaint` and `EndPaint` are
    // paired on the local `ps`. The font is deleted after the old font is selected again.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let hdc = BeginPaint(hwnd, &mut ps);
        let mut client = RECT::default();
        let _ = GetClientRect(hwnd, &mut client);

        PREVIEW_STATE.with_borrow(|st| {
            let (background, text) = if st.light_theme {
                (0x00F3F3F3, 0x001A1A1A)
            } else {
                (0x00242220, 0x00F2F2F2)
            };
            fill(
                hdc,
                Rect::new(client.left, client.top, client.right, client.bottom),
                background,
            );
            let font = CreateFontW(
                -((13.0 * st.scale).round() as i32),
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                CLEARTYPE_QUALITY,
                0,
                w!("Segoe UI"),
            );
            let old_font = SelectObject(hdc, font.into());
            SetBkMode(hdc, TRANSPARENT);
            SetTextColor(hdc, COLORREF(text));
            for (i, c) in st.cards.iter().enumerate() {
                let hover = st.hover.filter(|(card, _)| *card == i);
                paint_card(hdc, st, c, hover.map(|(_, on_close)| on_close));
            }
            SelectObject(hdc, old_font);
            let _ = DeleteObject(font.into());
        });

        let _ = EndPaint(hwnd, &ps);
    }
}

unsafe extern "system" fn preview_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let hover = PREVIEW_STATE.with_borrow(|st| st.card_at(lparam));
            set_hover(hwnd, hover, true);
        }
        WM_MOUSELEAVE => set_hover(hwnd, None, false),
        WM_LBUTTONDOWN => on_left_button_down(hwnd, lparam),
        WM_PAINT => on_paint(hwnd),
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

fn register_thumbnail(popup: HWND, source: isize, area: Rect) -> Option<isize> {
    // SAFETY: `popup` is the live window of the calling `HoverPreview`, and Windows checks
    // `source`. `thumb` is used only after a successful registration, and is either returned to the
    // caller or unregistered. `props` is a live local.
    unsafe {
        let thumb = DwmRegisterThumbnail(popup, HWND(source as *mut c_void)).ok()?;
        let size = DwmQueryThumbnailSourceSize(thumb).unwrap_or(SIZE { cx: 16, cy: 9 });
        let props = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION
                | DWM_TNP_VISIBLE
                | DWM_TNP_OPACITY
                | DWM_TNP_SOURCECLIENTAREAONLY,
            rcDestination: to_win(fit_aspect(area, size)),
            opacity: 255,
            fVisible: true.into(),
            fSourceClientAreaOnly: false.into(),
            ..Default::default()
        };
        if DwmUpdateThumbnailProperties(thumb, &props).is_err() {
            let _ = DwmUnregisterThumbnail(thumb);
            return None;
        }
        Some(thumb)
    }
}

fn card_entry(
    popup: HWND,
    w: &RunningWindow,
    card_rect: Rect,
    title_h: i32,
    close_sz: i32,
) -> CardEntry {
    let thumb_area = Rect::new(
        card_rect.left + 6,
        card_rect.top + title_h + 2,
        card_rect.right - 6,
        card_rect.bottom - 6,
    );
    CardEntry {
        hwnd: w.hwnd,
        title: if w.title.is_empty() {
            "Window".into()
        } else {
            w.title.clone()
        },
        card_rect,
        close_rect: Rect::from_xywh(
            card_rect.right - close_sz - 4,
            card_rect.top + (title_h - close_sz) / 2,
            close_sz,
            close_sz,
        ),
        thumb: register_thumbnail(popup, w.hwnd, thumb_area),
    }
}

/// Manages a reusable hover-preview popup window with live DWM thumbnails.
pub struct HoverPreview {
    hwnd: HWND,
    showing_app_id: Option<String>,
    screen_rect: Rect,
    anchor_rect: Rect,
}

impl HoverPreview {
    pub fn new() -> anyhow::Result<Self> {
        // SAFETY: The class name is static and `preview_wndproc` has the `WNDPROC` signature and
        // lives as long as the process. `cls` is a live local for the call that reads it.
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
                cls.lpszClassName,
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

            set_window_attribute(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND.0);
            Ok(Self {
                hwnd,
                showing_app_id: None,
                screen_rect: Rect::default(),
                anchor_rect: Rect::default(),
            })
        }
    }

    pub fn is_visible(&self) -> bool {
        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`, and the call takes
        // no pointer.
        unsafe { IsWindowVisible(self.hwnd).as_bool() }
    }

    /// Reconciles cached state if the popup closed itself on a card/close click.
    pub fn sync_visible(&mut self) {
        if !self.is_visible() {
            self.hide();
        }
    }

    pub fn showing_app_id(&self) -> Option<&str> {
        self.showing_app_id.as_deref().filter(|_| self.is_visible())
    }

    pub fn screen_rect(&self) -> Rect {
        self.screen_rect
    }

    pub fn anchor_rect(&self) -> Rect {
        self.anchor_rect
    }

    pub fn contains_screen_point(&self, x: i32, y: i32) -> bool {
        self.is_visible() && self.screen_rect.contains(x, y)
    }

    fn unregister_all(&self) {
        PREVIEW_STATE.with_borrow_mut(|st| {
            for thumb in st.cards.drain(..).filter_map(|c| c.thumb) {
                // SAFETY: `thumb` is a successful registration, and `drain` removes its card, so it
                // is unregistered only once.
                let _ = unsafe { DwmUnregisterThumbnail(thumb) };
            }
            st.hover = None;
            st.tracking_mouse = false;
        });
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "the dock passes its current layout state in one call"
    )]
    pub fn show(
        &mut self,
        app_id: &str,
        windows: &[RunningWindow],
        anchor_screen: Rect,
        edge: DockEdge,
        monitor: Rect,
        scale: f32,
        light_theme: bool,
    ) {
        if windows.is_empty() {
            self.hide();
            return;
        }
        if self.showing_app_id() == Some(app_id) {
            return;
        }
        self.unregister_all();

        let scale = scale.max(1.0);
        let px = |base: f32| (base * scale).round() as i32;
        let count = windows.len().min(MAX_CARDS) as i32;
        let (pad, card_h, title_h) = (px(BASE_CARD_PAD), px(BASE_CARD_H), px(BASE_TITLE_H));
        let max_cards_w = (monitor.width() - 32 - pad * (count + 1)).max(120);
        let card_w = px(BASE_CARD_W).min(max_cards_w / count);
        let rect = place_popup_inward(
            anchor_screen,
            pad + count * (card_w + pad),
            card_h + pad * 2,
            px(8.0),
            edge,
            monitor,
        );

        set_window_attribute(
            self.hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (!light_theme).into(),
        );
        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`, and the calls take
        // no pointer.
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                rect.left,
                rect.top,
                rect.width(),
                rect.height(),
                SWP_NOACTIVATE,
            );
            let cards = (0..count)
                .zip(windows)
                .map(|(i, w)| {
                    let card_rect = Rect::from_xywh(pad + i * (card_w + pad), pad, card_w, card_h);
                    card_entry(self.hwnd, w, card_rect, title_h, px(20.0))
                })
                .collect();
            PREVIEW_STATE.set(PreviewState {
                light_theme,
                scale,
                title_h,
                cards,
                hover: None,
                tracking_mouse: false,
            });
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(self.hwnd), None, true);
        }

        self.showing_app_id = Some(app_id.to_string());
        self.screen_rect = rect;
        self.anchor_rect = anchor_screen;
    }

    pub fn hide(&mut self) {
        if self.showing_app_id.take().is_some() {
            self.unregister_all();
            // SAFETY: `self.hwnd` is the popup that this object owns until `drop`, and hiding it
            // involves no pointer.
            let _ = unsafe { ShowWindow(self.hwnd, SW_HIDE) };
        }
    }
}

fn fit_aspect(area: Rect, source: SIZE) -> Rect {
    let (w, h) = (source.cx.max(1) as f32, source.cy.max(1) as f32);
    let scale = (area.width() as f32 / w).min(area.height() as f32 / h);
    let (w, h) = ((w * scale).round() as i32, (h * scale).round() as i32);
    Rect::from_xywh(
        area.left + (area.width() - w) / 2,
        area.top + (area.height() - h) / 2,
        w,
        h,
    )
}

impl Drop for HoverPreview {
    fn drop(&mut self) {
        self.unregister_all();
        // SAFETY: This object created `self.hwnd`. The raw handle makes the object `!Send`, so this
        // is the thread that owns the window, and no method can use the handle after `drop`.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}
