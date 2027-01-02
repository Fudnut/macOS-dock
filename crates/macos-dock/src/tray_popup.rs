//! Clickable native Windows 11 Tray Overflow Icon Grid Popup.
//!
//! Displays overflow system tray icons in a crisp Direct2D rounded grid with hover tooltips:
//! - Left-click an icon: opens / triggers the tray app (`TrayClick::LeftClick`)
//! - Right-click an icon: opens that tray app's native context menu (`TrayClick::RightClick`)
//! - Middle-click an icon: sends `TrayClick::MiddleClick`
//! - Clicking outside or pressing Escape closes the popup cleanly.

use std::cell::{Cell, RefCell};
use std::time::Instant;

use anyhow::Result;
use dock_core::geometry::{DockEdge, Rect, RectF, place_popup_inward};
use dock_core::tray_wire::TrayClick;
use dock_win::tray_host::TrayIconEntry;
use dock_win::{lparam_point, set_window_attribute, track_mouse_leave};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_HWND_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_PROPERTIES, D2D1CreateFactory, ID2D1DeviceContext, ID2D1Factory,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, IDWriteFactory,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{ClientToScreen, InvalidateRect, ValidateRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW, LoadCursorW,
    RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE, SetForegroundWindow, SetWindowPos,
    ShowWindow, WM_ACTIVATE, WM_CLOSE, WM_KEYDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE,
    WM_PAINT, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{Interface, w};
use windows_numerics::Vector2;

use crate::gfx::{
    d2d_rgba, draw_bitmap, draw_text, dwrite_factory, ellipsize, fill_round_rect, round_rect,
    solid, text_format,
};

struct Popup {
    dc: ID2D1DeviceContext,
    dwrite: IDWriteFactory,
    light_theme: bool,
    scale: f32,
    width: f32,
    height: f32,
    footer: RectF,
    entries: Vec<TrayIconEntry>,
    tiles: Vec<RectF>,
    hovered: Option<usize>,
}

impl Popup {
    fn tile_at(&self, lparam: LPARAM) -> Option<usize> {
        let (x, y) = lparam_point(lparam);
        self.tiles
            .iter()
            .position(|tile| tile.contains(x as f32, y as f32))
    }

    fn paint(&self) -> Result<()> {
        // SAFETY: `draw` returns its errors as a value, so `EndDraw` always follows `BeginDraw`.
        // Only this thread uses `dc`, because `POPUP` is a thread local.
        unsafe {
            self.dc.BeginDraw();
            let drawn = self.draw();
            self.dc.EndDraw(None, None)?;
            drawn
        }
    }

    fn draw(&self) -> Result<()> {
        let (dc, s) = (&self.dc, self.scale);
        let [background, border, hover, divider, text, muted] = if self.light_theme {
            [
                d2d_rgba(0.965, 0.970, 0.985, 1.0),
                d2d_rgba(0.0, 0.0, 0.0, 0.14),
                d2d_rgba(0.0, 0.0, 0.0, 0.09),
                d2d_rgba(0.0, 0.0, 0.0, 0.10),
                d2d_rgba(0.10, 0.11, 0.14, 0.94),
                d2d_rgba(0.28, 0.30, 0.36, 0.78),
            ]
        } else {
            [
                d2d_rgba(0.135, 0.145, 0.170, 1.0),
                d2d_rgba(1.0, 1.0, 1.0, 0.16),
                d2d_rgba(1.0, 1.0, 1.0, 0.14),
                d2d_rgba(1.0, 1.0, 1.0, 0.11),
                d2d_rgba(0.94, 0.96, 0.99, 0.94),
                d2d_rgba(0.75, 0.79, 0.86, 0.75),
            ]
        };
        let (border, divider) = (solid(dc, border)?, solid(dc, divider)?);
        let (hover, text, muted) = (solid(dc, hover)?, solid(dc, text)?, solid(dc, muted)?);

        let frame = RectF::new(0.5, 0.5, self.width - 1.0, self.height - 1.0);
        let line = |x| Vector2 {
            X: x,
            Y: self.footer.y - 3.0 * s,
        };
        let (left, right) = (line(10.0 * s), line(self.width - 10.0 * s));
        // SAFETY: `paint` keeps `dc` drawing during this call. The color and the frame live until
        // the calls return, and the brushes come from the same `dc`.
        unsafe {
            dc.Clear(Some(&background));
            dc.DrawRoundedRectangle(&round_rect(frame, 8.0 * s), &border, 1.0, None);
            dc.DrawLine(left, right, &divider, 1.0, None);
        }

        let side = 22.0 * s;
        let badge = text_format(&self.dwrite, 12.0 * s, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        for (i, (entry, tile)) in self.entries.iter().zip(&self.tiles).enumerate() {
            if self.hovered == Some(i) {
                fill_round_rect(dc, *tile, 8.0 * s, &hover);
            }
            let (x, y) = (tile.center_x() - side * 0.5, tile.center_y() - side * 0.5);
            let icon = RectF::new(x, y, side, side);
            if let Some(bmp) = &entry.icon {
                draw_bitmap(dc, bmp, icon)?;
            } else {
                fill_round_rect(dc, icon, 5.0 * s, &hover);
                let letter = entry.tip.trim().chars().next().unwrap_or('•');
                let letter: String = letter.to_uppercase().collect();
                draw_text(dc, &letter, &badge, icon, &text);
            }
        }

        // Footer label: hovered tray app's tooltip, or short hint
        let (label, weight, ink) = if let Some(i) = self.hovered {
            let tip = self.entries[i].tip.lines().next().unwrap_or_default();
            let label = match tip.trim() {
                "" => format!("Tray App #{}", i + 1),
                tip => ellipsize(tip, 30),
            };
            (label, DWRITE_FONT_WEIGHT_SEMI_BOLD, &text)
        } else {
            let hint = "Left: Open  •  Right: Menu".to_string();
            (hint, DWRITE_FONT_WEIGHT_NORMAL, &muted)
        };
        let format = text_format(&self.dwrite, 11.5 * s, weight)?;
        draw_text(dc, &label, &format, self.footer, ink);
        Ok(())
    }
}

thread_local! {
    static POPUP: RefCell<Option<Popup>> = const { RefCell::new(None) };
    static LAST_CLOSED: Cell<Option<Instant>> = const { Cell::new(None) };
}

fn close(hwnd: HWND) {
    if POPUP.take().is_some() {
        LAST_CLOSED.set(Some(Instant::now()));
        // SAFETY: Each caller passes the live popup window, and hiding it involves no pointer. The
        // borrow of `POPUP` is over, so the messages that the call sends can use it.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn click_tile(hwnd: HWND, lparam: LPARAM, click: TrayClick) {
    let key = POPUP.with_borrow(|popup| {
        let popup = popup.as_ref()?;
        Some(popup.entries[popup.tile_at(lparam)?].key)
    });
    if let Some(key) = key {
        let (x, y) = lparam_point(lparam);
        let mut point = POINT { x, y };
        // SAFETY: `hwnd` is the popup that is processing this click, and `point` is a live local
        // that receives the result.
        unsafe {
            let _ = ClientToScreen(hwnd, &mut point);
        }
        close(hwnd);
        crate::app::click_tray_icon(key, click, point.x, point.y);
    }
}

fn set_hover(hwnd: HWND, cursor: Option<LPARAM>) {
    let changed = POPUP.with_borrow_mut(|popup| {
        popup.as_mut().is_some_and(|popup| {
            let hovered = cursor.and_then(|lparam| popup.tile_at(lparam));
            std::mem::replace(&mut popup.hovered, hovered) != hovered
        })
    });
    if changed {
        // SAFETY: `hwnd` is the popup that is processing a mouse message, and the `None` rectangle
        // selects its full client area.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn on_paint(hwnd: HWND) {
    let painted = POPUP.with_borrow(|popup| popup.as_ref().map_or(Ok(()), Popup::paint));
    if let Err(e) = painted {
        log::warn!("Could not draw the tray popup: {e}");
    }
    // SAFETY: `hwnd` is the popup that is processing `WM_PAINT`, and the `None` rectangle selects
    // its full client area.
    unsafe {
        let _ = ValidateRect(Some(hwnd), None);
    }
}

unsafe extern "system" fn tray_popup_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            track_mouse_leave(hwnd);
            set_hover(hwnd, Some(lparam));
        }
        WM_MOUSELEAVE => set_hover(hwnd, None),
        WM_LBUTTONUP => click_tile(hwnd, lparam, TrayClick::LeftClick),
        WM_RBUTTONUP => click_tile(hwnd, lparam, TrayClick::RightClick),
        WM_MBUTTONUP => click_tile(hwnd, lparam, TrayClick::MiddleClick),
        WM_KEYDOWN if wparam.0 == usize::from(VK_ESCAPE.0) => close(hwnd),
        // WA_INACTIVE: clicked outside -> dismiss popup cleanly
        WM_ACTIVATE if wparam.0 & 0xFFFF == 0 => close(hwnd),
        WM_CLOSE => close(hwnd),
        WM_PAINT => on_paint(hwnd),
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

/// Reusable modeless Tray Overflow Icon Grid popup owned by `DockApp`.
pub struct TrayOverflowPopup {
    hwnd: HWND,
    d2d: ID2D1Factory,
    dwrite: IDWriteFactory,
}

impl TrayOverflowPopup {
    pub fn new() -> Result<Self> {
        // SAFETY: The class name is static, and `tray_popup_wndproc` has the `WNDPROC` signature
        // and lives as long as the process. `cls` is a live local. The new window has no other
        // owner. Only this thread uses the single-threaded factory, because `Self` holds a window
        // handle and is `!Send`.
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = WNDCLASSW {
                lpfnWndProc: Some(tray_popup_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("MacosDockTrayOverflowPopup"),
                ..Default::default()
            };
            let _ = RegisterClassW(&cls);

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                cls.lpszClassName,
                w!("Hidden Tray Icons"),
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
                d2d: D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?,
                dwrite: dwrite_factory()?,
            })
        }
    }

    pub fn is_visible(&self) -> bool {
        POPUP.with_borrow(Option::is_some)
    }

    /// Toggles the overflow icon grid popup anchored inward from `anchor_screen_rect`.
    pub fn toggle(
        &self,
        entries: Vec<TrayIconEntry>,
        anchor_screen_rect: Rect,
        edge: DockEdge,
        monitor_rect: Rect,
        scale: f32,
        light_theme: bool,
    ) -> Result<()> {
        // If already open or just dismissed by clicking the chevron itself (< 220 ms ago), stay closed!
        let just_closed = LAST_CLOSED
            .get()
            .is_some_and(|t| t.elapsed().as_millis() < 220);
        if entries.is_empty() || self.is_visible() || just_closed {
            self.hide();
            return Ok(());
        }

        let s = scale.max(1.0);
        let px = |logical: f32| (logical * s).round();
        let cols = entries.len().min(5);
        let rows = entries.len().div_ceil(cols);
        let (tile, gap, pad) = (px(42.0), px(4.0), px(10.0));
        let grid_w = cols as f32 * (tile + gap) - gap;
        let grid_h = rows as f32 * (tile + gap) - gap;
        let width = (grid_w + pad * 2.0).max(px(204.0));
        let margin = px(8.0);
        let footer = RectF::new(8.0 * s, pad + grid_h + margin, width - 16.0 * s, px(22.0));
        let height = footer.bottom() + margin;
        let grid_left = ((width - grid_w) * 0.5).round();
        let tiles = (0..entries.len())
            .map(|i| {
                let x = grid_left + (i % cols) as f32 * (tile + gap);
                let y = pad + (i / cols) as f32 * (tile + gap);
                RectF::new(x, y, tile, tile)
            })
            .collect();

        let placed = place_popup_inward(
            anchor_screen_rect,
            width as i32,
            height as i32,
            margin as i32,
            edge,
            monitor_rect,
        );
        set_window_attribute(
            self.hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (!light_theme).into(),
        );
        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`, and the calls take
        // no pointer.
        unsafe {
            SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                placed.left,
                placed.top,
                placed.width(),
                placed.height(),
                SWP_NOACTIVATE,
            )?;
        }
        POPUP.set(Some(Popup {
            dc: self.device_context(width as u32, height as u32)?,
            dwrite: self.dwrite.clone(),
            light_theme,
            scale: s,
            width,
            height,
            footer,
            entries,
            tiles,
            hovered: None,
        }));
        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`. The `None` rectangle
        // selects its full client area.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
        Ok(())
    }

    fn device_context(&self, width: u32, height: u32) -> Result<ID2D1DeviceContext> {
        let props = D2D1_RENDER_TARGET_PROPERTIES {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0,
            dpiY: 96.0,
            ..Default::default()
        };
        let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
            hwnd: self.hwnd,
            pixelSize: D2D_SIZE_U { width, height },
            ..Default::default()
        };
        // SAFETY: `props` and `hwnd_props` are live locals for the call, and `self.hwnd` is the
        // popup that this object owns until `drop`.
        let target = unsafe { self.d2d.CreateHwndRenderTarget(&props, &hwnd_props)? };
        Ok(target.cast()?)
    }

    pub fn hide(&self) {
        close(self.hwnd);
    }
}

impl Drop for TrayOverflowPopup {
    fn drop(&mut self) {
        POPUP.set(None);
        // SAFETY: `new` created the window, and nothing else destroys it. `Self` is `!Send`, so
        // this runs on the thread that created it.
        unsafe {
            let _ = DestroyWindow(self.hwnd);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{IsWindow, SendMessageW};

    #[test]
    fn close_message_keeps_the_popup_window() -> Result<()> {
        let popup = TrayOverflowPopup::new()?;
        // SAFETY: `popup` owns the window until the end of this test. `WM_CLOSE` has no parameters,
        // and `IsWindow` only checks the handle.
        let alive = unsafe {
            SendMessageW(popup.hwnd, WM_CLOSE, None, None);
            IsWindow(Some(popup.hwnd)).as_bool()
        };
        assert!(alive);
        Ok(())
    }
}
