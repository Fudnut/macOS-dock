//! Clickable native Windows 11 Tray Overflow Icon Grid Popup.
//!
//! Displays overflow system tray icons in a crisp Direct2D rounded grid with hover tooltips:
//! - Left-click an icon: opens / triggers the tray app (`TrayClick::LeftClick`)
//! - Double-click an icon: sends `TrayClick::DoubleClick`
//! - Right-click an icon: opens that tray app's native context menu (`TrayClick::RightClick`)
//! - Middle-click an icon: sends `TrayClick::MiddleClick`
//! - Clicking outside or pressing Escape closes the popup cleanly.

use std::cell::RefCell;
use std::time::Instant;

use dock_core::geometry::{DockEdge, Rect, RectF, place_popup_inward};
use dock_core::tray_wire::{TrayClick, TrayKey};
use dock_win::icons::IconBitmap;
use dock_win::tray_host::TrayIconEntry;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_INTERPOLATION_MODE_LINEAR, D2D1_BITMAP_PROPERTIES,
    D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_HWND_RENDER_TARGET_PROPERTIES, D2D1_PRESENT_OPTIONS_NONE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1CreateFactory, ID2D1Factory, ID2D1HwndRenderTarget,
    ID2D1SolidColorBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND,
    DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, ClientToScreen, EndPaint, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_TOPMOST, IDC_ARROW,
    LoadCursorW, PostMessageW, RegisterClassW, SW_HIDE, SW_SHOW, SWP_NOACTIVATE,
    SetForegroundWindow, SetWindowPos, ShowWindow, WM_ACTIVATE, WM_CLOSE, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP, WNDCLASSW,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};
use windows::core::{BOOL, w};
use windows_numerics::Vector2;

const WM_MOUSELEAVE: u32 = 0x02A3;

/// Posted to the main dock window whenever the user clicks an icon in the tray overflow popup.
pub const WM_TRAY_POPUP_ACTION: u32 = 0x8000 + 120;

#[derive(Clone, Copy, Debug)]
pub struct PendingTrayAction {
    pub key: TrayKey,
    pub click: TrayClick,
    pub screen_x: i32,
    pub screen_y: i32,
}

struct PopupState {
    dock_hwnd: HWND,
    light_theme: bool,
    scale: f32,
    width: u32,
    height: u32,
    footer_y: f32,
    footer_h: f32,
    entries: Vec<TrayIconEntry>,
    tiles: Vec<RectF>,
    hovered: Option<usize>,
    tracking_mouse: bool,
    d2d_factory: Option<ID2D1Factory>,
    dwrite: Option<IDWriteFactory>,
    rt: Option<ID2D1HwndRenderTarget>,
    visible: bool,
    last_hidden_at: Option<Instant>,
}

thread_local! {
    static POPUP_STATE: RefCell<Option<PopupState>> = const { RefCell::new(None) };
    static PENDING_ACTION: RefCell<Option<PendingTrayAction>> = const { RefCell::new(None) };
}

pub fn take_pending_tray_action() -> Option<PendingTrayAction> {
    PENDING_ACTION.with(|c| c.borrow_mut().take())
}

const fn d2d_rgba(r: f32, g: f32, b: f32, a: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F { r, g, b, a }
}

fn create_text_format(
    dwrite: &IDWriteFactory,
    size_px: f32,
    semibold: bool,
) -> windows::core::Result<IDWriteTextFormat> {
    let weight = if semibold {
        DWRITE_FONT_WEIGHT_SEMI_BOLD
    } else {
        DWRITE_FONT_WEIGHT_NORMAL
    };
    // SAFETY: The font and locale names are static NUL-terminated strings. `fmt` is a new format
    // object that holds its own reference.
    unsafe {
        let fmt = dwrite.CreateTextFormat(
            w!("Segoe UI"),
            None,
            weight,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size_px,
            w!("en-US"),
        )?;
        fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER)?;
        fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER)?;
        fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
        Ok(fmt)
    }
}

fn draw_icon_bitmap(
    rt: &ID2D1HwndRenderTarget,
    bmp: &IconBitmap,
    dest: D2D_RECT_F,
) -> windows::core::Result<()> {
    let props = D2D1_BITMAP_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
    };
    // SAFETY: `hbitmap_to_bgra` is the only code that builds an `IconBitmap`, and its `bgra` holds
    // `width * height * 4` bytes. Direct2D reads exactly `height` rows of `width * 4` bytes and
    // copies them. `props` and `dest` are live locals.
    unsafe {
        let d2d_bmp = rt.CreateBitmap(
            D2D_SIZE_U {
                width: bmp.width,
                height: bmp.height,
            },
            Some(bmp.bgra.as_ptr().cast()),
            bmp.width * 4,
            &props,
        )?;
        rt.DrawBitmap(
            &d2d_bmp,
            Some(&dest),
            1.0,
            D2D1_BITMAP_INTERPOLATION_MODE_LINEAR,
            None,
        );
    }
    Ok(())
}

fn create_render_target(
    factory: &ID2D1Factory,
    hwnd: HWND,
    width: u32,
    height: u32,
) -> Option<ID2D1HwndRenderTarget> {
    let rt_props = D2D1_RENDER_TARGET_PROPERTIES {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        ..Default::default()
    };
    let hwnd_props = D2D1_HWND_RENDER_TARGET_PROPERTIES {
        hwnd,
        pixelSize: D2D_SIZE_U {
            width: width.max(1),
            height: height.max(1),
        },
        presentOptions: D2D1_PRESENT_OPTIONS_NONE,
    };
    // SAFETY: `rt_props` and `hwnd_props` are live locals for the call. `hwnd` is the popup that is
    // processing `WM_PAINT`.
    unsafe { factory.CreateHwndRenderTarget(&rt_props, &hwnd_props) }.ok()
}

struct PopupColors {
    bg: D2D1_COLOR_F,
    border: D2D1_COLOR_F,
    hover_bg: D2D1_COLOR_F,
    div_col: D2D1_COLOR_F,
    text_col: D2D1_COLOR_F,
    muted_col: D2D1_COLOR_F,
}

fn popup_colors(light_theme: bool) -> PopupColors {
    let bg = if light_theme {
        d2d_rgba(0.965, 0.970, 0.985, 1.0)
    } else {
        d2d_rgba(0.135, 0.145, 0.170, 1.0)
    };
    let border = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.14)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.16)
    };
    let hover_bg = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.09)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.14)
    };
    let div_col = if light_theme {
        d2d_rgba(0.0, 0.0, 0.0, 0.10)
    } else {
        d2d_rgba(1.0, 1.0, 1.0, 0.11)
    };
    let text_col = if light_theme {
        d2d_rgba(0.10, 0.11, 0.14, 0.94)
    } else {
        d2d_rgba(0.94, 0.96, 0.99, 0.94)
    };
    let muted_col = if light_theme {
        d2d_rgba(0.28, 0.30, 0.36, 0.78)
    } else {
        d2d_rgba(0.75, 0.79, 0.86, 0.75)
    };
    PopupColors {
        bg,
        border,
        hover_bg,
        div_col,
        text_col,
        muted_col,
    }
}

fn draw_popup(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    st: &PopupState,
    colors: &PopupColors,
) -> windows::core::Result<()> {
    let s = st.scale;
    let w = st.width as f32;
    let h = st.height as f32;
    // SAFETY: `paint_popup` calls this between `BeginDraw` and `EndDraw` of `rt`. `frame` and
    // `colors` outlive the calls that read them, and the brushes come from the same `rt`.
    unsafe {
        let border_b = rt.CreateSolidColorBrush(&colors.border, None)?;
        let hover_b = rt.CreateSolidColorBrush(&colors.hover_bg, None)?;
        let div_b = rt.CreateSolidColorBrush(&colors.div_col, None)?;
        let text_b = rt.CreateSolidColorBrush(&colors.text_col, None)?;
        let muted_b = rt.CreateSolidColorBrush(&colors.muted_col, None)?;

        // Subtle outer frame stroke
        let frame = D2D1_ROUNDED_RECT {
            rect: D2D_RECT_F {
                left: 0.5,
                top: 0.5,
                right: w - 0.5,
                bottom: h - 0.5,
            },
            radiusX: 8.0 * s,
            radiusY: 8.0 * s,
        };
        rt.DrawRoundedRectangle(&frame, &border_b, 1.0, None);

        // Draw each tray icon tile
        let badge_fmt = create_text_format(dwrite, 12.0 * s, true)?;
        for (i, (entry, tile)) in st.entries.iter().zip(&st.tiles).enumerate() {
            let hovered = st.hovered == Some(i);
            draw_tile(rt, entry, tile, hovered, s, &badge_fmt, [&hover_b, &text_b]);
        }

        // Divider line above footer tooltip strip
        let div_y = st.footer_y - 3.0 * s;
        rt.DrawLine(
            Vector2 {
                X: 10.0 * s,
                Y: div_y,
            },
            Vector2 {
                X: w - 10.0 * s,
                Y: div_y,
            },
            &div_b,
            1.0,
            None,
        );

        draw_footer(rt, dwrite, st, [&text_b, &muted_b])
    }
}

fn draw_tile(
    rt: &ID2D1HwndRenderTarget,
    entry: &TrayIconEntry,
    tile: &RectF,
    hovered: bool,
    s: f32,
    badge_fmt: &IDWriteTextFormat,
    [hover_b, text_b]: [&ID2D1SolidColorBrush; 2],
) {
    let icon_sz = 22.0 * s;
    // SAFETY: `draw_popup` calls this while `rt` is drawing, with brushes from the same `rt`. `rr`
    // and `dest` are live locals, and `wch` is passed as a slice with its length.
    unsafe {
        if hovered {
            let rr = D2D1_ROUNDED_RECT {
                rect: D2D_RECT_F {
                    left: tile.x,
                    top: tile.y,
                    right: tile.right(),
                    bottom: tile.bottom(),
                },
                radiusX: 8.0 * s,
                radiusY: 8.0 * s,
            };
            rt.FillRoundedRectangle(&rr, hover_b);
        }

        let ix = tile.center_x() - icon_sz * 0.5;
        let iy = tile.center_y() - icon_sz * 0.5;
        let dest = D2D_RECT_F {
            left: ix,
            top: iy,
            right: ix + icon_sz,
            bottom: iy + icon_sz,
        };
        if let Some(bmp) = &entry.icon {
            let _ = draw_icon_bitmap(rt, bmp, dest);
        } else {
            let rr = D2D1_ROUNDED_RECT {
                rect: dest,
                radiusX: 5.0 * s,
                radiusY: 5.0 * s,
            };
            rt.FillRoundedRectangle(&rr, hover_b);
            let ch: String = entry
                .tip
                .trim()
                .chars()
                .next()
                .unwrap_or('•')
                .to_uppercase()
                .collect();
            let wch: Vec<u16> = ch.encode_utf16().collect();
            rt.DrawText(
                &wch,
                badge_fmt,
                &dest,
                text_b,
                D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn draw_footer(
    rt: &ID2D1HwndRenderTarget,
    dwrite: &IDWriteFactory,
    st: &PopupState,
    [text_b, muted_b]: [&ID2D1SolidColorBrush; 2],
) -> windows::core::Result<()> {
    let s = st.scale;
    let w = st.width as f32;
    // Footer label: hovered tray app's tooltip, or short hint
    let (label, use_muted) = if let Some(idx) = st.hovered
        && let Some(entry) = st.entries.get(idx)
    {
        let first_line = entry.tip.lines().next().unwrap_or("").trim();
        if first_line.is_empty() {
            (format!("Tray App #{}", idx + 1), false)
        } else if first_line.chars().count() > 30 {
            (
                format!("{}…", first_line.chars().take(29).collect::<String>()),
                false,
            )
        } else {
            (first_line.to_string(), false)
        }
    } else {
        ("Left: Open  •  Right: Menu".to_string(), true)
    };

    let footer_fmt = create_text_format(dwrite, 11.5 * s, !use_muted)?;
    let wlabel: Vec<u16> = label.encode_utf16().collect();
    let frc = D2D_RECT_F {
        left: 8.0 * s,
        top: st.footer_y,
        right: w - 8.0 * s,
        bottom: st.footer_y + st.footer_h,
    };
    // SAFETY: `draw_popup` calls this while `rt` is drawing, with brushes from the same `rt`. `frc`
    // is a live local, and `wlabel` is passed as a slice with its length.
    unsafe {
        rt.DrawText(
            &wlabel,
            &footer_fmt,
            &frc,
            if use_muted { muted_b } else { text_b },
            D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
            DWRITE_MEASURING_MODE_NATURAL,
        );
    }
    Ok(())
}

fn paint_popup(hwnd: HWND, st: &mut PopupState) {
    let Some(factory) = st.d2d_factory.clone() else {
        return;
    };
    let Some(dwrite) = st.dwrite.clone() else {
        return;
    };

    if st.rt.is_none() {
        st.rt = create_render_target(&factory, hwnd, st.width, st.height);
    }

    let Some(rt) = st.rt.as_ref() else {
        return;
    };
    let size = D2D_SIZE_U {
        width: st.width.max(1),
        height: st.height.max(1),
    };
    // SAFETY: `rt` is not drawing here, because `BeginDraw` comes later. `size` is a live local.
    let _ = unsafe { rt.Resize(&size) };

    let colors = popup_colors(st.light_theme);

    // SAFETY: `draw_popup` returns its errors as a value, so `EndDraw` always follows `BeginDraw`.
    // Only this thread uses `rt`, because `POPUP_STATE` is a thread local.
    unsafe {
        rt.BeginDraw();
        rt.Clear(Some(&colors.bg));

        let draw_res = draw_popup(rt, &dwrite, st, &colors);
        let _ = draw_res;
        if rt.EndDraw(None, None).is_err() {
            // Recreate render target on D2DERR_RECREATE_TARGET
            st.rt = None;
        }
    }
}

fn hit_tile(tiles: &[RectF], x: f32, y: f32) -> Option<usize> {
    tiles.iter().position(|r| r.contains(x, y))
}

fn dispatch_tile_click(hwnd: HWND, local_x: i32, local_y: i32, click: TrayClick) {
    let mut pt = POINT {
        x: local_x,
        y: local_y,
    };
    // SAFETY: `hwnd` is the popup that is processing this click, and `pt` is a live local that
    // receives the result.
    unsafe {
        let _ = ClientToScreen(hwnd, &mut pt);
    }

    let action = POPUP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let st = guard.as_mut()?;
        let idx = hit_tile(&st.tiles, local_x as f32, local_y as f32)?;
        let entry = st.entries.get(idx)?;
        st.visible = false;
        st.hovered = None;
        st.tracking_mouse = false;
        st.last_hidden_at = Some(Instant::now());
        Some((
            st.dock_hwnd,
            PendingTrayAction {
                key: entry.key,
                click,
                screen_x: pt.x,
                screen_y: pt.y,
            },
        ))
    });

    if let Some((dock_hwnd, act)) = action {
        // SAFETY: `hwnd` is the popup that is processing this click. The borrow of `POPUP_STATE` is
        // over, so the messages that the call sends can use the state.
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
        PENDING_ACTION.with(|c| {
            *c.borrow_mut() = Some(act);
        });
        // SAFETY: `WM_TRAY_POPUP_ACTION` has zero parameters. The action stays in `PENDING_ACTION`,
        // so no pointer goes through the message.
        unsafe {
            let _ = PostMessageW(Some(dock_hwnd), WM_TRAY_POPUP_ACTION, WPARAM(0), LPARAM(0));
        }
    }
}

fn on_mouse_move(hwnd: HWND, lparam: LPARAM) {
    let x = (lparam.0 & 0xFFFF) as i16 as f32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
    let (changed, need_track) = POPUP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return (false, false);
        };
        let Some(st) = guard.as_mut() else {
            return (false, false);
        };
        let need_t = !st.tracking_mouse;
        st.tracking_mouse = true;
        let h = hit_tile(&st.tiles, x, y);
        let diff = h != st.hovered;
        st.hovered = h;
        (diff, need_t)
    });
    if need_track {
        let mut tme = TRACKMOUSEEVENT {
            cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
            dwFlags: TME_LEAVE,
            hwndTrack: hwnd,
            dwHoverTime: 0,
        };
        // SAFETY: `tme` is a live local with its true `cbSize`, and `hwnd` is the popup that is
        // processing this message.
        unsafe {
            let _ = TrackMouseEvent(&mut tme);
        }
    }
    if changed {
        // SAFETY: `hwnd` is the popup that is processing `WM_MOUSEMOVE`, and the `None` rectangle
        // selects its full client area.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn on_mouse_leave(hwnd: HWND) {
    let changed = POPUP_STATE.with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return false;
        };
        let Some(st) = guard.as_mut() else {
            return false;
        };
        st.tracking_mouse = false;
        let diff = st.hovered.is_some();
        st.hovered = None;
        diff
    });
    if changed {
        // SAFETY: `hwnd` is the popup that is processing `WM_MOUSELEAVE`, and the `None` rectangle
        // selects its full client area.
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
    }
}

fn lparam_xy(lparam: LPARAM) -> (i32, i32) {
    let x = (lparam.0 & 0xFFFF) as i16 as i32;
    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
    (x, y)
}

fn dismiss_popup(hwnd: HWND) {
    POPUP_STATE.with(|cell| {
        if let Ok(mut guard) = cell.try_borrow_mut()
            && let Some(st) = guard.as_mut()
        {
            st.visible = false;
            st.hovered = None;
            st.tracking_mouse = false;
            st.last_hidden_at = Some(Instant::now());
        }
    });
    // SAFETY: `hwnd` is the popup that is processing this key, activation or close message, and the
    // call takes no pointer.
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}

fn on_paint(hwnd: HWND) {
    // SAFETY: `hwnd` is the popup that is processing `WM_PAINT`. `BeginPaint` and `EndPaint` are
    // paired on the local `ps`, with no return between them.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let _ = BeginPaint(hwnd, &mut ps);
        POPUP_STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                paint_popup(hwnd, st);
            }
        });
        let _ = EndPaint(hwnd, &ps);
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
            on_mouse_move(hwnd, lparam);
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            on_mouse_leave(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            dispatch_tile_click(hwnd, x, y, TrayClick::LeftClick);
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let (x, y) = lparam_xy(lparam);
            dispatch_tile_click(hwnd, x, y, TrayClick::DoubleClick);
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            dispatch_tile_click(hwnd, x, y, TrayClick::RightClick);
            LRESULT(0)
        }
        WM_MBUTTONUP => {
            let (x, y) = lparam_xy(lparam);
            dispatch_tile_click(hwnd, x, y, TrayClick::MiddleClick);
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if wparam.0 as u16 == VK_ESCAPE.0 {
                dismiss_popup(hwnd);
            }
            LRESULT(0)
        }
        WM_ACTIVATE => {
            if (wparam.0 & 0xFFFF) == 0 {
                // WA_INACTIVE: clicked outside -> dismiss popup cleanly
                dismiss_popup(hwnd);
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            dismiss_popup(hwnd);
            LRESULT(0)
        }
        WM_PAINT => {
            on_paint(hwnd);
            LRESULT(0)
        }
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Reusable modeless Tray Overflow Icon Grid popup owned by `DockApp`.
pub struct TrayOverflowPopup {
    hwnd: HWND,
}

impl TrayOverflowPopup {
    pub fn new(dock_hwnd: HWND) -> anyhow::Result<Self> {
        // SAFETY: The class name is static, and `tray_popup_wndproc` has the `WNDPROC` signature
        // and lives as long as the process. `cls` and `corner` are live locals, and the size of
        // `corner` is passed. Only this thread uses the single-threaded factory, because
        // `POPUP_STATE` is a thread local.
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cls = WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(tray_popup_wndproc),
                hInstance: hinst.into(),
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: w!("MacosDockTrayOverflowPopup"),
                ..Default::default()
            };
            let _ = RegisterClassW(&cls);

            let hwnd = CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
                w!("MacosDockTrayOverflowPopup"),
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

            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                (&raw const corner).cast(),
                size_of_val(&corner) as u32,
            );

            let d2d_factory: Option<ID2D1Factory> =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None).ok();
            let dwrite: Option<IDWriteFactory> =
                DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED).ok();

            POPUP_STATE.with(|cell| {
                *cell.borrow_mut() = Some(PopupState {
                    dock_hwnd,
                    light_theme: false,
                    scale: 1.0,
                    width: 10,
                    height: 10,
                    footer_y: 0.0,
                    footer_h: 24.0,
                    entries: Vec::new(),
                    tiles: Vec::new(),
                    hovered: None,
                    tracking_mouse: false,
                    d2d_factory,
                    dwrite,
                    rt: None,
                    visible: false,
                    last_hidden_at: None,
                });
            });

            Ok(Self { hwnd })
        }
    }

    pub fn is_visible(&self) -> bool {
        POPUP_STATE.with(|cell| {
            cell.try_borrow()
                .ok()
                .and_then(|g| g.as_ref().map(|s| s.visible))
                .unwrap_or(false)
        })
    }

    /// Toggles the overflow icon grid popup anchored inward from `anchor_screen_rect`.
    pub fn toggle(
        &mut self,
        entries: Vec<TrayIconEntry>,
        anchor_screen_rect: Rect,
        edge: DockEdge,
        monitor_rect: Rect,
        scale: f32,
        light_theme: bool,
    ) {
        if entries.is_empty() {
            self.hide();
            return;
        }

        // If already open or just dismissed by clicking the chevron itself (< 220 ms ago), stay closed!
        let should_close = POPUP_STATE.with(|cell| {
            let Ok(guard) = cell.try_borrow() else {
                return false;
            };
            let Some(st) = guard.as_ref() else {
                return false;
            };
            st.visible
                || st
                    .last_hidden_at
                    .is_some_and(|t| t.elapsed().as_millis() < 220)
        });
        if should_close {
            self.hide();
            return;
        }

        let s = scale.max(1.0);
        let cols = entries.len().clamp(1, 5);
        let rows = entries.len().div_ceil(cols);
        let tile = (42.0 * s).round();
        let gap = (4.0 * s).round();
        let pad = (10.0 * s).round();
        let footer_gap = (8.0 * s).round();
        let footer_h = (22.0 * s).round();
        let min_w = (204.0 * s).round();

        let grid_w = cols as f32 * tile + (cols.saturating_sub(1)) as f32 * gap;
        let grid_h = rows as f32 * tile + (rows.saturating_sub(1)) as f32 * gap;
        let win_w = (grid_w + pad * 2.0).max(min_w).round() as i32;
        let footer_y = pad + grid_h + footer_gap;
        let win_h = (footer_y + footer_h + (8.0 * s).round()).round() as i32;

        let grid_left = ((win_w as f32 - grid_w) * 0.5).round();
        let mut tiles = Vec::with_capacity(entries.len());
        for i in 0..entries.len() {
            let col = i % cols;
            let row = i / cols;
            let x = grid_left + col as f32 * (tile + gap);
            let y = pad + row as f32 * (tile + gap);
            tiles.push(RectF::new(x, y, tile, tile));
        }

        let placed = place_popup_inward(
            anchor_screen_rect,
            win_w,
            win_h,
            (8.0 * s).round() as i32,
            edge,
            monitor_rect,
        );

        POPUP_STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
            {
                st.light_theme = light_theme;
                st.scale = s;
                st.width = win_w as u32;
                st.height = win_h as u32;
                st.footer_y = footer_y;
                st.footer_h = footer_h;
                st.entries = entries;
                st.tiles = tiles;
                st.hovered = None;
                st.tracking_mouse = false;
                st.visible = true;
            }
        });

        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`. `dark` is the `BOOL`
        // that `DWMWA_USE_IMMERSIVE_DARK_MODE` requires, and it is passed with its size.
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
                placed.left,
                placed.top,
                placed.width(),
                placed.height(),
                SWP_NOACTIVATE,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = InvalidateRect(Some(self.hwnd), None, false);
        }
    }

    pub fn hide(&mut self) {
        POPUP_STATE.with(|cell| {
            if let Ok(mut guard) = cell.try_borrow_mut()
                && let Some(st) = guard.as_mut()
                && st.visible
            {
                st.visible = false;
                st.hovered = None;
                st.tracking_mouse = false;
                st.last_hidden_at = Some(Instant::now());
            }
        });
        // SAFETY: `self.hwnd` is the popup that this object owns until `drop`, and hiding it
        // involves no pointer.
        unsafe {
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }
}

impl Drop for TrayOverflowPopup {
    fn drop(&mut self) {
        POPUP_STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
        // SAFETY: `new` created `self.hwnd`. The raw handle makes the object `!Send`, so this is
        // the thread that owns the window, and no method can use the handle after `drop`.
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
    fn close_message_keeps_the_popup_window() -> anyhow::Result<()> {
        let popup = TrayOverflowPopup::new(HWND::default())?;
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
